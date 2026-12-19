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
}

impl TokenUsage {
    fn counts(input: u64, cached: Option<u64>, output: u64) -> Option<Self> {
        Some(Self {
            input_tokens: input,
            cached_input_tokens: cached.unwrap_or_default().min(input),
            output_tokens: output,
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
