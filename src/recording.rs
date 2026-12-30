//! Audio shared by the local subscription dictation endpoints.
use crate::problem::{Problem, ServerError};
use base64::Engine;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Recording {
    /// Mono 16 kHz signed PCM16, as for /v1/speech.
    pub audio: String,
    pub instructions: String,
}

pub fn pcm16_bytes(audio: &str) -> Result<Vec<u8>, ServerError> {
    let invalid = || {
        ServerError::new(
            Problem::BadRequest,
            "Expected up to 20 minutes of mono PCM16 audio",
        )
    };
    let encoding = base64::engine::general_purpose::STANDARD;
    let raw = encoding.decode(audio).map_err(|_| invalid())?;
    if raw.is_empty() || raw.len() % 2 != 0 || raw.len() > 20 * 60 * 16000 * 2 {
        return Err(invalid());
    }
    Ok(raw)
}

pub fn wav_base64(audio: &str) -> Result<String, ServerError> {
    let failed = || ServerError::upstream("Could not encode the recording");
    let raw = pcm16_bytes(audio)?;
    let encoding = base64::engine::general_purpose::STANDARD;
    let mut wav = std::io::Cursor::new(Vec::with_capacity(44 + raw.len()));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(&mut wav, spec).map_err(|_| failed())?;
    for pair in raw.chunks_exact(2) {
        writer
            .write_sample(i16::from_le_bytes([pair[0], pair[1]]))
            .map_err(|_| failed())?;
    }
    writer.finalize().map_err(|_| failed())?;
    Ok(encoding.encode(wav.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recording_is_an_inline_wav_not_a_path() {
        for bad in ["", "YQ==", "file:///private.wav"] {
            assert!(wav_base64(bad).is_err());
        }
        let encoded = wav_base64("AQD//w==").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let wav = hound::WavReader::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(wav.spec().sample_rate, 16000);
        assert_eq!(
            wav.into_samples::<i16>()
                .map(|s| s.unwrap())
                .collect::<Vec<_>>(),
            [1, -1]
        );
    }
}
