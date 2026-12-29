//! Text providers: the ways ServeMate can run a text model. The chat
//! providers take instructions and an input and return the model's reply; the
//! local provider continues a prompt (see `local.rs`). What the instructions
//! or the prompt say is the caller's business.

mod acp;
pub mod antigravity;
pub mod chat_instructions;
pub mod chatgpt;
pub mod claude_code;
pub mod code_sign_in;
pub mod codex;
pub mod install;
pub mod instructions;
pub mod local;
pub mod manifest;
pub mod result;
mod standby;
mod usage;
pub use usage::{GeneratedText, Reply, TokenUsage};

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::changes::Changes;
use crate::config::{Effort, Settings};
use crate::models::Library;
pub use crate::problem::{Problem, ServerError as TextError};

/// One request for a model reply.
#[derive(Debug, Clone, Deserialize)]
pub struct TextRequest {
    /// What the model is told to do.
    pub instructions: String,
    /// The text it is told to do it to.
    pub input: String,
    /// A model of the provider; its default when absent.
    #[serde(default)]
    pub model: Option<String>,
    /// Whether the reply is the `result` form rather than text. Only
    /// `POST /v1/text/result` asks for it, so a server too old to know the
    /// form never runs a request written for it.
    #[serde(skip)]
    pub result: bool,
}

/// A request that is about to come, so its provider can get ready for it.
#[derive(Debug, Clone, Deserialize)]
pub struct WarmRequest {
    pub provider: String,
    /// The model the request will name; the provider's default when absent.
    #[serde(default)]
    pub model: Option<String>,
    /// How the request's prompt will start, for a model on this computer to
    /// read ahead.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The chat instructions for this recording, without its input. Older
    /// clients can still ask to prepare just the connection.
    #[serde(default)]
    pub instructions: Option<String>,
    /// For a result form. Older servers ignore this field instead of
    /// preparing an incompatible plain-text session.
    #[serde(default)]
    pub result_instructions: Option<String>,
    /// Only an active recording or writing session requests an API connection.
    #[serde(default)]
    pub preconnect: bool,
    /// Speech only: the model is in use now, so keep it quick to answer (see
    /// `Speech::keep_warm`). It is not loaded for this.
    #[serde(default)]
    pub keep_warm: bool,
}

/// A model a provider offers.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<Effort>,
    /// Whether its provider offers Fast for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
}

/// How a provider is asked for text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Instructions and an input, at `POST /v1/text`.
    Chat,
    /// A prompt to continue, at `POST /v1/completions`.
    Completion,
}

/// The one thing a person can do next with a chat provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Clean up with it.
    Use,
    /// Sign in, in a browser on the server's computer. For Antigravity, the
    /// browser may be anywhere: it shows a code to bring back.
    SignIn,
    /// Install its program on the server's computer, with its maker's
    /// official installer (`POST /v1/text/{id}/install`).
    Install,
    /// Sign in with its own program, then ask again (`POST /v1/text/check`).
    CheckAgain,
}

/// Whether a provider can take requests now, and what it would run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ProviderKind,
    pub ready: bool,
    /// Why it is not ready, as a code the caller can act on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
    /// What a person can do next; nothing for the provider in use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// The page `action` opens, when it opens one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<&'static str>,
    /// Whether it writes in the style it is asked for, whatever its model.
    pub writing_style: bool,
    /// Whether it can reply with the `result` form (`POST /v1/text/result`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub result: bool,
    /// The signed-in account, when the provider knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub models: Vec<ModelInfo>,
    /// The model a request without one runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// A model available for one-pass audio dictation on this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictation_model: Option<&'static str>,
    /// Whether it is set to answer in Fast, where a model offers that.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    /// Whether the signed-in account may use Fast now.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast_allowed: bool,
    /// Whether the provider refused Fast when it was last asked for.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fast_refused: bool,
    /// How hard its model is set to think; nothing where there is no choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The installed CLI version, when this provider runs a local CLI program.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The newest usable CLI version. Equal to `version` when current.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// Its program's install or update state, when the server can install or
    /// update it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install: Option<install::Install>,
}

/// The text providers of one server.
pub struct TextProviders {
    #[cfg(test)]
    pub status_calls: std::sync::atomic::AtomicUsize,
    settings: Arc<Settings>,
    pub antigravity: Arc<antigravity::Antigravity>,
    pub chatgpt: Arc<chatgpt::ChatGpt>,
    pub claude_code: Arc<claude_code::ClaudeCode>,
    pub codex: Arc<codex::Codex>,
    pub local: local::LocalText,
    pub installs: install::Installs,
}

