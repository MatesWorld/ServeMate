//! One ServeMate: its settings, models, providers and devices, and
//! everything a client shows about them (see [`Status`]). The HTTP routes
//! (`http.rs`), the agent tools (`mcp.rs`) and the command line all act on it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Serialize;

use crate::apps::{App, Apps};
use crate::changes::Changes;
use crate::cloud::Route;
use crate::config::{CleanupChoice, Config, Settings};
use crate::devices::{Device, Devices, CODE_LIFETIME};
use crate::http::API_VERSION;
use crate::models::{catalogue, is_custom, Library, ModelKind, ModelStatus, PlanCard};
use crate::network;
use crate::problem::{Problem, ServerError};
use crate::speech::{Speech, SpeechRequest};
use crate::styling::{CategoryStyles, Seen, ShownPlace};
use crate::text::instructions::{self, Instructions};
use crate::text::{antigravity, chatgpt, claude_code, codex, install, local};
use crate::text::{Action, ProviderKind, ProviderStatus, TextProviders, TextRequest};
use crate::tls::Tls;

/// How long a status waits for the text providers when they never said
/// what they are.
const FIRST_ASK: Duration = Duration::from_secs(2);

/// Only poll quickly for accounts that supply live model lists. Claude Code
/// is asked for its models once an hour, whenever a status is.
fn refresh_after(providers: &[ProviderStatus]) -> Duration {
    let ready = |id| providers.iter().any(|p| p.id == id && p.ready);
    if ready(chatgpt::ID) {
        Duration::from_secs(60)
    } else if ready(antigravity::ID) {
        Duration::from_secs(600)
    } else {
        Duration::from_secs(3600)
    }
}

pub struct Server {
    /// The parent and the stop command both wake the serving loop.
    pub shutdown: Arc<tokio::sync::Notify>,
    pub settings: Arc<Settings>,
    pub library: Arc<Library>,
    pub text: TextProviders,
    pub speech: Arc<Speech>,
    pub devices: Devices,
    /// The apps that use the server, each with its section on the settings
    /// page (see `apps.rs`).
    pub apps: Arc<Apps>,
    /// Told whenever something a client shows may have changed.
    pub changes: Changes,
    /// The apps and websites dictated in since the server started.
    pub seen: Seen,
    /// What the text providers last said of themselves. Asking them takes
    /// time, so a status stream reads this.
    providers: Mutex<Option<Vec<ProviderStatus>>>,
    /// When they were last asked.
    providers_asked: Mutex<Option<Instant>>,
    /// Whether a status stream has asked them, for want of an answer.
    asked: AtomicBool,
    /// The speech models being got ready ahead of their use.
    preparing: Mutex<HashSet<&'static str>>,
    /// The port this run listens on, when it is not the saved one.
    port: AtomicU16,
    /// Whether other devices can reach the server now (see `network.rs`).
    on_network: AtomicBool,
    /// The key and certificate other devices reach the server with, read
    /// or made when first needed (see `tls.rs`).
    tls: OnceLock<Tls>,
}

impl Server {
    pub fn new(settings: Arc<Settings>) -> Arc<Self> {
        let changes = Changes::default();
        let library = Arc::new(Library::watched(settings.home(), changes.clone()));
        Arc::new(Self {
            shutdown: Arc::default(),
            text: TextProviders::new(Arc::clone(&settings), Arc::clone(&library), changes.clone()),
            speech: Arc::new(Speech::new(Arc::clone(&library))),
            devices: Devices::open(settings.home(), changes.clone()),
            apps: Arc::new(Apps::open(settings.home(), changes.clone())),
            port: AtomicU16::new(settings.get().port),
            library,
            settings,
            changes,
            seen: Seen::default(),
            providers: Mutex::new(None),
            providers_asked: Mutex::new(None),
            asked: AtomicBool::new(false),
            preparing: Mutex::new(HashSet::new()),
            on_network: AtomicBool::new(false),
            tls: OnceLock::new(),
        })
    }

    /// Only a bundled app can move a selection when its release removes
    /// the old model. Standalone ServeMate never edits the user's choices.
    pub fn move_off_retired_models(&self) {
        if !crate::models::app_managed() {
            return;
        }
        self.apply_app_retirements();
    }

