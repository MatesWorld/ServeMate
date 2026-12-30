//! Speech models through transcribe.cpp (GGUF on ggml). A request is one
//! stretch of audio and the model's options; the reply is the model's
//! transcript as the library returns it. How a recording is cut up, and what
//! happens to the text afterwards, is the caller's business.
//!
//! One model is loaded at a time: the first request for another model
//! replaces it. Decodes run one after another. On Windows and Linux a model's
//! first load also tests which device runs it faster (see `speech_device.rs`).
//! On a Mac the Fluid Speech models run through FluidAudio instead (see
//! `speech_mac.rs`).

use std::sync::{Arc, Mutex};

use base64::Engine;
use serde::Deserialize;
use transcribe_cpp::{CancelToken, Model, RunOptions, Session, TimestampKind, Transcript};

use crate::models::{Library, ModelFile, ModelKind};
use crate::problem::{Problem, ServerError};

/// Dictations are short; capping the decoder context bounds its memory.
const CONTEXT_TOKENS: i32 = 4096;
/// The samples in a second of the audio every model takes.
const SAMPLE_RATE: usize = 16_000;

/// One stretch of audio to transcribe.
#[derive(Debug, Deserialize)]
pub struct SpeechRequest {
    pub model: String,
    /// Mono 16 kHz audio as 16-bit little-endian samples, in base64.
    pub audio: String,
    /// The language spoken, as an ISO code; the model detects it when absent.
    #[serde(default)]
    pub language: Option<String>,
    /// Terms the model should expect, most important first.
    #[serde(default)]
    pub vocabulary: Vec<String>,
    /// Also return when each token was spoken, where the model can
    /// (`token_times` in its catalogue entry).
    #[serde(default)]
    pub token_times: bool,
}

/// A model that transcribe.cpp holds ready.
struct Loaded {
    id: &'static str,
    vocabulary: bool,
    session: Session,
    /// Whether it runs on a graphics card, which slows down when left idle
    /// (see [`Speech::keep_warm`]).
    cools_down: bool,
}

pub struct Speech {
    library: Arc<Library>,
    loaded: Mutex<Option<Loaded>>,
}

impl Speech {
    pub fn new(library: Arc<Library>) -> Self {
        Self {
            library,
            loaded: Mutex::new(None),
        }
    }

    /// Transcribes one request. Blocks while the model loads and decodes, so
    /// call it from a blocking thread. `stop` ends the decode early, with an
    /// error, at the model's next stopping point: nobody waits for the
    /// transcript any more. transcribe.cpp looks at it between a model's
    /// steps, which the Parakeet models have many of and the audio LLMs few.
    pub fn transcribe(
        &self,
        request: &SpeechRequest,
        stop: &CancelToken,
    ) -> Result<Transcript, ServerError> {
        let model = self.library.model(&request.model, ModelKind::Speech)?;
        let samples = samples(&request.audio)?;
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        // The request waited for the model, and was dropped meanwhile.
        if stop.is_cancelled() {
            return Err(ServerError::upstream("the request was dropped"));
        }
        // A CoreML package runs through FluidAudio.
        #[cfg(target_os = "macos")]
        if model.storage == crate::models::Storage::Folder {
            let folder = self.library.installed(&model)?;
            // Free the other model before this one takes its memory.
            *loaded = None;
            let stopped = || stop.is_cancelled();
            return crate::speech_mac::transcribe(&folder, &samples, request.token_times, &stopped)
                .map_err(|error| {
                    ServerError::upstream(format!("{} could not transcribe: {error}", model.name))
                });
        }
        // A background download can add vocabulary to an already warm model.
        if loaded.as_ref().map(|loaded| (loaded.id, loaded.vocabulary))
            != Some((model.id, model.vocabulary))
        {
            // Free the other model before this one takes its memory.
            *loaded = None;
            #[cfg(target_os = "macos")]
            crate::speech_mac::unload();
            *loaded = Some(self.open(&model)?);
        }
        let session = &mut loaded.as_mut().expect("model loaded").session;
        let options = RunOptions {
            language: request.language.clone().filter(|_| model.language),
            vocabulary: if model.vocabulary {
                request.vocabulary.clone()
            } else {
                Vec::new()
            },
            // Only compute token/word timestamps when the caller asked for them
            // (`Auto` picks each model's finest kind: Token for Parakeet, Word
            // for Cohere); skipping Cohere's CTC + boundary head + alignment
            // saves 15–25% wall time and up to ~140 MiB VRAM on untimed calls.
            timestamps: if request.token_times && model.token_times {
                TimestampKind::Auto
            } else {
                TimestampKind::None
            },
            ..Default::default()
        };
        // transcribe.cpp looks at the token between its steps.
        session.set_cancel_token(stop);
        let transcript = session.run(&samples, &options);
        session.clear_cancel_token();
        if stop.is_cancelled() {
            log::debug!("{} was stopped: its request was dropped", model.name);
        }
        transcript.map_err(|error| {
            ServerError::upstream(format!("{} could not transcribe: {error}", model.name))
        })
    }

