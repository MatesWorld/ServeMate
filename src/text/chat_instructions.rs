//! What a chat model is told to do with a dictation: the words an app's
//! cleanup sends, which ServeMate knows (see `instructions.rs`). Its page
//! shows them, and the owner may write their own in their place.
//!
//! The words built in are `chat_instructions.json`, a copy of TalkMate's
//! `core/src/cleanup/chat_instructions.json`, which its apps are built
//! with: keep the two files the same, byte for byte. Newer words can arrive
//! in the signed model catalogue (`chat_instructions` there), which the apps
//! follow too, so the words in use need no new ServeMate.
//!
//! The words were picked by measuring them on Claude's models.
//! Each part answers a failure that was seen: a model that carries out a
//! dictated request, translates mixed speech, repeats the text around the
//! cursor, or writes a note before its answer. Measure again before changing
//! them.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// What comes between the base, the style and what the settings add.
pub const BREAK: &str = "\n\n";

/// The only layout of the words this server reads.
const FORMAT: u32 = 1;
/// More than any wording needs: a list this long is a mistake.
const BASE_LIMIT: usize = 16_000;
const STYLE_LIMIT: usize = 2_000;
/// The tags an app writes its message in and reads the reply from. Words
/// that leave one out would break every cleanup.
const CONTRACT: [&str; 4] = ["<cleaned>", "<dictation>", "<cursor/>", "<document>"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatInstructions {
    pub format: u32,
    /// The day the words were written, as `2026-12-23`: older words never
    /// replace newer ones.
    pub updated: String,
    /// What every cleanup is told, whatever its style.
    pub base: String,
    /// One paragraph for each writing style, which follows `base`. Least
    /// formal first, as the apps name them: "very casual", "Casual" and
    /// "Formal.".
    pub very_casual: String,
    pub casual: String,
    pub formal: String,
}

impl ChatInstructions {
    fn usable(&self) -> bool {
        let day = self.updated.as_bytes();
        let dated = day.len() == 10
            && day.iter().enumerate().all(|(at, byte)| match at {
                4 | 7 => *byte == b'-',
                _ => byte.is_ascii_digit(),
            });
        let sized = |text: &str, limit| !text.trim().is_empty() && text.len() <= limit;
        self.format == FORMAT
            && dated
            && sized(&self.base, BASE_LIMIT)
            && [&self.very_casual, &self.casual, &self.formal]
                .into_iter()
                .all(|style| sized(style, STYLE_LIMIT))
            && CONTRACT.iter().all(|tag| self.base.contains(tag))
    }
}

/// The words this server was built with.
pub fn built_in() -> &'static ChatInstructions {
    static BUILT: OnceLock<ChatInstructions> = OnceLock::new();
    BUILT.get_or_init(|| {
        let built: ChatInstructions = serde_json::from_str(include_str!("chat_instructions.json"))
            .expect("the built-in chat instructions are valid");
        assert!(built.usable());
        built
    })
}

/// The words in use: those of the signed catalogue while they are newer
/// than the built-in ones and can be used, else the built-in ones.
pub fn current() -> ChatInstructions {
    newest(crate::models::chat_instructions())
}

fn newest(signed: Option<serde_json::Value>) -> ChatInstructions {
    signed
        .and_then(|json| serde_json::from_value::<ChatInstructions>(json).ok())
        .filter(|signed| signed.usable() && signed.updated > built_in().updated)
        .unwrap_or_else(|| built_in().clone())
}

#[cfg(test)]
pub(crate) fn newer_words() -> ChatInstructions {
    let built = built_in();
    ChatInstructions {
        updated: "2999-01-01".into(),
        base: format!("New words. {}", built.base),
        very_casual: "New very casual.".into(),
        casual: "New casual.".into(),
        formal: "New formal.".into(),
        ..built.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_words_that_keep_the_contract_are_used() {
        let used = |change: &dyn Fn(&mut ChatInstructions)| {
            let mut words = newer_words();
            change(&mut words);
            newest(Some(serde_json::to_value(&words).unwrap())) == words
        };
        assert!(used(&|_| {}));
        assert_eq!(newest(None), *built_in());
        assert_eq!(newest(Some(serde_json::json!({}))), *built_in());
        assert!(!used(&|words| words.format = 2));
        assert!(!used(&|words| words.updated = built_in().updated.clone()));
        assert!(!used(&|words| words.updated = "tomorrow".into()));
        assert!(!used(&|words| words.formal = " ".into()));
        assert!(!used(&|words| words.casual = "a".repeat(STYLE_LIMIT + 1)));
        assert!(!used(&|words| words.base.push_str(&"a".repeat(BASE_LIMIT))));
        for tag in CONTRACT {
            assert!(!used(&|words| words.base = words.base.replace(tag, "")));
        }
        // A field this server does not know is no reason to refuse the words.
        let mut extended = serde_json::to_value(newer_words()).unwrap();
        extended["note"] = "later".into();
        assert_eq!(newest(Some(extended)), newer_words());
    }
}
