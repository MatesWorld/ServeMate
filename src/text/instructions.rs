//! The cleanup instructions the owner wrote in place of the app's own.
//!
//! An app sends its own instructions with each cleanup. TalkMate's are put
//! together from fixed parts: what every cleanup is told, then a paragraph
//! for the writing style, then what the user's settings add. The server
//! knows the first two parts (`chat_instructions.rs`, a copy of the words
//! the app is built with), so it can put the owner's words in their place.
//! Instructions it does not know, such as another program's, stay as they
//! are.

use serde::{Deserialize, Serialize};

use super::chat_instructions as own;

/// One text for every style, and one for each style, least formal first. As
/// the owner's words, a `None` is a part left as the app wrote it. Words
/// saved for the old lowest style (`casual`), no longer offered, are dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instructions<Text = Option<String>> {
    #[serde(default)]
    pub base: Text,
    #[serde(default)]
    pub semi_casual: Text,
    #[serde(default)]
    pub semi_formal: Text,
    #[serde(default)]
    pub formal: Text,
}

/// The app's own words.
pub const OWN: Instructions<&str> = Instructions {
    base: own::BASE,
    semi_casual: own::VERY_CASUAL,
    semi_formal: own::CASUAL,
    formal: own::FORMAL,
};

impl Instructions {
    /// As saved: a text that is empty or the app's own is not the owner's.
    pub fn kept(self) -> Self {
        let kept = |text: Option<String>, own: &str| {
            text.map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty() && text != own)
        };
        Self {
            base: kept(self.base, OWN.base),
            semi_casual: kept(self.semi_casual, OWN.semi_casual),
            semi_formal: kept(self.semi_formal, OWN.semi_formal),
            formal: kept(self.formal, OWN.formal),
        }
    }

    /// `instructions` with the owner's words in place of the app's.
    pub fn apply(&self, instructions: String) -> String {
        if *self == Self::default() {
            return instructions;
        }
        let Some(after_base) = instructions.strip_prefix(OWN.base) else {
            return instructions;
        };
        let styles = [
            (OWN.semi_casual, &self.semi_casual),
            (OWN.semi_formal, &self.semi_formal),
            (OWN.formal, &self.formal),
        ];
        let styled = after_base.strip_prefix(own::BREAK).and_then(|after| {
            styles.into_iter().find_map(|(own, theirs)| {
                let rest = after.strip_prefix(own)?;
                Some((theirs.as_deref().unwrap_or(own), rest))
            })
        });
        let base = self.base.as_deref().unwrap_or(OWN.base);
        match styled {
            Some((style, rest)) => format!("{base}{}{style}{rest}", own::BREAK),
            None => format!("{base}{after_base}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owners_words_take_the_place_of_the_apps() {
        let theirs = Instructions {
            base: Some("Fix this dictation.".into()),
            formal: Some("Write like a lawyer.".into()),
            ..Instructions::default()
        };
        let sent = |style: &str| {
            format!(
                "{}

{style}

Format: an email.",
                OWN.base
            )
        };
        assert_eq!(
            theirs.apply(sent(OWN.formal)),
            "Fix this dictation.

Write like a lawyer.

Format: an email."
        );
        // A style they left alone keeps the app's words.
        assert_eq!(
            theirs.apply(sent(OWN.semi_casual)),
            format!(
                "Fix this dictation.

{}

Format: an email.",
                OWN.semi_casual
            )
        );
        // Another program's instructions are not the server's to change.
        assert_eq!(theirs.apply("Translate this.".into()), "Translate this.");
        assert_eq!(
            Instructions::default().apply(sent(OWN.formal)),
            sent(OWN.formal)
        );
    }

    #[test]
    fn only_words_that_differ_from_the_apps_are_kept() {
        let kept = Instructions {
            base: Some(format!("  {}  ", OWN.base)),
            semi_casual: Some("  ".into()),
            formal: Some(" Be stiff. ".into()),
            ..Instructions::default()
        }
        .kept();
        assert_eq!(
            kept,
            Instructions {
                formal: Some("Be stiff.".into()),
                ..Instructions::default()
            }
        );
    }
}
