//! Only counters from this request may travel with its reply. Never forward
//! the provider's raw usage object or account-wide limits.
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize)]
pub struct GeneratedText {
    #[serde(flatten)]
    pub reply: Reply,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
}

/// A model's reply: its text, or the `result` form when that was asked for
/// (see `result.rs`). It goes out as a `text` or a `result` field.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Text(String),
    Result(super::result::Form),
}

impl GeneratedText {
    pub fn text(text: String, usage: Option<TokenUsage>) -> Self {
        Self {
            reply: Reply::Text(text),
            usage,
        }
    }
}

impl From<String> for GeneratedText {
    fn from(text: String) -> Self {
        Self::text(text, None)
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct TokenUsage {
    // Includes cache reads and writes. Reasoning is part of output.
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    /// A recording as its provider counted it, where the provider prices
    /// speech by tokens. Not part of `input_tokens`.
    #[serde(skip_serializing_if = "is_zero")]
    audio_input_tokens: u64,
    /// Uncached image tokens (such as an active-window picture), where the
    /// provider prices images separately from text. Not part of `input_tokens`.
    #[serde(skip_serializing_if = "is_zero")]
    image_input_tokens: u64,
    /// Cached image tokens, billed at the cached-image rate. Not part of
    /// `input_tokens` or `cached_input_tokens`.
    #[serde(skip_serializing_if = "is_zero")]
    cached_image_input_tokens: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl TokenUsage {
    fn counts(input: u64, cached: Option<u64>, output: u64) -> Option<Self> {
        Some(Self {
            input_tokens: input,
            cached_input_tokens: cached.unwrap_or_default().min(input),
            output_tokens: output,
            audio_input_tokens: 0,
            image_input_tokens: 0,
            cached_image_input_tokens: 0,
        })
    }

    pub fn openai(response: &Value) -> Option<Self> {
        let u = &response["usage"];
        Self::counts(
            u["input_tokens"].as_u64()?,
            u["input_tokens_details"]["cached_tokens"].as_u64(),
            u["output_tokens"].as_u64()?,
        )
    }

    pub fn codex(total: &Value) -> Option<Self> {
        Self::counts(
            total["inputTokens"].as_u64()?,
            total["cachedInputTokens"].as_u64(),
            total["outputTokens"].as_u64()?,
        )
    }

    pub fn claude(response: &Value) -> Option<Self> {
        let u = &response["usage"];
        let cached = u["cache_read_input_tokens"].as_u64();
        let input = u["input_tokens"]
            .as_u64()?
            .checked_add(cached.unwrap_or_default())?
            .checked_add(
                u["cache_creation_input_tokens"]
                    .as_u64()
                    .unwrap_or_default(),
            )?;
        Self::counts(input, cached, u["output_tokens"].as_u64()?)
    }

    pub fn gemini(response: &Value) -> Option<Self> {
        let u = &response["usageMetadata"];
        Self::counts(
            u["promptTokenCount"].as_u64()?,
            u["cachedContentTokenCount"].as_u64(),
            u["candidatesTokenCount"]
                .as_u64()?
                .checked_add(u["thoughtsTokenCount"].as_u64().unwrap_or_default())?,
        )
    }

    /// A recording Gemini transcribed, from the `usage` of an Interactions
    /// reply. `None` unless Gemini said how many tokens the audio was.
    pub fn gemini_speech(response: &Value) -> Option<Self> {
        let u = &response["usage"];
        let audio = audio_tokens(&u["input_tokens_by_modality"], "tokens")?;
        Self::counts(
            u["total_input_tokens"].as_u64()?.saturating_sub(audio),
            u["total_cached_tokens"].as_u64(),
            u["total_output_tokens"]
                .as_u64()?
                .checked_add(u["total_thought_tokens"].as_u64().unwrap_or_default())?,
        )
        .map(|usage| Self {
            audio_input_tokens: audio,
            ..usage
        })
    }

    /// The same from the `usageMetadata` of a Live API message.
    pub fn gemini_live(u: &Value) -> Option<Self> {
        let audio = audio_tokens(&u["promptTokensDetails"], "tokenCount")?;
        Self::counts(
            u["promptTokenCount"].as_u64()?.saturating_sub(audio),
            u["cachedContentTokenCount"].as_u64(),
            u["responseTokenCount"]
                .as_u64()
                .unwrap_or_default()
                .checked_add(u["thoughtsTokenCount"].as_u64().unwrap_or_default())?,
        )
        .map(|usage| Self {
            audio_input_tokens: audio,
            ..usage
        })
    }

    /// One OpenAI Realtime response (`response.done`'s `response` object).
    /// Uncached audio tokens go in `audio_input_tokens`; uncached and cached
    /// image tokens go in `image_input_tokens` and `cached_image_input_tokens`
    /// so each modality is billed at its own rate with nothing counted twice.
    pub fn openai_realtime(response: &Value) -> Option<Self> {
        let u = &response["usage"];
        let total_input = u["input_tokens"].as_u64()?;
        let output = u["output_tokens"].as_u64()?;
        let details = &u["input_token_details"];
        let audio_total = details["audio_tokens"].as_u64()?;
        if audio_total == 0 {
            return None;
        }
        let cached_total = details["cached_tokens"]
            .as_u64()
            .unwrap_or_default()
            .min(total_input);
        let cached_audio = details["cached_tokens_details"]["audio_tokens"]
            .as_u64()
            .unwrap_or_default()
            .min(audio_total)
            .min(cached_total);
        let uncached_audio = audio_total.saturating_sub(cached_audio);
        let remaining_cached = cached_total.saturating_sub(cached_audio);
        let image_total = details["image_tokens"]
            .as_u64()
            .unwrap_or_default()
            .min(total_input.saturating_sub(audio_total));
        let cached_image = details["cached_tokens_details"]["image_tokens"]
            .as_u64()
            .unwrap_or_default()
            .min(image_total)
            .min(remaining_cached);
        let uncached_image = image_total.saturating_sub(cached_image);
        let text_and_cached_audio_input = total_input
            .saturating_sub(uncached_audio)
            .saturating_sub(image_total);
        let cached_non_image = cached_total.saturating_sub(cached_image);
        Self::counts(text_and_cached_audio_input, Some(cached_non_image), output).map(|usage| {
            Self {
                audio_input_tokens: uncached_audio,
                image_input_tokens: uncached_image,
                cached_image_input_tokens: cached_image,
                ..usage
            }
        })
    }
}

/// The audio tokens in a list of counts by modality, when it has any.
fn audio_tokens(by_modality: &Value, count: &str) -> Option<u64> {
    let audio: u64 = by_modality
        .as_array()?
        .iter()
        .filter(|part| {
            part["modality"]
                .as_str()
                .is_some_and(|modality| modality.eq_ignore_ascii_case("audio"))
        })
        .filter_map(|part| part[count].as_u64())
        .sum();
    (audio > 0).then_some(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_cache_and_reasoning_without_double_counting() {
        let expected = TokenUsage::counts(10, Some(4), 7);
        assert_eq!(
            TokenUsage::openai(
                &json!({"usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":4},"output_tokens":7}})
            ),
            expected
        );
        assert_eq!(
            TokenUsage::claude(
                &json!({"usage":{"input_tokens":5,"cache_creation_input_tokens":1,"cache_read_input_tokens":4,"output_tokens":7}})
            ),
            expected
        );
        assert_eq!(
            TokenUsage::gemini(
                &json!({"usageMetadata":{"promptTokenCount":10,"cachedContentTokenCount":4,"candidatesTokenCount":5,"thoughtsTokenCount":2}})
            ),
            expected
        );
        assert_eq!(TokenUsage::openai(&json!({})), None);
        // A recording's tokens are counted apart from the text around it.
        let heard = TokenUsage {
            audio_input_tokens: 1500,
            ..TokenUsage::counts(20, None, 7).unwrap()
        };
        assert_eq!(
            TokenUsage::gemini_speech(&json!({"usage":{"total_input_tokens":1520,
                "input_tokens_by_modality":[{"modality":"audio","tokens":1500},{"modality":"text","tokens":20}],
                "total_output_tokens":5,"total_thought_tokens":2}})).as_ref(),
            Some(&heard)
        );
        assert_eq!(
            TokenUsage::gemini_live(&json!({"promptTokenCount":1520,"responseTokenCount":7,
                "promptTokensDetails":[{"modality":"AUDIO","tokenCount":1500},{"modality":"TEXT","tokenCount":20}]})).as_ref(),
            Some(&heard)
        );
        assert_eq!(
            serde_json::to_value(&heard).unwrap(),
            json!({"input_tokens":20,"cached_input_tokens":0,"output_tokens":7,"audio_input_tokens":1500})
        );
        // Without the audio's own count the recording cannot be priced.
        assert_eq!(
            TokenUsage::gemini_speech(
                &json!({"usage":{"total_input_tokens":1520,"total_output_tokens":5}})
            ),
            None
        );
        assert_eq!(
            TokenUsage::openai_realtime(&json!({
                "usage": {
                    "input_tokens": 1000,
                    "output_tokens": 40,
                    "input_token_details": {
                        "audio_tokens": 300,
                        "text_tokens": 500,
                        "image_tokens": 200,
                        "cached_tokens": 180,
                        "cached_tokens_details": {
                            "audio_tokens": 50,
                            "text_tokens": 100,
                            "image_tokens": 30
                        }
                    }
                }
            })),
            Some(TokenUsage {
                input_tokens: 550,
                cached_input_tokens: 150,
                output_tokens: 40,
                audio_input_tokens: 250,
                image_input_tokens: 170,
                cached_image_input_tokens: 30,
            })
        );
        assert_eq!(
            TokenUsage::openai_realtime(&json!({
                "usage": {
                    "input_tokens": 400,
                    "output_tokens": 25,
                    "input_token_details": { "audio_tokens": 0, "text_tokens": 400 }
                }
            })),
            None
        );
        assert_eq!(
            serde_json::to_value(GeneratedText::from("hello".to_string())).unwrap(),
            json!({"text":"hello"})
        );
        let form = super::super::result::read(json!({"status":"answer","text":"Yes."})).unwrap();
        let reply = GeneratedText {
            reply: Reply::Result(form),
            usage: TokenUsage::counts(1, None, 2),
        };
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            json!({
                "result":{"status":"answer","text":"Yes.","reason":""},
                "usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":2}
            })
        );
    }
}
