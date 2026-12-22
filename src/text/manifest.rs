//! The models of the providers that keep a list here (`model_manifest.json`):
//! Claude Code and the API keys. The list in use is the one built in, or a
//! newer one in the signed model catalogue (`crate::models::model_manifest`),
//! so a new model needs no new ServeMate.
//!
//! Codex, ChatGPT and Antigravity say what they offer themselves. So does
//! Claude Code (see `claude_code.rs`): for it this list names the models
//! worth offering, and stands in until Claude Code has answered.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::config::Effort;

const BUILT_IN: &str = include_str!("model_manifest.json");

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Manifest {
    /// The day the list was written, as `2026-12-04`: an older list never
    /// replaces a newer one.
    updated: String,
    providers: BTreeMap<String, Listed>,
}

/// One provider's models, in the order a client lists them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Listed {
    /// The model a request without one runs, by id or alias: the first
    /// model when left out.
    #[serde(default)]
    default: Option<String>,
    pub models: Vec<ListedModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListedModel {
    pub id: String,
    pub name: String,
    /// Other names a request or an older setting may use for it, such as
    /// `opus`.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// How hard it can be asked to think, where the provider has no say.
    #[serde(default)]
    pub efforts: Vec<Effort>,
    /// Whether its provider offers Fast for it.
    #[serde(default)]
    pub fast: bool,
    /// Whether only some plans include it.
    #[serde(default)]
    pub plan_check: bool,
}

impl Listed {
    /// A list a server can use: it has models, each with an id, and its
    /// default is one of them.
    fn usable(&self) -> bool {
        !self.models.is_empty()
            && self.models.iter().all(|model| !model.id.trim().is_empty())
            && self
                .default
                .as_ref()
                .is_none_or(|default| self.model(default).is_some())
    }

    /// The model `name` is the id or an alias of.
    pub fn model(&self, name: &str) -> Option<&ListedModel> {
        self.models
            .iter()
            .find(|model| model.id == name)
            .or_else(|| {
                self.models
                    .iter()
                    .find(|model| model.aliases.iter().any(|alias| alias == name))
            })
    }

    /// The model a request without one runs, as the list names it: an id or
    /// an alias.
    pub fn default_name(&self) -> &str {
        self.default.as_deref().unwrap_or(&self.models[0].id)
    }
}

fn built_in() -> &'static Manifest {
    static BUILT: OnceLock<Manifest> = OnceLock::new();
    BUILT.get_or_init(|| {
        let manifest: Manifest =
            serde_json::from_str(BUILT_IN).expect("the built-in model list is valid");
        assert!(manifest.providers.values().all(Listed::usable));
        manifest
    })
}

/// The models of `provider` in the newest trusted list.
pub fn provider(provider: &str) -> Listed {
    listed(crate::models::model_manifest(), provider)
}

/// `provider`'s models in the signed list while that list is newer than the
/// built-in one and can be used, else the built-in ones. A newer list keeps
/// the built-in default while it still has it: a new recommendation moves
/// nobody.
fn listed(signed: Option<serde_json::Value>, provider: &str) -> Listed {
    let built_in = built_in();
    let ours = built_in
        .providers
        .get(provider)
        .expect("the built-in model list names every provider that uses it");
    let newer = signed
        .and_then(|json| serde_json::from_value::<Manifest>(json).ok())
        .filter(|signed| signed.updated > built_in.updated)
        .and_then(|mut signed| signed.providers.remove(provider))
        .filter(Listed::usable);
    let Some(mut newer) = newer else {
        return ours.clone();
    };
    if newer.model(ours.default_name()).is_some() {
        newer.default = Some(ours.default_name().to_string());
    }
    newer
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLAUDE: &str = "claude_code";

    fn newer(provider: serde_json::Value) -> serde_json::Value {
        json!({ "updated": "2999-01-01", "providers": { CLAUDE: provider } })
    }

    #[test]
    fn an_older_or_broken_list_is_not_used() {
        let ours = built_in().providers[CLAUDE].clone();
        assert_eq!(listed(None, CLAUDE), ours);
        assert_eq!(listed(Some(json!({})), CLAUDE), ours);
        // Its default must be one of its models.
        let lost = newer(json!({ "default": "gone", "models": [{ "id": "one", "name": "One" }] }));
        assert_eq!(listed(Some(lost), CLAUDE), ours);
        assert_eq!(listed(Some(newer(json!({ "models": [] }))), CLAUDE), ours);
        let list = |updated: &str| {
            json!({ "updated": updated, "providers": { CLAUDE: {
                "default": "new", "models": [{ "id": "new", "name": "New" }],
            } } })
        };
        assert_eq!(listed(Some(list("2000-01-01")), CLAUDE), ours);
        assert_eq!(
            listed(Some(list("2999-01-01")), CLAUDE).default_name(),
            "new"
        );
        // A newer list that leaves a provider out changes nothing for it.
        let other = built_in().providers["gemini_api"].clone();
        assert_eq!(listed(Some(list("2999-01-01")), "gemini_api"), other);
    }

    #[test]
    fn a_newer_list_adds_models_and_keeps_the_default() {
        let ours = built_in().providers[CLAUDE].clone();
        let kept = ours.model(ours.default_name()).unwrap();
        let current = listed(
            Some(newer(json!({
                "default": "claude-next",
                "models": [
                    { "id": "claude-next", "name": "Next", "fast": true },
                    { "id": kept.id, "name": kept.name, "aliases": kept.aliases },
                ],
            }))),
            CLAUDE,
        );
        assert!(current.model("claude-next").is_some_and(|model| model.fast));
        assert_eq!(current.default_name(), ours.default_name());
    }

    #[test]
    fn a_model_answers_to_its_id_and_its_aliases() {
        let list = built_in().providers[CLAUDE].clone();
        let opus = list.model("opus").unwrap();
        assert_eq!(list.model(&opus.id), Some(opus));
        assert!(list.model("claude-none").is_none());
    }
}
