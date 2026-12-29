//! Speech on a Mac. The Fluid Speech models run through FluidAudio (CoreML),
//! with ServeMate's own Swift shim (the `fluid-asr` crate in `native/`). Each is a folder of compiled CoreML models, which the
//! catalogue names and `models.rs` downloads and removes; `speech.rs` sends
//! these models' requests here. The other speech models run through
//! transcribe.cpp. FluidAudio is given no vocabulary, so a request's terms
//! are not used here.

use std::path::Path;

use fluid_asr::{FluidAsr, FluidAsrError, Transcription};
use transcribe_cpp::{TimestampKind, Token, Transcript};

#[cfg(test)]
thread_local! {
    pub static TRANSCRIBE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Transcribes `samples` with the CoreML model in `folder`, loading it first
/// when another is loaded. Blocks, and takes one call at a time. `stopped`
/// ends it early, with an error.
pub fn transcribe(
    folder: &Path,
    samples: &[f32],
    token_times: bool,
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<Transcript, FluidAsrError> {
    #[cfg(test)]
    TRANSCRIBE_CALLS.set(TRANSCRIBE_CALLS.get() + 1);
    let unknown = || FluidAsrError::Failed(format!("{} is no CoreML model", folder.display()));
    let models = folder.parent().ok_or_else(unknown)?;
    let engine = FluidAsr::new(models);
    engine.set_speech_model(shim_id(folder).ok_or_else(unknown)?);
    match engine.transcribe(samples, None, &stopped) {
        Ok(heard) => Ok(transcript(heard, token_times)),
        // Silence is an empty transcript, as transcribe.cpp returns it.
        Err(FluidAsrError::NoSpeech) => Ok(Transcript::default()),
        Err(error) => Err(error),
    }
}

/// The shim's name for the model in `folder`: it keeps the model
/// `fluid-speech-pro` in the folder `fluid-speech-pro-coreml`.
fn shim_id(folder: &Path) -> Option<&str> {
    folder.file_name()?.to_str()?.strip_suffix("-coreml")
}

/// Leave the selected model and the models directory untouched.
pub fn keep_warm(folder: &Path) {
    FluidAsr.keep_warm(folder);
}

/// Lets go of the loaded Fluid Speech model, if there is one.
pub fn unload() {
    FluidAsr.unload();
}

/// The shim's result as the transcript every speech model returns.
fn transcript(heard: Transcription, token_times: bool) -> Transcript {
    let tokens = if token_times {
        heard.tokens
    } else {
        Vec::new()
    };
    Transcript {
        raw_text: heard.text.clone(),
        text: heard.text,
        timestamp_kind: if token_times {
            TimestampKind::Token
        } else {
            TimestampKind::None
        },
        tokens: tokens
            .into_iter()
            .map(|token| Token {
                text: token.text,
                t0_ms: token.start_ms.round() as i64,
                t1_ms: token.end_ms.round() as i64,
                // FluidAudio's confidence is not this probability.
                p: f32::NAN,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shim_names_a_model_by_its_folder() {
        let folder = Path::new("/models/fluid-speech-pro-coreml");
        assert_eq!(shim_id(folder), Some("fluid-speech-pro"));
        assert_eq!(shim_id(Path::new("/models/model.gguf")), None);
    }

    #[test]
    fn token_times_are_returned_only_when_asked_for() {
        let heard = || Transcription {
            text: "Hello there".into(),
            tokens: vec![
                fluid_asr::Token {
                    text: " Hello".into(),
                    start_ms: 80.0,
                    end_ms: 160.0,
                },
                fluid_asr::Token {
                    text: " there".into(),
                    start_ms: 479.6,
                    end_ms: 560.0,
                },
            ],
            stage_timings: Default::default(),
        };
        let timed = transcript(heard(), true);
        assert_eq!(timed.text, "Hello there");
        let times: Vec<(&str, i64)> = timed
            .tokens
            .iter()
            .map(|token| (token.text.as_str(), token.t0_ms))
            .collect();
        assert_eq!(times, [(" Hello", 80), (" there", 480)]);
        assert!(transcript(heard(), false).tokens.is_empty());
    }
}
