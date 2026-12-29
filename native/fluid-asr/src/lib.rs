//! Safe wrapper around the FluidAudio Swift shim: on-device speech-to-text
//! on macOS (CoreML Parakeet models).
//!
//! ServeMate runs the Fluid Speech models with it.
//!
//! The shim lives in `../swift/fluidaudio-shim` and is compiled and linked by
//! build.rs. All calls block, so call them from blocking threads
//! (e.g. `tauri::async_runtime::spawn_blocking`). The shim serializes calls
//! internally; cancellation and installed-file checks can run concurrently.

#![cfg(target_os = "macos")]

mod ffi;

use serde::Deserialize;
use std::borrow::Cow;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::Path;

/// Extend very short dictations with trailing silence before CoreML inference.
const MINIMUM_AUDIO_SAMPLES: usize = 4_800;

fn audio_for_fluid(samples: &[f32]) -> Cow<'_, [f32]> {
    if samples.is_empty() || samples.len() >= MINIMUM_AUDIO_SAMPLES {
        return Cow::Borrowed(samples);
    }

    let mut padded = Vec::with_capacity(MINIMUM_AUDIO_SAMPLES);
    padded.extend_from_slice(samples);
    padded.resize(MINIMUM_AUDIO_SAMPLES, 0.0);
    Cow::Owned(padded)
}

/// Per-stage durations of one transcription, for diagnostics.
#[derive(Deserialize, Clone, Copy, Debug, Default)]
pub struct StageTimings {
    #[serde(default)]
    pub model_preparation_ms: f64,
    #[serde(default)]
    pub transcription_ms: f64,
}

/// One token of a transcript and when it was spoken, in milliseconds from
/// the start of the audio. A leading space starts a word.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Token {
    pub text: String,
    pub start_ms: f64,
    pub end_ms: f64,
}

