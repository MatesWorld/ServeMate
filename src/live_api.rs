//! One authenticated local socket per recording. The desktop supplies mono
//! PCM16 at 16 kHz and an explicit end marker. A disconnect cancels the turn.
use crate::{
    cloud::{Delay, OPENAI},
    problem::ServerError,
};
use axum::extract::ws::{Message as Local, WebSocket};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::{timeout, Instant};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
};

#[derive(Deserialize)]
pub struct Options {
    delay: Delay,
    smart: bool,
}

fn limit_seconds(openai: bool) -> u64 {
    if openai {
        20 * 60
    } else {
        10 * 60
    }
}

pub async fn run(mut socket: WebSocket, id: String, key: String, options: Options) {
    if !matches!(
        timeout(
            Duration::from_secs(limit_seconds(id == OPENAI) + 60),
            stream(&mut socket, id == OPENAI, key, options)
        )
        .await,
        Ok(Ok(()))
    ) {
        let _ = socket.send(Local::Text(r#"{"error":true}"#.into())).await;
    }
}

// Errors from the upstream socket may contain credentials. Never forward them.
fn failed<T>(_: T) -> ServerError {
    ServerError::upstream("Live transcription failed")
}

fn setup(openai: bool, options: &Options) -> Value {
    if openai {
        json!({"type":"session.update","session":{"type":"transcription","audio":{"input":{
            "format":{"type":"audio/pcm","rate":24000},"turn_detection":null,
            "transcription":{"model":"gpt-live-transcribe","delay":options.delay}
        }}}})
    } else {
        json!({"setup":{"model":"models/gemini-transcribe-live-1",
            "generationConfig":{"responseModalities":["TEXT"]},
            "realtimeInputConfig":{"automaticActivityDetection":{"disabled":true}},
            "inputAudioTranscription":{"languageCodes":[],"mode":if options.smart {"SMART"}else{"VERBATIM"}}}})
    }
}

// Two 16 kHz samples give three 24 kHz samples. Keep the previous sample
// across packet boundaries, including when a packet has an odd sample count.
#[derive(Default)]
struct Resampler {
    previous: Option<i32>,
    even: bool,
}
impl Resampler {
    fn push(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len() * 3 / 2 + 2);
        for p in input.chunks_exact(2) {
            let n = i16::from_le_bytes([p[0], p[1]]) as i32;
            {
                let old = self.previous.unwrap_or(n);
                let value = if !self.even {
                    (2 * old + n) / 3
                } else {
                    (old + 2 * n) / 3
                };
                out.extend((value as i16).to_le_bytes());
            }
            if !self.even {
                out.extend((n as i16).to_le_bytes());
            }
            self.previous = Some(n);
            self.even = !self.even;
        }
        out
    }
}

#[derive(Default)]
struct Transcript {
    text: String,
    partial: String,
    /// The latest token counts Gemini sent for this recording, which it
    /// prices by. OpenAI prices a recording by its length.
    usage: Option<crate::text::TokenUsage>,
}
impl Transcript {
    fn update(
        &mut self,
        v: &Value,
        openai: bool,
        smart: bool,
        ended: bool,
    ) -> Result<Option<bool>, ServerError> {
        if v.get("error").is_some() {
            return Err(failed(()));
        }
        if openai {
            match v["type"].as_str() {
                Some("conversation.item.input_audio_transcription.delta") => self
                    .partial
                    .push_str(v["delta"].as_str().ok_or_else(|| failed(()))?),
                Some("conversation.item.input_audio_transcription.completed") if ended => {
                    self.text = v["transcript"].as_str().ok_or_else(|| failed(()))?.into();
                    self.partial.clear();
                    return Ok(Some(true));
                }
                Some("conversation.item.input_audio_transcription.failed") => {
                    return Err(failed(()))
                }
                _ => return Ok(None),
            }
        } else {
            if let Some(usage) = crate::text::TokenUsage::gemini_live(&v["usageMetadata"]) {
                self.usage = Some(usage);
            }
            let content = &v["serverContent"];
            let done =
                ended && (content["turnComplete"] == true || content["generationComplete"] == true);
            if let Some(input) = content.get("inputTranscription") {
                let text = input["text"].as_str().unwrap_or_default();
                if smart {
                    self.text.clear();
                }
                self.text.push_str(text);
                self.partial.clear();
            } else if let Some(text) = content["interimInputTranscription"]["text"].as_str() {
                self.partial = text.into();
            } else if !done {
                return Ok(None);
            }
            return Ok(Some(done));
        }
        Ok(Some(false))
    }
}

async fn stream(
    local: &mut WebSocket,
    openai: bool,
    key: String,
    options: Options,
) -> Result<(), ServerError> {
    let url = if openai {
        "wss://api.openai.com/v1/realtime?intent=transcription"
    } else {
        "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent"
    };
    let mut request = url.into_client_request().map_err(failed)?;
    let (header, value) = if openai {
        ("authorization", format!("Bearer {key}"))
    } else {
        ("x-goog-api-key", key)
    };
    let mut value =
        tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&value).map_err(failed)?;
    value.set_sensitive(true);
    request.headers_mut().insert(header, value);
    let (mut remote, _) = timeout(Duration::from_secs(12), connect_async(request))
        .await
        .map_err(failed)?
        .map_err(failed)?;
    remote
        .send(Message::text(setup(openai, &options).to_string()))
        .await
        .map_err(failed)?;
    let mut ready = false;
    let mut ended = false;
    let mut total = 0;
    let mut transcript = Transcript::default();
    let mut resampler = Resampler::default();
    let mut deadline = Instant::now() + Duration::from_secs(15);
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return Err(failed(())),
            audio = local.recv(), if ready && !ended => {
                let event = match audio.ok_or_else(|| failed(()))?.map_err(failed)? {
                    Local::Binary(pcm) if pcm.len() % 2 == 0 => {
                        total += pcm.len();
                        if total > limit_seconds(openai) as usize * 32000 {
                            return Err(failed(()));
                        }
                        if openai {
                            json!({"type":"input_audio_buffer.append","audio":STANDARD.encode(resampler.push(&pcm))})
                        } else {
                            json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":STANDARD.encode(pcm)}}})
                        }
                    }
                    Local::Text(s) if s == "end" => {
                        ended = true;
                        deadline = Instant::now() + Duration::from_secs(45);
                        if openai {
                            json!({"type":"input_audio_buffer.commit"})
                        } else {
                            json!({"realtimeInput":{"activityEnd":{}}})
                        }
                    }
                    Local::Close(_) => return Ok(()),
                    _ => continue,
                };
                remote.send(Message::text(event.to_string())).await.map_err(failed)?;
            }
            event = remote.next() => {
                let msg = event.ok_or_else(|| failed(()))?.map_err(failed)?;
                if !msg.is_text() && !msg.is_binary() {
                    continue;
                }
                let v: Value = serde_json::from_slice(&msg.into_data()).map_err(failed)?;
                if v["type"] == "session.updated" || v.get("setupComplete").is_some() {
                    if !ready && !openai {
                        let start = json!({"realtimeInput":{"activityStart":{}}});
                        remote.send(Message::text(start.to_string())).await.map_err(failed)?;
                    }
                    ready = true;
                    deadline = Instant::now() + Duration::from_secs(limit_seconds(openai));
                }
                if let Some(done) = transcript.update(&v, openai, options.smart, ended)? {
                    let text = format!("{}{}", transcript.text, if done { "" } else { &transcript.partial });
                    let mut result = json!({"text":text,"done":done});
                    if let Some(usage) = transcript.usage.as_ref().filter(|_| done) {
                        result["usage"] = serde_json::to_value(usage).map_err(failed)?;
                    }
                    local.send(Local::Text(result.to_string().into())).await.map_err(failed)?;
                    if done {
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn smart_replaces_and_verbatim_appends() {
        for smart in [false, true] {
            let mut t = Transcript::default();
            for s in ["one ", "two"] {
                let e =
                    json!({"serverContent":{"inputTranscription":{"text":s},"turnComplete":true}});
                assert_eq!(t.update(&e, false, smart, false).unwrap(), Some(false));
            }
            assert_eq!(t.text, if smart { "two" } else { "one two" });
            let clear = json!({"serverContent":{"inputTranscription":{}}});
            t.update(&clear, false, smart, false).unwrap();
            assert_eq!(t.text, if smart { "" } else { "one two" });
        }
    }
    #[test]
    fn gemini_token_counts_are_kept_for_the_final_message() {
        let mut t = Transcript::default();
        let counts = json!({"usageMetadata":{"promptTokenCount":320,"responseTokenCount":4,
            "promptTokensDetails":[{"modality":"AUDIO","tokenCount":300}]}});
        assert_eq!(t.update(&counts, false, true, true).unwrap(), None);
        assert_eq!(
            serde_json::to_value(&t.usage).unwrap(),
            json!({"input_tokens":20,"cached_input_tokens":0,"output_tokens":4,"audio_input_tokens":300})
        );
    }
    #[test]
    fn live_final_replaces_preview() {
        let mut t = Transcript::default();
        t.update(
            &json!({"type":"conversation.item.input_audio_transcription.delta","delta":"a"}),
            true,
            false,
            false,
        )
        .unwrap();
        assert_eq!(t.update(&json!({"type":"conversation.item.input_audio_transcription.completed","transcript":"A."}),true,false,true).unwrap(),Some(true));
        assert_eq!(t.text, "A.");
        assert!(t.partial.is_empty());
    }
    #[test]
    fn resampling_is_independent_of_packet_size() {
        let pcm: Vec<u8> = (0..16000i16).flat_map(i16::to_le_bytes).collect();
        let mut r = Resampler::default();
        let output: Vec<_> = pcm.chunks(74).flat_map(|p| r.push(p)).collect();
        assert_eq!(output.len(), 48000);
        assert_eq!(output, Resampler::default().push(&pcm));
    }
}