    fn apply_app_retirements(&self) {
        let catalogue = catalogue();
        // The speech and the cleanup model to move to, where they move.
        let moves = |config: &Config| {
            let speech = config
                .speech_model
                .as_deref()
                .filter(|id| !is_custom(id) && catalogue.speech_model(id).is_none())
                .map(|_| catalogue.speech_default.model.as_str());
            let cleanup = config
                .cleanup
                .as_ref()
                .filter(|choice| choice.provider == local::ID)
                .and_then(|choice| choice.model.as_deref())
                .filter(|id| !is_custom(id) && catalogue.text_model(id).is_none())
                .map(|_| catalogue.text_default());
            (speech, cleanup)
        };
        if moves(&self.settings.get()) == (None, None) {
            return;
        }
        let mut moved = false;
        let updated = self.settings.update(|config| {
            let (speech, cleanup) = moves(&*config);
            if let Some(id) = speech {
                config.speech_model = Some(id.to_string());
            }
            if let (Some(id), Some(choice)) = (cleanup, config.cleanup.as_mut()) {
                choice.model = Some(id.to_string());
            }
            moved = speech.is_some() || cleanup.is_some();
        });
        match updated {
            Ok(config) if moved => {
                log::info!(
                    "The models in use are now {} and {:?}",
                    config.speech_model.unwrap_or_default(),
                    config.cleanup.and_then(|choice| choice.model)
                );
                self.changes.tell();
            }
            Ok(_) => {}
            Err(error) => log::warn!("The retired models were not left: {error:#}"),
        }
    }

    /// The server's TLS key and certificate, made on its first start.
    pub fn tls(&self) -> anyhow::Result<&Tls> {
        if let Some(tls) = self.tls.get() {
            return Ok(tls);
        }
        let tls = Tls::open(self.settings.home())?;
        Ok(self.tls.get_or_init(|| tls))
    }

    /// Whether this computer shares its models with other devices: only
    /// while one is added, or while a pairing code can add one.
    pub fn shares(&self) -> bool {
        self.devices.shares()
    }

    pub fn on_network(&self) -> bool {
        self.on_network.load(Ordering::Relaxed)
    }