/// A transcript without vocabulary applied.
#[derive(Deserialize, Clone, Debug)]
pub struct Transcription {
    pub text: String,
    /// The tokens of `text`.
    #[serde(default)]
    pub tokens: Vec<Token>,
    #[serde(default)]
    pub stage_timings: StageTimings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FluidAsrError {
    /// The transcript came back empty.
    NoSpeech,
    /// Models are not (fully) downloaded.
    NotInstalled,
    /// The in-flight call was cancelled via [`FluidAsr::cancel`].
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for FluidAsrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSpeech => write!(f, "no speech detected"),
            Self::NotInstalled => write!(f, "speech models are not installed"),
            Self::Cancelled => write!(f, "transcription was cancelled"),
            Self::Failed(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for FluidAsrError {}

#[derive(Deserialize)]
struct ErrorBody {
    kind: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

/// Handle to the process-wide FluidAudio engine. The Swift side owns all
/// state (the loaded models), so this is just a typed entry
/// point; keep one instance around and share it behind whatever state
/// management the caller already uses.
pub struct FluidAsr;

impl FluidAsr {
    /// `models_dir` is where the Parakeet models live (ServeMate passes
    /// its models folder); the shim mirrors the upstream FluidAudio
    /// cache layout beneath it.
    pub fn new(models_dir: &Path) -> Self {
        let path = CString::new(models_dir.to_string_lossy().into_owned())
            .expect("models dir contains NUL");
        unsafe { ffi::tm_asr_set_models_dir(path.as_ptr()) };
        FluidAsr
    }

    /// Selects the CoreML speech model (`fluid-speech-pro`); the next
    /// prepare or transcribe loads it.
    pub fn set_speech_model(&self, id: &str) {
        let id = CString::new(id).expect("model id contains NUL");
        unsafe { ffi::tm_asr_set_speech_model(id.as_ptr()) };
    }

    /// Whether `id`'s speech model is installed. Reads files only, so it
    /// never waits for a busy runtime.
    pub fn model_installed(&self, id: &str) -> bool {
        let id = CString::new(id).expect("model id contains NUL");
        unsafe { ffi::tm_asr_model_installed(id.as_ptr()) }
    }

    /// Loads `id`'s speech model ahead of a switch to it; the loaded model
    /// keeps transcribing meanwhile, and the next load of `id` adopts it.
    pub fn preload_model(&self, id: &str) -> Result<(), FluidAsrError> {
        let id = CString::new(id).expect("model id contains NUL");
        parse::<serde_json::Value>(unsafe { take_string(ffi::tm_asr_preload_model(id.as_ptr())) })
            .map(|_| ())
    }

    /// Removes `id`'s speech files.
    pub fn delete_model(&self, id: &str) -> Result<(), FluidAsrError> {
        let id = CString::new(id).expect("model id contains NUL");
        parse::<serde_json::Value>(unsafe { take_string(ffi::tm_asr_delete_model(id.as_ptr())) })
            .map(|_| ())
    }

    /// Loads the speech model before recording can be advertised as ready.
    pub fn prepare(&self) -> Result<(), FluidAsrError> {
        let response = unsafe { take_string(ffi::tm_asr_prepare()) };
        parse::<serde_json::Value>(response).map(|_| ())
    }

    /// Transcribes 16 kHz mono f32 samples without vocabulary. `keep` limits
    /// the result to words starting in `start..end` seconds of `samples`
    /// (`end: None` runs to the end). The shim polls this call's callback and
    /// waits for its task to settle before returning, so the borrowed
    /// callback outlives every native use.
    pub fn transcribe<F: Fn() -> bool + Sync>(
        &self,
        samples: &[f32],
        keep: Option<(f64, Option<f64>)>,
        is_cancelled: &F,
    ) -> Result<Transcription, FluidAsrError> {
        unsafe extern "C" fn check<F: Fn() -> bool>(context: *mut c_void) -> bool {
            (&*(context as *const F))()
        }
        let audio = audio_for_fluid(samples);
        parse(unsafe {
            take_string(ffi::tm_asr_transcribe(
                audio.as_ptr(),
                audio.len(),
                keep.map_or(-1.0, |(start, _)| start),
                keep.and_then(|(_, end)| end).unwrap_or(-1.0),
                Some(check::<F>),
                is_cancelled as *const _ as *mut c_void,
            ))
        })
    }

    /// Cancels whatever shim call is currently in flight.
    pub fn cancel(&self) {
        unsafe { ffi::tm_asr_cancel() };
    }

    /// Decode silence only if this exact package is already active and idle.
    pub fn keep_warm(&self, folder: &Path) {
        let path =
            CString::new(folder.to_string_lossy().into_owned()).expect("folder contains NUL");
        unsafe { ffi::tm_asr_keep_warm(path.as_ptr()) };
    }

    /// Releases the loaded CoreML models.
    pub fn unload(&self) {
        unsafe { ffi::tm_asr_unload() };
    }
}

/// Copies and frees a string returned by the shim.
///
/// # Safety
/// `ptr` must be null or a string returned by the shim that has not been
/// freed yet.
unsafe fn take_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let json = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    ffi::tm_asr_free_string(ptr);
    Some(json)
}

/// Decodes a shim result: either `{"error": {kind, message}}` or the success
/// payload `T`.
fn parse<T: serde::de::DeserializeOwned>(json: Option<String>) -> Result<T, FluidAsrError> {
    let json = json.ok_or_else(|| FluidAsrError::Failed("shim returned no result".into()))?;
    if let Ok(envelope) = serde_json::from_str::<ErrorEnvelope>(&json) {
        return Err(match envelope.error.kind.as_str() {
            "no_speech" => FluidAsrError::NoSpeech,
            "not_installed" => FluidAsrError::NotInstalled,
            "cancelled" => FluidAsrError::Cancelled,
            _ => FluidAsrError::Failed(envelope.error.message),
        });
    }
    serde_json::from_str(&json)
        .map_err(|error| FluidAsrError::Failed(format!("malformed shim response: {error}")))
}

#[cfg(test)]
mod tests {
    use super::{audio_for_fluid, MINIMUM_AUDIO_SAMPLES};
    use std::borrow::Cow;

    #[test]
    fn pads_short_audio_with_trailing_silence() {
        let samples = vec![0.25; 480];
        let audio = audio_for_fluid(&samples);

        assert!(matches!(audio, Cow::Owned(_)));
        assert_eq!(audio.len(), MINIMUM_AUDIO_SAMPLES);
        assert_eq!(&audio[..samples.len()], samples.as_slice());
        assert!(audio[samples.len()..].iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn leaves_audio_at_the_minimum_length_unchanged() {
        let samples = vec![0.25; MINIMUM_AUDIO_SAMPLES];
        assert!(matches!(audio_for_fluid(&samples), Cow::Borrowed(_)));
    }

    #[test]
    fn leaves_empty_audio_unchanged() {
        assert!(matches!(audio_for_fluid(&[]), Cow::Borrowed(_)));
    }

    #[test]
    fn cancelled_native_call_returns_without_loading_models() {
        // The cancellation check precedes model discovery in the Swift entry
        // point, so this exercises the FFI contract without installed models.
        let error = super::FluidAsr.transcribe(&[], None, &|| true).unwrap_err();
        assert_eq!(error, super::FluidAsrError::Cancelled);
    }

    #[test]
    fn installed_status_does_not_wait_for_a_busy_runtime() {
        use std::sync::{mpsc, Mutex};
        use std::time::Duration;

        // Hold a native call in its cancellation callback, before model
        // discovery. This exercises the real Swift lock without loading AI.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let runtime = std::thread::spawn(move || {
            let release_rx = Mutex::new(release_rx);
            super::FluidAsr.transcribe(&[], None, &|| {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
                true
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let (status_tx, status_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = status_tx.send(super::FluidAsr.model_installed("fluid-speech-pro"));
        });
        let status = status_rx.recv_timeout(Duration::from_secs(2));
        // Release the runtime before asserting, including on the failing path.
        let _ = release_tx.send(());
        assert_eq!(
            runtime.join().unwrap().unwrap_err(),
            super::FluidAsrError::Cancelled
        );
        reader.join().unwrap();
        assert!(
            status.is_ok(),
            "installed-file check waited for the runtime"
        );
    }
}