    /// Keeps `id` quick to answer while its user still speaks, by
    /// transcribing a moment of silence. It does nothing when the model is
    /// not loaded, or is busy.
    ///
    /// On Windows and Linux a graphics card slows down about two seconds
    /// after its last decode: on an RTX 2060, 6 s of Fluid Speech Mini took
    /// 425 ms then, and 220 ms kept warm. So a client asks for this a few
    /// times a second while it records. A processor shows no such slowdown
    /// and is left alone. On a Mac the first decode after an idle stretch is
    /// slower, so a client asks once, when a recording starts.
    pub fn keep_warm(&self, id: &str) {
        let Ok(model) = self.library.model(id, ModelKind::Speech) else {
            return;
        };
        let mut loaded = match self.loaded.try_lock() {
            Ok(loaded) => loaded,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        #[cfg(target_os = "macos")]
        if model.storage == crate::models::Storage::Folder {
            if let Ok(folder) = self.library.installed(&model) {
                crate::speech_mac::keep_warm(&folder);
            }
            return;
        }
        let Some(loaded) = loaded.as_mut().filter(|loaded| loaded.id == model.id) else {
            return;
        };
        let silence = if cfg!(target_os = "macos") {
            SAMPLE_RATE
        } else if loaded.cools_down {
            SAMPLE_RATE / 10
        } else {
            return;
        };
        // A named language spares the model finding one in silence; timestamps
        // are not needed to keep the device warm.
        let options = RunOptions {
            language: probe_language(&model),
            timestamps: TimestampKind::None,
            ..Default::default()
        };
        if let Err(error) = loaded.session.run(&vec![0.0; silence], &options) {
            log::debug!("{} could not be kept warm: {error}", model.name);
        }
    }

    /// Loads `model` on the device that runs it faster on this computer.
    fn open(&self, model: &ModelFile) -> Result<Loaded, ServerError> {
        let path = self.library.installed(model)?;
        register_backends();
        let started = std::time::Instant::now();
        #[cfg(target_os = "macos")]
        let opened = open_on(model, &path, transcribe_cpp::Backend::default())
            .map(|session| (session, false))
            .map_err(anyhow::Error::from);
        #[cfg(not(target_os = "macos"))]
        let opened = {
            use crate::speech_device::Device;
            use anyhow::Context;
            crate::speech_device::load(
                &self.library.device_choice(model),
                transcribe_cpp::backend_available(transcribe_cpp::Backend::Vulkan),
                !crate::models::is_custom(model.id),
                |device| {
                    let backend = match device {
                        Device::Cpu => transcribe_cpp::Backend::Cpu,
                        Device::Gpu => transcribe_cpp::Backend::Vulkan,
                    };
                    Ok((open_on(model, &path, backend)?, device == Device::Gpu))
                },
                |(session, _), samples| {
                    let options = RunOptions {
                        language: probe_language(model),
                        timestamps: TimestampKind::None,
                        ..Default::default()
                    };
                    let transcript = session.run(samples, &options);
                    Ok(transcript.context("transcribe a test clip")?.text)
                },
            )
        };
        let (session, cools_down) = opened.map_err(|error| {
            ServerError::upstream(format!("{} could not be loaded: {error:#}", model.name))
        })?;
        log::info!("{} loaded in {:?}", model.name, started.elapsed());
        Ok(Loaded {
            id: model.id,
            vocabulary: model.vocabulary,
            session,
            cools_down,
        })
    }

    /// Lets go of `id` if it is loaded, so its file can be removed.
    pub fn unload(&self, id: &str) {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        // FluidAudio holds one model, which is let go whichever it is.
        #[cfg(target_os = "macos")]
        if (self.library.model(id, ModelKind::Speech))
            .is_ok_and(|model| model.storage == crate::models::Storage::Folder)
        {
            crate::speech_mac::unload();
        }
        if loaded.as_ref().is_some_and(|loaded| loaded.id == id) {
            *loaded = None;
        }
    }

    /// Lets go of whichever model is loaded, after any running decode. The
    /// next request loads it again.
    pub fn unload_any(&self) {
        let mut loaded = self.loaded.lock().unwrap_or_else(|e| e.into_inner());
        *loaded = None;
        #[cfg(target_os = "macos")]
        crate::speech_mac::unload();
    }
}

/// Use a supported language for warm-up and device timing.
fn probe_language(model: &ModelFile) -> Option<String> {
    if !model.language {
        return None;
    }
    model
        .languages
        .iter()
        .find(|lang| *lang == "en")
        .or_else(|| model.languages.first())
        .cloned()
}

/// Loads the model file at `path` on `backend`, ready to transcribe.
fn open_on(
    model: &ModelFile,
    path: &std::path::Path,
    backend: transcribe_cpp::Backend,
) -> Result<Session, transcribe_cpp::Error> {
    let options = transcribe_cpp::ModelOptions {
        backend,
        ..Default::default()
    };
    let loaded = Model::load_with(path, &options)?;
    if let Ok(device) = loaded.device() {
        log::info!("{} on {} ({})", model.name, device.description, device.kind);
    }
    // Explicit threads: the library default can run slowly on a busy
    // machine. Half the logical count approximates the physical cores.
    let threads = std::thread::available_parallelism().map_or(4, |count| count.get());
    // F16 KV halves Cohere's decoder KV cache (default F32) and speeds up
    // decoding with identical transcripts; Qwen3-ASR already uses F16 and
    // Parakeet ignores kv_type.
    loaded.session_with(&transcribe_cpp::SessionOptions {
        n_ctx: CONTEXT_TOKENS,
        kv_type: if crate::models::SPEECH_FAMILIES.contains(&model.family.as_str()) {
            transcribe_cpp::KvType::F16
        } else {
            transcribe_cpp::KvType::Auto
        },
        n_threads: (threads / 2).clamp(2, 8) as i32,
        ..Default::default()
    })
}

/// Registers the backend modules shipped beside the transcribe library. That
/// must happen once, before any model loads. macOS builds have no modules.
fn register_backends() {
    #[cfg(not(target_os = "macos"))]
    {
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        REGISTERED.call_once(|| {
            if let Err(error) = transcribe_cpp::init_backends_default() {
                log::warn!("the speech backend modules failed to load: {error}");
            }
        });
    }
}

/// The audio of a request as the samples a model takes.
fn samples(audio: &str) -> Result<Vec<f32>, ServerError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(audio)
        .map_err(|_| ServerError::new(Problem::BadRequest, "audio is not base64"))?;
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return Err(ServerError::new(
            Problem::BadRequest,
            "audio must be 16-bit samples",
        ));
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / f32::from(i16::MAX))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Home;

    #[test]
    fn audio_is_read_as_16_bit_samples() {
        let encode = |samples: &[i16]| {
            let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            base64::engine::general_purpose::STANDARD.encode(bytes)
        };
        let decoded = samples(&encode(&[0, i16::MAX, -i16::MAX])).unwrap();
        assert_eq!(decoded, [0.0, 1.0, -1.0]);
        let incomplete = base64::engine::general_purpose::STANDARD.encode([1u8]);
        assert_eq!(
            samples(&incomplete).unwrap_err().message,
            "audio must be 16-bit samples"
        );
        for bad in ["", "not base64!", &incomplete] {
            assert_eq!(
                samples(bad).unwrap_err().problem,
                Problem::BadRequest,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_model_that_is_not_downloaded_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let speech = Speech::new(Arc::new(Library::new(&Home::at(dir.path()))));
        let request = |model: &str| SpeechRequest {
            model: model.into(),
            audio: base64::engine::general_purpose::STANDARD.encode([0u8; 3200]),
            language: None,
            vocabulary: Vec::new(),
            token_times: false,
        };
        let stop = CancelToken::new();
        let error = speech
            .transcribe(&request("fluid_speech_pro"), &stop)
            .unwrap_err();
        assert_eq!(error.problem, Problem::NotInstalled);
        // A text model is not a speech model.
        let error = speech.transcribe(&request("s1_mini"), &stop).unwrap_err();
        assert_eq!(error.problem, Problem::UnknownModel);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keeping_a_cold_coreml_package_warm_never_calls_the_loading_decoder() {
        let dir = tempfile::tempdir().unwrap();
        let library = Arc::new(Library::new(&Home::at(dir.path())));
        let model = library
            .model("fluid_speech_pro", ModelKind::Speech)
            .unwrap();
        std::fs::create_dir_all(dir.path().join("models/fluid-speech-pro-coreml")).unwrap();
        assert_eq!(model.storage, crate::models::Storage::Folder);
        assert!(library.installed(&model).is_ok());
        let speech = Speech::new(library);
        let before = crate::speech_mac::TRANSCRIBE_CALLS.get();
        speech.keep_warm(model.id);
        assert_eq!(crate::speech_mac::TRANSCRIBE_CALLS.get(), before);
    }
}