    pub fn set_on_network(&self, on_network: bool) {
        if self.on_network.swap(on_network, Ordering::Relaxed) != on_network {
            self.changes.tell();
        }
    }

    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed)
    }

    pub fn set_port(&self, port: u16) {
        self.port.store(port, Ordering::Relaxed);
    }

    /// Makes a pairing code and the link a phone reads from its QR code,
    /// which names the server's key by its `fingerprint`.
    pub fn start_pairing(&self, fingerprint: &[u8; 32]) -> PairingCode {
        let code = self.devices.start_pairing();
        // When the code runs out the server may stop sharing, and nothing
        // else would say so.
        let changes = self.changes.clone();
        tokio::spawn(async move {
            tokio::time::sleep(CODE_LIFETIME + Duration::from_millis(100)).await;
            changes.tell();
        });
        PairingCode {
            link: network::pairing_link(
                &self.settings.get().id,
                self.port(),
                &code.secret,
                fingerprint,
            ),
            code: code.digits,
            expires_in: CODE_LIFETIME.as_secs(),
        }
    }

    /// Starts a ChatGPT sign-in and returns the page to open in a browser on
    /// this computer. The status says when the browser is done.
    pub async fn sign_in_chatgpt(self: &Arc<Self>) -> Result<String, ServerError> {
        let working = self.changes.work();
        let started = self.text.chatgpt.begin_sign_in().await?;
        let finished = started.finished;
        let server = Arc::clone(self);
        tokio::spawn(async move {
            let _ = finished.await;
            drop(working);
            server.ask_providers().await;
        });
        Ok(started.url)
    }

    /// Starts the sign-in of Claude Code's or Antigravity's own program and
    /// returns its page, to open in any browser. The status says when it is
    /// done: with the code the page shows ([`Self::finish_sign_in`]), or by
    /// itself when the browser came back to the program on this computer.
    pub async fn begin_sign_in(self: &Arc<Self>, provider: &str) -> Result<String, ServerError> {
        let working = self.changes.work();
        let (page, mut ended) = match provider {
            claude_code::ID => self.text.claude_code.begin_sign_in().await?,
            antigravity::ID => self.text.antigravity.begin_sign_in().await?,
            other => {
                return Err(ServerError::new(
                    Problem::UnknownProvider,
                    format!("{other:?} has no sign-in with a code"),
                ))
            }
        };
        let server = Arc::clone(self);
        tokio::spawn(async move {
            let signed_in = ended.wait_for(|ended| *ended == Some(true)).await.is_ok();
            drop(working);
            if signed_in {
                server.text.claude_code.check_again().await;
                server.text.antigravity.check_again().await;
                server.ask_providers().await;
            }
        });
        Ok(page)
    }

    /// Finishes a sign-in [`Self::begin_sign_in`] started, with the code its
    /// page showed.
    pub async fn finish_sign_in(&self, provider: &str, code: &str) -> Result<(), ServerError> {
        let _working = self.changes.work();
        match provider {
            claude_code::ID => self.text.claude_code.finish_sign_in(code).await,
            antigravity::ID => self.text.antigravity.finish_sign_in(code).await,
            other => Err(ServerError::new(
                Problem::UnknownProvider,
                format!("{other:?} has no sign-in with a code"),
            )),
        }
    }

    /// Starts installing `provider`'s program with its maker's official
    /// installer when missing, or updating it in place when already installed.
    /// The status shows it running, then the refreshed result.
    pub fn install(self: &Arc<Self>, provider: &str) -> Result<(), ServerError> {
        if !install::is_managed(provider) {
            return Err(ServerError::new(
                Problem::UnknownProvider,
                format!("the server cannot install {provider:?}"),
            ));
        }
        let existing = install::target(provider);
        let for_install = existing.is_none();
        if !self.text.installs.begin(provider, for_install) {
            return Ok(());
        }
        self.changes.tell();
        let server = Arc::clone(self);
        let provider = provider.to_string();
        tokio::spawn(async move {
            let (ran, before_version) = match existing {
                None => {
                    let ran = match install::install_command(&provider) {
                        Some(command) => install::run_install(&provider, command).await,
                        None => false,
                    };
                    (ran, None)
                }
                Some(target) => {
                    let before = match server.text.installs.installed_version(&provider) {
                        Some(version) => Some(version),
                        None => install::probe_version(&provider, &target.runtime).await,
                    };
                    match provider.as_str() {
                        antigravity::ID => server.text.antigravity.stop().await,
                        claude_code::ID => server.text.claude_code.stop_warm().await,
                        codex::ID => server.text.codex.stop_warm(),
                        _ => {}
                    }
                    let ran = install::run_update(&provider, &target.updater).await;
                    (ran, before)
                }
            };
            server.text.installs.invalidate(&provider);
            match provider.as_str() {
                codex::ID => server.text.codex.check_again().await,
                claude_code::ID => server.text.claude_code.check_again().await,
                antigravity::ID => server.text.antigravity.check_again().await,
                _ => {}
            }
            let asked = server.ask_providers().await;
            let status = asked.iter().find(|status| status.id == provider);
            let still_installed = status.is_some_and(|status| {
                status.action != Some(Action::Install)
                    && status.problem != Some(Problem::NotInstalled)
            });
            let succeeded = if for_install {
                ran && still_installed
            } else {
                let after_version = status.and_then(|status| status.version.as_deref());
                install::update_succeeded(
                    ran,
                    still_installed,
                    before_version.as_deref(),
                    after_version,
                )
            };
            server.text.installs.end(&provider, succeeded);
            server.changes.tell();
        });
        Ok(())
    }

    /// Gets a speech model ready ahead of its first use: loads it, which on
    /// Windows and Linux also tests once which device runs it faster. The
    /// status shows the model as `preparing` meanwhile. A model that is not
    /// downloaded is left alone.
    pub fn prepare_speech(self: &Arc<Self>, id: &str) {
        let Ok(model) = self.library.model(id, ModelKind::Speech) else {
            return;
        };
        if self.library.installed(&model).is_err() {
            return;
        }
        let started = self
            .preparing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(model.id);
        // It is being got ready already.
        if !started {
            return;
        }
        self.changes.tell();
        let server = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // A second of silence: transcribing it loads the model.
            let request = SpeechRequest {
                model: model.id.to_string(),
                audio: base64::engine::general_purpose::STANDARD.encode(vec![0u8; 32_000]),
                language: None,
                vocabulary: Vec::new(),
                token_times: false,
            };
            let never_stopped = transcribe_cpp::CancelToken::new();
            if let Err(error) = server.speech.transcribe(&request, &never_stopped) {
                log::warn!("{} could not be got ready: {error}", model.name);
            }
            server
                .preparing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(model.id);
            server.changes.tell();
        });
    }

    /// Makes the speech side let go of a model. A decode holds the speech
    /// model; this waits for it off the request threads.
    async fn release_speech(&self, id: &str) -> Result<(), ServerError> {
        let speech = Arc::clone(&self.speech);
        let model = id.to_string();
        tokio::task::spawn_blocking(move || speech.unload(&model))
            .await
            .map_err(|error| ServerError::upstream(format!("removal stopped: {error}")))
    }

    /// Removes a model's file unless the model is in use, and says whether
    /// it did. For a delete that waited for its Undo: the model may have been
    /// chosen meanwhile, from here or from another device, and it then stays.
    pub async fn remove_unused_model(&self, id: &str) -> Result<bool, ServerError> {
        if in_use(&self.settings.get(), &self.library, id) || self.apps.uses_model(id) {
            return Ok(false);
        }
        self.release_speech(id).await?;
        let library = Arc::clone(&self.library);
        let settings = Arc::clone(&self.settings);
        let apps = Arc::clone(&self.apps);
        let model = id.to_string();
        self.text
            .local
            .unloaded(id, move || {
                // Both choices can change while waiting for inference.
                // Hold them through removal, including the final check.
                settings.hold(|config| {
                    apps.with_model_usage(&model, |used| {
                        if used || in_use(config, &library, &model) {
                            return Ok(false);
                        }
                        library.remove(&model).map(|()| true)
                    })
                })
            })
            .await?
    }

    /// Removes a model's file, after whatever runs it lets go of it.
    pub async fn remove_model(&self, id: &str) -> Result<(), ServerError> {
        self.release_speech(id).await?;
        let library = Arc::clone(&self.library);
        let model = id.to_string();
        self.text
            .local
            .unloaded(id, move || library.remove(&model))
            .await??;
        // A model that is gone is no longer the one in use.
        let cleans = |choice: &CleanupChoice| cleans_with(choice, id);
        if uses(&self.settings.get(), id) {
            self.settings
                .update(|config| {
                    config.speech_model.take_if(|model| model.as_str() == id);
                    config.cleanup.take_if(|choice| cleans(choice));
                })
                .map_err(|error| ServerError::upstream(format!("{error:#}")))?;
            self.changes.tell();
        }
        Ok(())
    }

    /// Asks a chat provider for a reply. A request that fails may have found
    /// the provider's sign-in gone, which nothing else tells the status
    /// streams: the providers are asked again, without holding the failure back.
    pub async fn generate_text(
        self: &Arc<Self>,
        provider: &str,
        request: TextRequest,
    ) -> Result<crate::text::GeneratedText, ServerError> {
        let request = TextRequest {
            instructions: self.settings.get().instructions.apply(request.instructions),
            ..request
        };
        let reply = self.text.generate(provider, request).await;
        // So may one that learned what the account's plan allows.
        if reply.is_err() || self.text.claude_code.learned() {
            let server = Arc::clone(self);
            tokio::spawn(async move { server.ask_providers().await });
        }
        reply
    }

    /// Asks every text provider about itself now, and keeps the answers for
    /// the status streams.
    pub async fn ask_providers(&self) -> Vec<ProviderStatus> {
        *self
            .providers_asked
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        let asked = self.text.statuses().await;
        let mut known = self.providers.lock().unwrap_or_else(|e| e.into_inner());
        if known.as_ref() != Some(&asked) {
            *known = Some(asked.clone());
            drop(known);
            self.changes.tell();
        }
        asked
    }

    /// What the text providers last said. Until they said anything they are
    /// asked once, and waited for only briefly: a provider that is slow or
    /// cannot be reached must not hold the status back. The asking goes on,
    /// and tells the status streams when it is done.
    pub async fn known_providers(self: &Arc<Self>) -> Vec<ProviderStatus> {
        self.known_or_asked(true).await
    }

    /// The same for a status stream, which does not wait where dictation
    /// needs none of them: an app loads the speech model once it has the
    /// first status.
    pub async fn streamed_providers(self: &Arc<Self>) -> Vec<ProviderStatus> {
        self.known_or_asked(!self.dictates_here()).await
    }

    /// Whether dictation runs on this computer alone, with its speech model
    /// downloaded. Any other first status waits for the providers, or it
    /// would show the one in use as not ready.
    fn dictates_here(&self) -> bool {
        let config = self.settings.get();
        matches!(config.cloud.speech, None | Some(Route::Local))
            && config
                .cleanup
                .is_none_or(|choice| choice.provider == local::ID)
            && config.speech_model.is_some_and(|id| {
                self.library
                    .model(&id, ModelKind::Speech)
                    .is_ok_and(|model| self.library.installed(&model).is_ok())
            })
    }

    async fn known_or_asked(self: &Arc<Self>, wait: bool) -> Vec<ProviderStatus> {
        let known = self
            .providers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(known) = known {
            let mut asked = self
                .providers_asked
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if asked.is_none_or(|at| at.elapsed() >= refresh_after(&known)) {
                // Multiple status streams share one refresh.
                *asked = Some(Instant::now());
                let server = Arc::clone(self);
                tokio::spawn(async move { server.ask_providers().await });
            }
            return known;
        }
        if self.asked.swap(true, Ordering::Relaxed) {
            return Vec::new();
        }
        let server = Arc::clone(self);
        // A task of its own: the wait may end, but a provider that is
        // renewing its sign-in must finish that.
        let asking = tokio::spawn(async move { server.ask_providers().await });
        if !wait {
            return Vec::new();
        }
        match tokio::time::timeout(FIRST_ASK, asking).await {
            Ok(Ok(asked)) => asked,
            _ => Vec::new(),
        }
    }

    /// Everything a client shows, with the text providers as `text` has them.
    pub fn status(&self, mut text: Vec<ProviderStatus>) -> Status {
        let config = self.settings.get();
        self.text.installs.mark(&mut text);
        let new_models = self.new_models(&config);
        // The models on this computer change with every download.
        let own_models = self.text.local.status();
        match text.iter_mut().find(|provider| provider.id == local::ID) {
            Some(provider) => *provider = own_models,
            None => text.push(own_models),
        }
        let cleanup = config.cleanup.map(|mut choice| {
            // An import can be missing on disk after a restart. Keep the saved choice.
            if choice.provider == local::ID
                && choice.model.as_deref().is_some_and(|id| {
                    is_custom(id) && self.library.model(id, ModelKind::Text).is_err()
                })
            {
                choice.model = None;
            }
            // Not there while the chat providers have yet to say what they are.
            let provider = text.iter().find(|provider| provider.id == choice.provider);
            let model = choice
                .model
                .or_else(|| provider.and_then(|provider| provider.default_model.clone()))
                // A short name such as `opus` is shown as the model it runs.
                .map(|model| match choice.provider.as_str() {
                    claude_code::ID => self.text.claude_code.exact_model(Some(&model)),
                    _ => model,
                });
            let (kind, own) = if choice.provider == local::ID {
                let own = model
                    .as_deref()
                    .and_then(|model| self.library.model(model, ModelKind::Text).ok());
                (ProviderKind::Completion, own)
            } else {
                (ProviderKind::Chat, None)
            };
            CleanupStatus {
                ready: provider.is_some_and(|provider| provider.ready)
                    && (choice.provider != local::ID
                        || own
                            .as_ref()
                            .is_some_and(|model| self.library.installed(model).is_ok())),
                // Every chat provider follows a style; a model here may not.
                writing_style: kind == ProviderKind::Chat
                    || own.is_some_and(|own| own.writing_style),
                provider: choice.provider,
                kind,
                model,
            }
        });
        // The provider in use needs no button to use it.
        if let Some(cleanup) = cleanup.as_ref().filter(|cleanup| cleanup.ready) {
            for provider in text.iter_mut().filter(|p| p.id == cleanup.provider) {
                provider.action = None;
            }
        }
        let preparing = self.preparing.lock().unwrap_or_else(|e| e.into_inner());
        let mut models = self.library.statuses();
        for model in &mut models {
            model.preparing = preparing.contains(model.id);
        }
        let speech = config.speech_model.map(|id| {
            if is_custom(&id) && !models.iter().any(|m| m.id == id && m.installed) {
                fallback_speech(&models)
            } else {
                id
            }
        });
        Status {
            name: crate::http::PROTOCOL_NAME,
            version: env!("CARGO_PKG_VERSION"),
            api: API_VERSION,
            id: config.id,
            computer: network::computer_name(),
            system: network::system(),
            models,
            new_models,
            plan: &catalogue().plan,
            text,
            cloud: config.cloud,
            speech,
            cleanup,
            writing_style: config.writing_style,
            automatic_styling: config.automatic_styling,
            category_styles: config.category_styles,
            places: self.seen.shown(&config.chosen_places),
            dictation_languages: config.dictation_languages,
            auto_detect_language: config.auto_detect_language,
            devices: self.devices.list(),
            apps: self.apps.list(),
            pairing: self.devices.pairing(),
            pairing_digits: self.devices.pairing_digits(),
            working: self.changes.working(),
            on_network: self.on_network(),
            instructions: config.instructions,
            own_instructions: instructions::own(),
            chat_instructions: crate::text::chat_instructions::current(),
            // Don't open a UDP route probe during local-only dictation.
            addresses: if !cfg!(windows) || self.shares() {
                network::addresses()
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            } else {
                Vec::new()
            },
        }
    }
}