impl TextProviders {
    pub fn new(settings: Arc<Settings>, library: Arc<Library>, changes: Changes) -> Self {
        Self {
            #[cfg(test)]
            status_calls: Default::default(),
            settings: Arc::clone(&settings),
            antigravity: Arc::new(antigravity::Antigravity::new(Arc::clone(&settings))),
            chatgpt: Arc::new(chatgpt::ChatGpt::new(Arc::clone(&settings))),
            claude_code: Arc::new(claude_code::ClaudeCode::new(Arc::clone(&settings))),
            codex: Arc::new(codex::Codex::new(settings)),
            local: local::LocalText::new(library),
            installs: install::Installs::new(changes),
        }
    }

    pub async fn statuses(&self) -> Vec<ProviderStatus> {
        #[cfg(test)]
        self.status_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (chatgpt, codex, claude_code, antigravity, ()) = tokio::join!(
            self.chatgpt.status(),
            self.codex.status(),
            self.claude_code.status(),
            self.antigravity.status(),
            self.installs.refresh_versions(),
        );
        let mut statuses = vec![
            chatgpt,
            codex,
            claude_code,
            antigravity,
            self.local.status(),
        ];
        statuses.extend(self.settings.get().cloud.statuses());
        self.installs.mark(&mut statuses);
        for status in &mut statuses {
            if status.id == claude_code::ID {
                status.result = claude_code::returns_results(status.version.as_deref());
            }
        }
        statuses
    }

    /// Gets a provider ready for a request that is about to come, so that
    /// the request does not wait for a sign-in to be renewed, a connection to
    /// open or a model to load. Nothing is reported: the request itself says
    /// what is wrong.
    pub async fn warm(&self, request: WarmRequest) {
        match request.provider.as_str() {
            chatgpt::ID => self.chatgpt.warm(request.model.is_none()).await,
            codex::ID => self.codex.warm(),
            claude_code::ID => {
                let result = request.result_instructions.is_some();
                if let Some(instructions) = request.result_instructions.or(request.instructions) {
                    let binary = self.installs.installed_binary(claude_code::ID);
                    if result
                        && binary.as_ref().is_some_and(|(version, _)| {
                            !claude_code::returns_results(Some(version))
                        })
                    {
                        return;
                    }
                    self.claude_code
                        .warm(request.model, instructions, result, binary)
                        .await;
                }
            }
            antigravity::ID => {
                self.antigravity
                    .warm(request.model, request.instructions)
                    .await
            }
            local::ID => {
                let model = request.model.or_else(|| self.local.status().default_model);
                if let Some(model) = model {
                    self.local.warm(&model, request.prompt);
                }
            }
            _ => {}
        }
    }

    pub async fn generate(
        &self,
        provider: &str,
        request: TextRequest,
    ) -> Result<GeneratedText, TextError> {
        if request.input.trim().is_empty() {
            return Err(TextError::new(Problem::BadRequest, "input is empty"));
        }
        // Never as text: the instructions were written for the form.
        if request.result && !fills_in_forms(provider, || self.installs.installed_version(provider))
        {
            return Err(TextError::new(
                Problem::BadRequest,
                format!("{provider} cannot reply with the result form"),
            ));
        }
        let started = std::time::Instant::now();
        let result = match provider {
            chatgpt::ID => self.chatgpt.generate(request).await,
            codex::ID => self.codex.generate(request).await,
            claude_code::ID => self.claude_code.generate(request).await,
            antigravity::ID => self
                .antigravity
                .generate(request)
                .await
                .map(GeneratedText::from),
            id if crate::cloud::APIS.contains(&id) => {
                crate::cloud::generate(&self.settings, id, request).await
            }
            other => {
                return Err(TextError::new(
                    Problem::UnknownProvider,
                    format!("no text provider is named {other:?}"),
                ))
            }
        };
        log::info!(
            "cleanup {provider}: total_ms={} success={}",
            started.elapsed().as_millis(),
            result.is_ok()
        );
        result
    }
}

/// Whether `provider` may be asked for the `result` form, with the version of
/// its installed program when that is known. Antigravity's agent has no
/// tools, and a Claude Code too old for the form would answer in text. One
/// not yet probed is asked all the same: it fills in the form or fails.
fn fills_in_forms(provider: &str, version: impl FnOnce() -> Option<String>) -> bool {
    match provider {
        antigravity::ID => false,
        claude_code::ID => {
            version().is_none_or(|version| claude_code::returns_results(Some(&version)))
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_goes_only_where_it_comes_back_as_a_form() {
        for provider in [chatgpt::ID, codex::ID]
            .into_iter()
            .chain(crate::cloud::APIS)
        {
            assert!(
                fills_in_forms(provider, || panic!("not a CLI version gate")),
                "{provider}"
            );
        }
        assert!(!fills_in_forms(antigravity::ID, || None));
        assert!(fills_in_forms(claude_code::ID, || Some("2.1.205".into())));
        assert!(fills_in_forms(claude_code::ID, || Some("2.2.0".into())));
        assert!(!fills_in_forms(claude_code::ID, || Some("2.1.204".into())));
        assert!(fills_in_forms(claude_code::ID, || None));
    }
}