impl Server {
    /// The newer models (see `replaces` in the catalogue) offered for the
    /// speech and the cleanup model in use, that the user was not asked
    /// about yet and was not moved to by an earlier server.
    pub fn new_models(&self, config: &Config) -> Vec<&'static str> {
        let catalogue = catalogue();
        let cleanup = config
            .cleanup
            .as_ref()
            .filter(|choice| choice.provider == local::ID)
            .and_then(|choice| choice.model.as_deref());
        let asked = |id: &&str| {
            config
                .answered_new_models
                .iter()
                .chain(&config.moved_to_new_models)
                .any(|done| done == id)
        };
        [
            (config.speech_model.as_deref(), ModelKind::Speech),
            (cleanup, ModelKind::Text),
        ]
        .into_iter()
        .filter_map(|(id, kind)| catalogue.newer(id?, kind))
        .map(|model| model.id)
        .filter(|id| !asked(id))
        .collect()
    }
}

/// Whether `id` is the speech model or the cleanup model these settings use.
fn uses(config: &Config, id: &str) -> bool {
    config.speech_model.as_deref() == Some(id)
        || config
            .cleanup
            .as_ref()
            .is_some_and(|choice| cleans_with(choice, id))
}

/// Whether these settings use `id`, by its name or without one: cleanup
/// with the models on this computer and no model chosen runs the first one
/// that is installed.
fn in_use(config: &Config, library: &Library, id: &str) -> bool {
    let unnamed = config
        .cleanup
        .as_ref()
        .is_some_and(|choice| choice.provider == local::ID && choice.model.is_none());
    let first = || {
        library
            .statuses()
            .into_iter()
            .find(|model| model.kind == ModelKind::Text && model.installed)
    };
    uses(config, id) || (unnamed && first().is_some_and(|model| model.id == id))
}

/// Whether a cleanup choice is the model `id` on this computer.
fn cleans_with(choice: &CleanupChoice, id: &str) -> bool {
    choice.provider == local::ID && choice.model.as_deref() == Some(id)
}

/// Everything a client shows about the server. `GET /v1/status` gives it
/// once, and `GET /v1/events` again whenever it changes.
#[derive(Serialize)]
pub struct Status {
    name: &'static str,
    version: &'static str,
    api: u32,
    /// Stays the same for this server, whatever address it is reached at.
    id: String,
    /// The computer's name, as its owner knows it.
    computer: &'static str,
    system: &'static str,
    /// The models that run on this computer, each with its card and whether
    /// it is downloaded, in the order they are listed.
    models: Vec<ModelStatus>,
    /// Newer models the user is asked to download: for the speech and the
    /// cleanup model in use (see [`Server::new_models`]).
    new_models: Vec<&'static str>,
    /// The card for the chat providers in `text`.
    plan: &'static PlanCard,
    /// The text providers, each with whether it can take requests.
    text: Vec<ProviderStatus>,
    /// The speech model in use.
    cloud: crate::cloud::Preferences,
    speech: Option<String>,
    /// What cleans up a dictation, when something was chosen.
    cleanup: Option<CleanupStatus>,
    /// The writing style of the cleanup in use, as the app named it. With
    /// Automatic styling, the style of Everything else.
    writing_style: Option<String>,
    /// Whether the writing style follows the place the user dictates in.
    automatic_styling: bool,
    /// The writing style of each other category, as the app named it.
    category_styles: CategoryStyles,
    /// The apps and websites dictated in, and those the owner chose a
    /// category for.
    places: Vec<ShownPlace>,
    /// The languages the user dictates in, as ISO codes in the order picked,
    /// and whether the speech model finds the language itself instead. Only
    /// kept for the clients: a speech request still names its own language.
    dictation_languages: Vec<String>,
    auto_detect_language: bool,
    /// The other devices that may use this server.
    devices: Vec<Device>,
    /// The apps that use the server, each with its section and values.
    apps: Vec<App>,
    /// Whether a pairing code can add a device now.
    pairing: bool,
    /// Whether its six digits can still add a computer: they have one try,
    /// and the pairing link may outlive them.
    pairing_digits: bool,
    /// Whether a model import or a sign-in runs, which a restart would cut off.
    working: bool,
    /// Whether other devices can reach the server now.
    on_network: bool,
    /// The cleanup instructions the owner wrote in place of the app's own,
    /// which the server puts into each cleanup it is asked for.
    instructions: Instructions,
    /// The app's own, for a client to show (see `text/chat_instructions.rs`).
    own_instructions: Instructions<String>,
    /// The same words as an app keeps them, with their day: an app takes
    /// them when they are newer than the ones it was built with.
    chat_instructions: crate::text::chat_instructions::ChatInstructions,
    /// The addresses another device may reach this computer at, the
    /// likeliest first: a computer can be on several networks (Wi-Fi, a
    /// cable, Tailscale). A device keeps them, to find the server again.
    addresses: Vec<String>,
}

impl Server {
    /// Whether `caller` may transcribe with the API provider `id`: the owner
    /// with any, a paired device with the one the owner chose.
    pub fn may_transcribe_with(&self, caller: &crate::http::Caller, id: &str) -> bool {
        let chosen = || {
            self.settings
                .get()
                .cloud
                .speech
                .and_then(|route| route.api())
        };
        *caller == crate::http::Caller::Owner || chosen() == Some(id)
    }

    /// The same for cleanup with the API provider `id`.
    pub fn may_clean_with(&self, caller: &crate::http::Caller, id: &str) -> bool {
        let chosen = || self.settings.get().cleanup;
        *caller == crate::http::Caller::Owner || chosen().is_some_and(|c| c.provider == id)
    }
}

/// Prefer the catalogue default, but never send a device to download it
/// while another installed speech model can do the work.
fn fallback_speech(models: &[ModelStatus]) -> String {
    let default = &catalogue().speech_default.model;
    models
        .iter()
        .filter(|m| m.kind == ModelKind::Speech && m.installed && !is_custom(m.id))
        .max_by_key(|m| m.id == default)
        .map_or_else(|| default.clone(), |m| m.id.to_string())
}

impl Status {
    /// A paired device sees only the API providers the owner chose, so it has
    /// no others to offer. It never sees a key: the status holds none.
    pub fn for_caller(mut self, caller: &crate::http::Caller) -> Self {
        if !matches!(caller, crate::http::Caller::Owner) {
            self.models.retain(|m| !is_custom(m.id));
            if self.speech.as_deref().is_some_and(is_custom) {
                self.speech = Some(fallback_speech(&self.models));
            }
            if let Some(cleanup) = self
                .cleanup
                .as_mut()
                .filter(|c| c.provider == local::ID && c.model.as_deref().is_some_and(is_custom))
            {
                let fallback = self
                    .models
                    .iter()
                    .find(|m| m.kind == ModelKind::Text && m.installed);
                cleanup.model = fallback.map(|model| model.id.to_string());
                cleanup.ready = fallback.is_some();
                cleanup.writing_style = fallback.is_some_and(|model| model.writing_style);
            }
            for provider in self.text.iter_mut().filter(|p| p.id == local::ID) {
                provider.models.retain(|m| !is_custom(&m.id));
                provider.ready = !provider.models.is_empty();
            }
            let speech = self.cloud.speech.and_then(|route| route.api());
            let cleanup = self.cleanup.as_ref().map(|c| c.provider.as_str());
            let chosen = |id: &str| speech == Some(id) || cleanup == Some(id);
            self.cloud.stored.retain(|id| chosen(id));
            self.text
                .retain(|p| !crate::cloud::APIS.contains(&p.id) || chosen(p.id));
        }
        self
    }
}

/// The cleanup choice, as a device needs it to ask for a cleanup.
#[derive(Serialize)]
pub struct CleanupStatus {
    provider: String,
    kind: ProviderKind,
    /// The chosen model, or the provider's own default.
    model: Option<String>,
    /// Whether it can take requests now.
    ready: bool,
    /// Whether it writes in the style it is asked for.
    writing_style: bool,
}

/// A new pairing code, as the owner's computer shows it.
#[derive(Serialize)]
pub struct PairingCode {
    /// Six digits, for a person to type on another computer.
    pub code: String,
    /// The same code with how to reach this server, for a phone to read
    /// from a QR code.
    pub link: String,
    /// Seconds until the code stops working.
    pub expires_in: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Home;
    use crate::problem::Problem;

    #[test]
    fn a_paired_device_gets_an_installed_speech_model_when_the_owner_uses_an_import() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let default = &catalogue().speech_default.model;
        let paired = crate::http::Caller::Device("phone".into());
        for has_default in [false, true] {
            let mut status = server.status(vec![]);
            status.speech = Some("custom-local".into());
            for model in &mut status.models {
                model.installed =
                    model.id == "fluid_speech_pro" || (has_default && model.id == default);
            }
            let status = status.for_caller(&paired);
            assert_eq!(
                status.speech.as_deref(),
                Some(if has_default {
                    default.as_str()
                } else {
                    "fluid_speech_pro"
                })
            );
        }
    }

    #[test]
    fn standalone_keeps_choices_even_when_a_model_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        server
            .settings
            .update(|config| {
                config.speech_model = Some("previous_speech".into());
                config.cleanup = Some(CleanupChoice {
                    provider: local::ID.into(),
                    model: Some("previous_text".into()),
                });
            })
            .unwrap();
        server.move_off_retired_models();
        let config = server.settings.get();
        assert_eq!(config.speech_model.as_deref(), Some("previous_speech"));
        assert_eq!(
            config.cleanup.unwrap().model.as_deref(),
            Some("previous_text")
        );
    }

    /// A chosen speech model stays, also when it is not the default; one
    /// the catalogue no longer lists moves to the default. One that chose
    /// none is not moved: setup gives it the default.
    #[test]
    fn only_a_retired_speech_model_is_left() {
        let default = &catalogue().speech_default;
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        server.apply_app_retirements();
        assert_eq!(server.settings.get().speech_model, None);

        let chose = |id: &str| {
            server
                .settings
                .update(|config| config.speech_model = Some(id.into()))
                .unwrap();
            server.apply_app_retirements();
            server.settings.get().speech_model.unwrap()
        };
        assert_ne!(default.model, "fluid_speech_pro");
        assert_eq!(chose("fluid_speech_pro"), "fluid_speech_pro");
        // A model the catalogue no longer lists is not kept.
        assert_eq!(chose("fluid_speech_mini"), default.model);
    }

    /// A cleanup model the catalogue no longer lists moves to the default
    /// cleanup model; a listed one, and a chat provider's model, stay.
    #[test]
    fn a_retired_cleanup_model_moves_to_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let chose = |provider: &str, model: &str| {
            server
                .settings
                .update(|config| {
                    config.cleanup = Some(CleanupChoice {
                        provider: provider.into(),
                        model: Some(model.into()),
                    })
                })
                .unwrap();
            server.apply_app_retirements();
            server.settings.get().cleanup.unwrap().model.unwrap()
        };
        let default = catalogue().text_default();
        assert_eq!(chose(local::ID, "s1_asr_cleanup"), default);
        assert_eq!(chose(local::ID, "emberon_2"), "emberon_2");
        // S1-mini retires on a day, which moves no one.
        assert_eq!(chose(local::ID, "s1_mini"), "s1_mini");
        assert_eq!(chose(chatgpt::ID, "gpt-5-mini"), "gpt-5-mini");
    }

    #[tokio::test]
    async fn an_app_can_choose_a_model_while_removal_waits_for_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let file = dir.path().join("models/s1-mini-q4_k_m.gguf");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"installed").unwrap();
        let known = |id: &str, kind| server.library.model(id, kind).is_ok();
        let declaration = serde_json::from_value(serde_json::json!({
            "name":"Notes", "controls":[{"kind":"model","models":"text","key":"writer","label":"Writer"}]
        })).unwrap();
        server.apps.declare("notes", declaration, &known).unwrap();

        // Queue work ahead of the deletion and poll past its initial check.
        let (release, wait) = std::sync::mpsc::channel();
        let mut busy = std::pin::pin!(server
            .text
            .local
            .unloaded("s1_mini", move || wait.recv().unwrap()));
        assert!(futures_util::poll!(&mut busy).is_pending());
        let mut remove = std::pin::pin!(server.remove_unused_model("s1_mini"));
        assert!(futures_util::poll!(&mut remove).is_pending());
        server
            .apps
            .change(
                "notes",
                [("writer".into(), "s1_mini".into())].into(),
                &known,
            )
            .unwrap();
        release.send(()).unwrap();
        busy.await.unwrap();
        assert!(!remove.await.unwrap());
        assert!(file.is_file());

        server.apps.remove("notes").unwrap();
        assert!(server.remove_unused_model("s1_mini").await.unwrap());
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn a_result_form_is_never_run_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let request = TextRequest {
            instructions: "Write.".into(),
            input: "hi".into(),
            model: None,
            result: true,
        };
        let refused = server.text.generate(antigravity::ID, request).await;
        assert_eq!(refused.unwrap_err().problem, Problem::BadRequest);
    }

    #[tokio::test]
    async fn only_dictation_on_this_computer_skips_the_wait_for_the_providers() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let dictates_here = |speech: Option<&str>, route, cleanup: Option<&str>| {
            server
                .settings
                .update(|config| {
                    config.speech_model = speech.map(Into::into);
                    config.cloud.speech = route;
                    config.cleanup = cleanup.map(|provider| CleanupChoice {
                        provider: provider.into(),
                        model: None,
                    });
                })
                .unwrap();
            server.dictates_here()
        };
        let speech = catalogue().speech_default.model.as_str();
        // Not downloaded yet: the app has nothing to load.
        assert!(!dictates_here(Some(speech), None, Some(local::ID)));
        server.library.pretend_installed(speech);
        assert!(!dictates_here(None, None, Some(local::ID)));
        for route in [None, Some(Route::Local)] {
            assert!(dictates_here(Some(speech), route, None));
            assert!(dictates_here(Some(speech), route, Some(local::ID)));
            for provider in [chatgpt::ID, codex::ID, claude_code::ID, antigravity::ID]
                .into_iter()
                .chain(crate::cloud::APIS)
            {
                assert!(!dictates_here(Some(speech), route, Some(provider)));
            }
        }
        for route in [
            Route::Codex,
            Route::Antigravity,
            Route::OpenaiApi,
            Route::GeminiApi,
        ] {
            assert!(!dictates_here(Some(speech), Some(route), Some(local::ID)));
        }
    }

    #[tokio::test]
    async fn a_request_that_fails_asks_the_providers_again_for_the_status_streams() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        // What the streams read: ChatGPT as it was while it was signed in.
        let mut signed_in = server.text.chatgpt.status().await;
        signed_in.ready = true;
        *server.providers.lock().unwrap() = Some(vec![signed_in]);
        *server.providers_asked.lock().unwrap() = Some(Instant::now());
        let mut changes = server.changes.follow();

        let request = TextRequest {
            instructions: "Clean.".into(),
            input: "hi".into(),
            model: None,
            result: false,
        };
        let failure = server.generate_text(chatgpt::ID, request).await;
        assert_eq!(failure.unwrap_err().problem, Problem::NotSignedIn);
        let ready = async |server: &Arc<Server>| {
            let known = server.known_providers().await;
            known
                .iter()
                .any(|known| known.id == chatgpt::ID && known.ready)
        };
        let asked_again = async {
            while ready(&server).await {
                changes.changed().await.unwrap();
            }
        };
        // Claude Code is asked too, and may take a while to answer.
        let waited = tokio::time::timeout(Duration::from_secs(30), asked_again).await;
        assert!(waited.is_ok());
    }
}
