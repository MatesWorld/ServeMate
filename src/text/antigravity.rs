//! The Antigravity text and dictation provider: the user's Google AI plan through
//! Antigravity's own program, `agy`, which the user installed.
//!
//! ServeMate never signs in to Google itself and never reads Antigravity's
//! credentials. It runs the unmodified `agy` with a folder of its own
//! (`antigravity/` in the server's home), so this sign-in is the server's
//! alone, apart from any the user made in `agy` itself. T3 Code runs
//! Antigravity the same way.
//!
//! - Sign-in runs `agy acp --login`. Antigravity shows Google's sign-in
//!   page, which the user opens in any browser. Google then shows a code,
//!   which the user gives the server and the server passes to `agy`. `agy`
//!   keeps the sign-in in the server's folder.
//! - Requests go to `agy acp`, Antigravity's Agent Client Protocol server
//!   (see `acp.rs`). It takes a few seconds to start, so it keeps running
//!   between requests and stops after half an hour unused. Each request is a
//!   session of its own: a conversation never carries over into the next
//!   request. Antigravity runs as the server's own agent (`servemate`),
//!   which leaves out Antigravity's default instructions and tools and the
//!   skills, rules and MCP servers it would take in. A request then carries
//!   a few hundred tokens of Antigravity's own, not about 9,500. The cleanup
//!   instructions are added to the agent's own few words. An Antigravity
//!   that does not know `--agent` runs its own agent, with all of that. The
//!   agent is offered no files and no terminal, and every permission it asks
//!   for is refused.
//! - Antigravity saves each session as a conversation. The server tries to
//!   remove it on close. Files still locked by Antigravity can remain until
//!   the next cleanup after an idle stop, sign-out or restart.
//!
//! The models, and the levels of thought, are what Antigravity offers the
//! signed-in account: the server reads them from every session it opens, so
//! a model Antigravity adds is listed after the next request, or within
//! minutes. A request without a model keeps Antigravity's own choice.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};

use super::acp::{Connection, Failure};
use super::code_sign_in::{self, Ended, Waiting};
use super::standby::Standby;
use super::{Action, ModelInfo, Problem, ProviderKind, ProviderStatus, TextError, TextRequest};
use crate::config::{Effort, Settings};
use crate::recording::{wav_base64, Recording};

pub const ID: &str = "antigravity";
const NAME: &str = "Antigravity";
/// Dictation is independent of the account's text cleanup model.
const DICTATION_MODEL: &str = "gemini-4-neon";
/// Where a person gets Antigravity.
const INSTALL_PAGE: &str = "https://antigravity.google";

/// The server's own folder for Antigravity, in its home.
const FOLDER: &str = "antigravity";
/// Antigravity's data, in that folder.
const APP_DATA: &str = "antigravity-acp";
/// The files Antigravity keeps its sign-in in, by its versions. The server
/// only looks whether one is there, and removes them when it signs out.
const SIGN_IN_FILES: [&str; 2] = ["antigravity-oauth-token", "acp_token.json"];
/// A dedicated folder with the server's agent definition and no project files.
const WORKSPACE: &str = "antigravity-workspace";
/// The agent the server runs Antigravity as. Antigravity finds it in the
/// workspace, in `.agents/agents/`.
const AGENT: &str = "servemate";
const AGENT_DEFINITION: &str = "---
name: servemate
description: Requests from ServeMate. Text only, with no tools.
mainAgent: true
subagent: false
excludeDefaultComponents: true
inheritCustomizations: false
inheritMcp: false
tools: []
---
Follow the instructions below. Reply with the text alone. Never use a tool.
";
/// What Antigravity keeps of each conversation, named by its session's id,
/// in its data folder.
const SESSION_FOLDERS: [&str; 3] = ["conversations", "brain", "annotations"];
/// What it keeps of all its conversations together.
const SHARED_RECORDS: [&str; 4] = [
    "implicit",
    "conversation_summaries.db",
    "conversation_summaries.db-shm",
    "conversation_summaries.db-wal",
];
/// A Google account: the way of signing in that the server offers.
const SIGN_IN_METHOD: &str = "oauth-personal";

/// The page `agy acp --login` shows starts so.
const SIGN_IN_PAGE: &str = "https://accounts.google.com/";
/// Where Google sends the browser after a sign-in: a page that shows the code.
const CALLBACK: &str = "https://antigravity.google/oauth-callback";

/// How long Antigravity may take to start and find its sign-in.
const START_TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stopped Antigravity may take to let go of its files.
const STOP_TIME: Duration = Duration::from_secs(5);
/// A running Antigravity nobody used for this long is stopped.
const IDLE_LIFETIME: Duration = Duration::from_secs(1800);
/// What Antigravity said of the account is asked again after this long.
const KNOWN_LIFETIME: Duration = Duration::from_secs(600);
/// When it was not signed in or did not start: it may be soon.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Added to the cleanup instructions: a cleanup is text only.
const TEXT_ONLY: &str = "Reply with the text alone. Never use a tool.";

/// The user's variables that would change how Antigravity signs in, where
/// it keeps its sign-in, or which account it bills.
const STRIPPED_VARIABLES: [&str; 14] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "BROWSER",
];

pub struct Antigravity {
    settings: Arc<Settings>,
    /// The running `agy acp`, once started. Held while one starts.
    agent: Mutex<Option<Arc<Agent>>>,
    /// What Antigravity last said of itself, and when.
    known: Mutex<Option<(Instant, Known)>>,
    warm: Standby<Purpose, Session>,
    sign_in: Mutex<Option<PendingSignIn>>,
    /// Counts sign-ins started and sign-outs. A sign-in finishes only while
    /// this still holds its own number.
    sign_in_turn: AtomicU64,
}

/// A running `agy acp`.
struct Agent {
    connection: Connection,
    /// Antigravity's data folder.
    data: PathBuf,
    /// Whether Antigravity adds a session's own instructions to its own.
    appends: bool,
    audio: bool,
    used: std::sync::Mutex<Instant>,
}

impl Agent {
    /// A caller can stop waiting while Antigravity is creating the session.
    /// Keep reading its ID so dropping the unused result still closes it.
    async fn new_session(self: Arc<Self>, params: Value) -> Result<(Session, Value), Failure> {
        tokio::spawn(async move {
            let opened = self
                .connection
                .request("session/new", params, SESSION_TIMEOUT)
                .await?;
            let id = opened["sessionId"]
                .as_str()
                .ok_or_else(|| Failure::Refused {
                    message: "Antigravity opened a session without an id".into(),
                })?
                .to_owned();
            let session = Session {
                updates: self.connection.listen(&id),
                agent: self,
                id,
                prompting: false,
            };
            Ok((session, opened))
        })
        .await
        .map_err(|_| Failure::Stopped)?
    }

    fn touch(&self) {
        *self.used.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
    }

    fn idle(&self) -> Duration {
        self.used
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elapsed()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Known {
    NotInstalled,
    SignedOut,
    /// It did not start or answer, for a reason other than its sign-in.
    Unavailable,
    SignedIn(Offer),
}

/// What Antigravity offers the signed-in account.
#[derive(Debug, Clone, Default, PartialEq)]
struct Offer {
    models: Vec<ModelInfo>,
    dictation_model: Option<&'static str>,
    /// The model a session starts with.
    default_model: Option<String>,
    /// Whether it offers a choice of how hard the model thinks.
    thinking: bool,
}

/// What a session was made for; only a request for the same can use it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Purpose {
    /// `None` keeps Antigravity's own choice.
    model: Option<String>,
    instructions: String,
    effort: Effort,
    audio: bool,
}

/// A session waiting for its one prompt.
struct Session {
    agent: Arc<Agent>,
    id: String,
    updates: mpsc::UnboundedReceiver<Value>,
    prompting: bool,
}

impl Drop for Session {
    // A cancelled HTTP request must also release its listener and recording.
    fn drop(&mut self) {
        if self.prompting {
            self.agent
                .connection
                .notify("session/cancel", json!({ "sessionId": self.id }));
        }
        self.agent.connection.forget(&self.id);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let agent = Arc::clone(&self.agent);
        let id = std::mem::take(&mut self.id);
        runtime.spawn(async move {
            let params = json!({ "sessionId": id });
            let _ = agent
                .connection
                .request("session/close", params, CLOSE_TIMEOUT)
                .await;
            forget_session(&agent.data, &id);
        });
    }
}

/// A sign-in that waits for the code Google showed.
struct PendingSignIn {
    waiting: Waiting,
    /// The `state` of Google's page: a pasted address must carry the same.
    state: String,
    turn: u64,
}

impl Antigravity {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self {
            settings,
            agent: Mutex::new(None),
            known: Mutex::new(None),
            warm: Standby::new(),
            sign_in: Mutex::new(None),
            sign_in_turn: AtomicU64::new(0),
        }
    }

    /// The server's folder for Antigravity, made when missing.
    fn folder(&self) -> Result<PathBuf, TextError> {
        let folder = self.settings.home().file(FOLDER);
        let data = folder.join(APP_DATA);
        let made = std::fs::create_dir_all(&data)
            .and_then(|()| std::fs::create_dir_all(self.workspace()))
            .and_then(|()| keep_private(&folder));
        made.map_err(|error| {
            TextError::upstream(format!("the Antigravity folder cannot be made: {error}"))
        })?;
        // Antigravity signs in with a Google account here.
        let settings = data.join("settings.json");
        if !settings.exists() {
            let chosen = json!({ "auth": { "type": SIGN_IN_METHOD } });
            std::fs::write(&settings, format!("{chosen}\n")).map_err(|error| {
                TextError::upstream(format!("Antigravity's settings cannot be written: {error}"))
            })?;
        }
        Ok(folder)
    }

    /// Antigravity's data folder, in the server's folder.
    fn data(&self) -> PathBuf {
        self.settings.home().file(FOLDER).join(APP_DATA)
    }

    fn workspace(&self) -> PathBuf {
        self.settings.home().file(WORKSPACE)
    }

    /// Whether Antigravity keeps a sign-in in the server's folder.
    fn has_sign_in(&self) -> bool {
        let data = self.data();
        SIGN_IN_FILES.iter().any(|file| data.join(file).exists())
    }

    pub async fn status(self: &Arc<Self>) -> ProviderStatus {
        let known = self.known().await;
        let settings = self.settings.get();
        let (problem, action, link) = match &known {
            Known::NotInstalled => (
                Some(Problem::NotInstalled),
                Action::Install,
                Some(INSTALL_PAGE),
            ),
            Known::SignedOut => (Some(Problem::NotSignedIn), Action::SignIn, None),
            Known::Unavailable => (Some(Problem::Upstream), Action::CheckAgain, None),
            Known::SignedIn(_) => (None, Action::Use, None),
        };
        let offer = match known {
            Known::SignedIn(offer) => offer,
            _ => Offer::default(),
        };
        ProviderStatus {
            id: ID,
            name: NAME,
            kind: ProviderKind::Chat,
            ready: problem.is_none(),
            problem,
            action: Some(action),
            link,
            writing_style: true,
            // Its locked-down agent has no tools, and none may be added.
            result: false,
            account: None,
            dictation_model: offer.dictation_model,
            default_model: settings.antigravity_model.or(offer.default_model),
            models: offer.models,
            fast: false,
            fast_allowed: false,
            fast_refused: false,
            effort: offer.thinking.then_some(settings.antigravity_effort),
            version: None,
            latest_version: None,
            install: None,
        }
    }

    /// Forgets what Antigravity said of itself, so the next status asks it.
    pub async fn check_again(&self) {
        *self.known.lock().await = None;
    }

    /// What Antigravity says of itself, remembered for a while.
    async fn known(self: &Arc<Self>) -> Known {
        if let Some((at, known)) = self.known.lock().await.as_ref() {
            let lifetime = match known {
                Known::SignedIn(_) => KNOWN_LIFETIME,
                _ => RETRY_AFTER,
            };
            if at.elapsed() < lifetime {
                return known.clone();
            }
        }
        let known = self.ask().await;
        *self.known.lock().await = Some((Instant::now(), known.clone()));
        known
    }

    /// Asks Antigravity what it offers, in a session made for that alone.
    async fn ask(self: &Arc<Self>) -> Known {
        if program().is_none() {
            return Known::NotInstalled;
        }
        // Nothing is started for a server that never signed in.
        if !self.has_sign_in() {
            return Known::SignedOut;
        }
        let purpose = Purpose {
            model: None,
            instructions: String::new(),
            effort: self.settings.get().antigravity_effort,
            audio: false,
        };
        match self.open(&purpose).await {
            Ok((_, offer)) => Known::SignedIn(offer),
            Err(error) => known_from(&error),
        }
    }

    /// The running Antigravity, started when it is not.
    async fn agent(self: &Arc<Self>) -> Result<Arc<Agent>, TextError> {
        let mut agent = self.agent.lock().await;
        if let Some(running) = agent.as_ref().filter(|agent| agent.connection.alive()) {
            running.touch();
            return Ok(Arc::clone(running));
        }
        *agent = None;
        if !self.has_sign_in() {
            return Err(not_signed_in());
        }
        let program = program().ok_or_else(not_installed)?;
        let started = Arc::new(self.start(&program).await?);
        *agent = Some(Arc::clone(&started));
        self.stop_when_idle(&started);
        Ok(started)
    }

    async fn start(&self, program: &Path) -> Result<Agent, TextError> {
        let folder = self.folder()?;
        let own_agent = match write_agent(&self.workspace()) {
            Ok(()) => true,
            Err(error) => {
                log::warn!(
                    "antigravity: cannot write the ServeMate agent ({error}); using the default"
                );
                false
            }
        };
        // What a session closed too early to remove, or the Antigravity
        // that ran before kept of all its sessions, goes before it starts.
        forget_all(&self.data());
        let mut connection = self.launch(program, &folder, own_agent)?;
        let mut started = initialize(&connection).await;
        if own_agent && matches!(started, Err(Failure::Stopped)) {
            // An Antigravity that does not know `--agent` stops at once.
            log::info!("antigravity: --agent is not supported; using Antigravity's own agent");
            connection = self.launch(program, &folder, false)?;
            started = initialize(&connection).await;
        }
        let started = started.map_err(failed)?;
        let appends = started.pointer("/agentCapabilities/_meta/antigravity/systemPrompt/append")
            == Some(&Value::Bool(true));
        connection
            .request(
                "authenticate",
                json!({ "methodId": SIGN_IN_METHOD }),
                START_TIMEOUT,
            )
            .await
            .map_err(failed)?;
        Ok(Agent {
            connection,
            data: self.data(),
            appends,
            audio: started.pointer("/agentCapabilities/promptCapabilities/audio")
                == Some(&Value::Bool(true)),
            used: std::sync::Mutex::new(Instant::now()),
        })
    }

    /// Starts `agy acp` for requests, as the server's own agent when
    /// `own_agent`.
    fn launch(
        &self,
        program: &Path,
        folder: &Path,
        own_agent: bool,
    ) -> Result<Connection, TextError> {
        let mut arguments = vec!["--disable-telemetry"];
        if own_agent {
            arguments.extend(["--agent", AGENT]);
        }
        let child = self
            .command(program, folder, &arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(start_failure)?;
        Ok(Connection::start(child))
    }

    /// Stops `agent` once nobody used it for a while.
    fn stop_when_idle(self: &Arc<Self>, agent: &Arc<Agent>) {
        let provider = Arc::downgrade(self);
        let agent: Weak<Agent> = Arc::downgrade(agent);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let (Some(provider), Some(running)) = (provider.upgrade(), agent.upgrade()) else {
                    return;
                };
                if !running.connection.alive() {
                    return;
                }
                if running.idle() >= IDLE_LIFETIME {
                    let mut agent = provider.agent.lock().await;
                    if agent
                        .as_ref()
                        .is_some_and(|kept| Arc::ptr_eq(kept, &running))
                    {
                        *agent = None;
                    }
                    drop(agent);
                    running.connection.stop();
                    // Once it has stopped, what it kept of all its sessions
                    // goes too, unless it started again meanwhile.
                    tokio::time::sleep(STOP_TIME).await;
                    if provider.agent.lock().await.is_none() {
                        forget_all(&provider.data());
                    }
                    return;
                }
            }
        });
    }

    /// Stops the running Antigravity, with the session made ahead.
    pub async fn stop(&self) {
        self.warm.clear();
        if let Some(agent) = self.agent.lock().await.take() {
            agent.connection.stop_and_wait().await;
        }
    }

    /// Opens a session for `purpose`, with what Antigravity offers in it.
    async fn open(self: &Arc<Self>, purpose: &Purpose) -> Result<(Session, Offer), TextError> {
        let agent = self.agent().await?;
        let mut params = json!({
            "cwd": self.workspace(),
            "mcpServers": [],
        });
        if agent.appends && !purpose.instructions.is_empty() {
            params["_meta"] = json!({
                "antigravity": { "systemPrompt": { "append": with_text_only(&purpose.instructions) } },
            });
        }
        let (session, opened) = Arc::clone(&agent)
            .new_session(params)
            .await
            .map_err(|failure| self.on_failure(failure))?;
        let options = opened
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let offer = offer_of(&options, agent.audio);
        // Every session says what the account is offered now.
        if !offer.models.is_empty() {
            *self.known.lock().await = Some((Instant::now(), Known::SignedIn(offer.clone())));
        }
        if purpose.audio && offer.dictation_model.is_none() {
            return Err(TextError::new(
                Problem::UnknownModel,
                "Gemini audio is unavailable in Antigravity",
            ));
        }
        let mut choices = Vec::new();
        if let Some(model) = purpose
            .model
            .as_ref()
            .filter(|model| offer.default_model.as_ref() != Some(*model))
        {
            choices.push(("model".to_string(), model.clone()));
        }
        if let Some(choice) = thinking_choice(&options, purpose.effort) {
            choices.push(choice);
        }
        for (option, value) in choices {
            let chosen = agent
                .connection
                .request(
                    "session/set_config_option",
                    json!({ "sessionId": session.id, "configId": option, "value": value }),
                    SESSION_TIMEOUT,
                )
                .await;
            if let Err(failure) = chosen {
                return Err(self.on_failure(failure));
            }
        }
        Ok((session, offer))
    }

    /// The error for a failure of the running Antigravity. One that lost its
    /// sign-in is stopped: the status says so at once.
    fn on_failure(self: &Arc<Self>, failure: Failure) -> TextError {
        let error = failed(failure);
        if error.problem == Problem::NotSignedIn {
            let provider = Arc::clone(self);
            tokio::spawn(async move {
                provider.stop().await;
                *provider.known.lock().await = Some((Instant::now(), Known::SignedOut));
            });
        }
        error
    }

    pub async fn warm(self: &Arc<Self>, model: Option<String>, instructions: Option<String>) {
        if !self.has_sign_in() {
            return;
        }
        if let Some(instructions) = instructions {
            self.prepare(self.purpose(model, instructions), true);
        } else {
            let _ = self.agent().await;
        }
    }

    fn purpose(&self, model: Option<String>, instructions: String) -> Purpose {
        let settings = self.settings.get();
        Purpose {
            model: model.or(settings.antigravity_model),
            instructions,
            effort: settings.antigravity_effort,
            audio: false,
        }
    }

    pub async fn generate(self: &Arc<Self>, request: TextRequest) -> Result<String, TextError> {
        let purpose = self.purpose(request.model, request.instructions);
        self.run(purpose, &request.input, None).await
    }

    pub async fn dictate(self: &Arc<Self>, recording: Recording) -> Result<String, TextError> {
        let audio = wav_base64(&recording.audio)?;
        let purpose = Purpose {
            model: Some(DICTATION_MODEL.into()),
            instructions: recording.instructions,
            effort: Effort::Low,
            audio: true,
        };
        self.run(
            purpose,
            "Transcribe the recording. Never use tools.",
            Some(audio),
        )
        .await
    }

    async fn run(
        self: &Arc<Self>,
        purpose: Purpose,
        input: &str,
        audio: Option<String>,
    ) -> Result<String, TextError> {
        let started = Instant::now();
        let waiting = self
            .warm
            .take(&purpose)
            .await
            .filter(|s| s.agent.connection.alive());
        let prepared = waiting.is_some();
        let session = match waiting {
            Some(session) => {
                session.agent.touch();
                session
            }
            None => self.open(&purpose).await?.0,
        };
        log::info!(
            "antigravity: prepared={prepared} setup_ms={}",
            started.elapsed().as_millis()
        );
        let reply = self.prompt(session, &purpose, input, audio).await;
        match &reply {
            // The next request most likely asks for the same.
            Ok(_) => self.prepare(purpose, false),
            Err(error) if error.problem == Problem::NotSignedIn => {}
            // The account may have changed; ask again next time.
            Err(_) => *self.known.lock().await = None,
        }
        reply
    }

    /// Sends `input` as the session's one prompt and reads the reply.
    async fn prompt(
        self: &Arc<Self>,
        mut session: Session,
        purpose: &Purpose,
        input: &str,
        audio: Option<String>,
    ) -> Result<String, TextError> {
        let text = if session.agent.appends {
            input.to_string()
        } else {
            format!(
                "{}\n\n---\n\n{input}",
                with_text_only(&purpose.instructions)
            )
        };
        let timeout = audio.as_ref().map_or(REQUEST_TIMEOUT, |wav| {
            // Mono 16 kHz PCM16 takes 2,560,000 base64 characters a minute.
            // Allow five more seconds per minute of speech.
            Duration::from_secs(60 + wav.len() as u64 / 512_000)
        });
        session.prompting = true;
        let asked = session
            .agent
            .connection
            .request(
                "session/prompt",
                json!({
                    "sessionId": session.id,
                    "prompt": prompt_blocks(text, audio),
                }),
                timeout,
            )
            .await;
        session.prompting = asked == Err(Failure::TimedOut);
        // The updates come before the result, so they are all here.
        let mut reply = String::new();
        while let Ok(update) = session.updates.try_recv() {
            if let Some(text) = message_text(&update) {
                reply.push_str(text);
            }
        }
        let finished = asked.map_err(|failure| self.on_failure(failure))?;
        let reason = finished.get("stopReason").and_then(Value::as_str);
        if purpose.audio && reason != Some("end_turn") {
            return Err(TextError::upstream("Antigravity did not finish dictation"));
        }
        match reason {
            Some("refusal") => Err(TextError::upstream("Antigravity would not answer")),
            Some("cancelled") => Err(TextError::upstream("Antigravity stopped its answer")),
            _ => checked_reply(&reply),
        }
    }

    fn prepare(self: &Arc<Self>, purpose: Purpose, recording: bool) {
        let provider = Arc::clone(self);
        self.warm.prepare(purpose.clone(), recording, async move {
            provider
                .open(&purpose)
                .await
                .ok()
                .map(|(session, _)| session)
        });
    }

    /// Starts a sign-in and returns Google's sign-in page, for the user to
    /// open in a browser, with how it ends. The code Google shows there
    /// finishes it ([`Self::finish_sign_in`]). A sign-in already waiting is
    /// dropped.
    pub async fn begin_sign_in(self: &Arc<Self>) -> Result<(String, Ended), TextError> {
        let program = program().ok_or_else(not_installed)?;
        let mut pending = self.sign_in.lock().await;
        pending.take();
        // The running Antigravity knows the sign-in it started with.
        self.stop().await;
        let folder = self.folder()?;
        let mut command = self.command(&program, &folder, &["--disable-telemetry", "--login"]);
        command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        let (page, waiting) =
            code_sign_in::start(command, NAME, |line| line.starts_with(SIGN_IN_PAGE)).await?;
        let state = sign_in_state(&page).ok_or_else(|| {
            TextError::upstream("Antigravity showed a sign-in page that is not Google's")
        })?;
        let ended = waiting.ended();
        let turn = self.sign_in_turn.fetch_add(1, Ordering::SeqCst) + 1;
        *pending = Some(PendingSignIn {
            waiting,
            state,
            turn,
        });
        Ok((page, ended))
    }

    /// Finishes the waiting sign-in with what Google showed: the code, or
    /// the address of the page that showed it.
    pub async fn finish_sign_in(&self, answer: &str) -> Result<(), TextError> {
        let (pending, answer) = {
            let mut waiting = self.sign_in.lock().await;
            let Some(pending) = waiting.as_ref() else {
                return Err(TextError::new(
                    Problem::BadRequest,
                    "no Antigravity sign-in is waiting for a code; start one first",
                ));
            };
            let Some(answer) = code_from(answer, &pending.state) else {
                return Err(TextError::new(
                    Problem::BadRequest,
                    "that is not the code Google showed",
                ));
            };
            (waiting.take().expect("a sign-in waits"), answer)
        };
        pending.waiting.finish(&answer, NAME).await?;
        // A sign-out, or a newer sign-in, since this one started wins.
        if self.sign_in_turn.load(Ordering::SeqCst) != pending.turn {
            self.remove_sign_in()?;
            return Err(TextError::upstream("the sign-in was cancelled"));
        }
        *self.known.lock().await = None;
        Ok(())
    }

    /// Ends the sign-in: Antigravity is told, and its sign-in files go.
    pub async fn sign_out(self: &Arc<Self>) -> Result<(), TextError> {
        self.sign_in_turn.fetch_add(1, Ordering::SeqCst);
        self.sign_in.lock().await.take();
        if self.has_sign_in() {
            // Best effort: the sign-in is removed here either way.
            if let Ok(agent) = self.agent().await {
                for method in ["auth/logout", "logout"] {
                    let ended = agent
                        .connection
                        .request(method, json!({}), CLOSE_TIMEOUT)
                        .await;
                    if ended.is_ok() {
                        break;
                    }
                }
            }
        }
        self.stop().await;
        self.remove_sign_in()?;
        forget_all(&self.data());
        *self.known.lock().await = None;
        Ok(())
    }

    fn remove_sign_in(&self) -> Result<(), TextError> {
        let data = self.data();
        for file in SIGN_IN_FILES {
            match std::fs::remove_file(data.join(file)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(TextError::upstream(format!(
                        "Antigravity's sign-in could not be removed: {error}"
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// `agy acp` with the server's folder and `arguments`, as a quiet
    /// background program.
    fn command(&self, program: &Path, folder: &Path, arguments: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .arg("acp")
            .arg("--gemini-dir")
            .arg(folder)
            .args(["--app-data-dir", APP_DATA])
            .args(arguments)
            .current_dir(self.workspace())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for variable in STRIPPED_VARIABLES {
            command.env_remove(variable);
        }
        command
            .env("GEMINI_HOME", folder)
            // In the server's folder, never in the system's keychain, which
            // is the user's own Antigravity's.
            .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        // As over SSH: Antigravity shows its sign-in page instead of opening a
        // browser, which on a server nobody may be at.
        if std::env::var_os("SSH_CONNECTION").is_none() {
            command.env("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0");
        }
        #[cfg(windows)]
        {
            // No console window flashes up.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }
}

/// The first request to a started Antigravity. It answers what it can do.
async fn initialize(connection: &Connection) -> Result<Value, Failure> {
    let params = json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
        "clientInfo": {
            "name": "servemate",
            "title": "ServeMate",
            "version": env!("CARGO_PKG_VERSION"),
        },
    });
    connection
        .request("initialize", params, START_TIMEOUT)
        .await
}

/// Writes the server's agent where Antigravity finds it in `workspace`.
fn write_agent(workspace: &Path) -> std::io::Result<()> {
    let agents = workspace.join(".agents").join("agents");
    std::fs::create_dir_all(&agents)?;
    std::fs::write(agents.join(format!("{AGENT}.md")), AGENT_DEFINITION)
}

/// The folder holds a sign-in: only this user may open it.
fn keep_private(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

/// Removes what Antigravity kept of session `id`. A file it still has open
/// stays for [`forget_all`].
fn forget_session(data: &Path, id: &str) {
    // A session's id names its files: anything else is not one.
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return;
    }
    for folder in SESSION_FOLDERS {
        let Ok(entries) = std::fs::read_dir(data.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(id) {
                remove(&entry.path());
            }
        }
    }
}

/// Removes every conversation Antigravity kept. Its folders stay.
fn forget_all(data: &Path) {
    for folder in SESSION_FOLDERS {
        let Ok(entries) = std::fs::read_dir(data.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            remove(&entry.path());
        }
    }
    for record in SHARED_RECORDS {
        remove(&data.join(record));
    }
}

fn remove(path: &Path) {
    let removed = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            log::debug!("{} could not be removed: {error}", path.display());
        }
        _ => {}
    }
}

fn prompt_blocks(text: String, audio: Option<String>) -> Vec<Value> {
    let mut blocks = vec![json!({"type":"text","text":text})];
    if let Some(data) = audio {
        blocks.push(json!({"type":"audio","mimeType":"audio/wav","data":data}));
    }
    blocks
}

// ACP can end a turn successfully with a service warning, even after text.
fn checked_reply(reply: &str) -> Result<String, TextError> {
    let reply = reply.trim();
    if reply.is_empty() {
        return Err(TextError::upstream("Antigravity answered nothing"));
    }
    if let Some(warning) = reply
        .lines()
        .find(|line| line.trim_start().starts_with('\u{26a0}'))
    {
        let lower = warning.to_ascii_lowercase();
        if lower.contains("quota") || lower.contains("429") || lower.contains("resource_exhausted")
        {
            return Err(TextError::new(
                Problem::UsageLimit,
                "Antigravity usage limit reached",
            ));
        }
        return Err(TextError::upstream(
            "Antigravity could not complete the request",
        ));
    }
    Ok(reply.to_string())
}

fn with_text_only(instructions: &str) -> String {
    format!("{}\n\n{TEXT_ONLY}", instructions.trim_end())
}

fn not_signed_in() -> TextError {
    TextError::new(Problem::NotSignedIn, "Antigravity is not signed in")
}

fn not_installed() -> TextError {
    TextError::new(
        Problem::NotInstalled,
        "Antigravity is not installed on this computer",
    )
}

fn start_failure(error: std::io::Error) -> TextError {
    if error.kind() == std::io::ErrorKind::NotFound {
        not_installed()
    } else {
        TextError::upstream(format!("Antigravity could not be started: {error}"))
    }
}

/// The error for a request Antigravity did not answer.
fn failed(failure: Failure) -> TextError {
    match failure {
        Failure::SignInNeeded => not_signed_in(),
        Failure::Stopped => TextError::upstream("Antigravity stopped"),
        Failure::TimedOut => TextError::new(Problem::Timeout, "Antigravity did not answer in time"),
        Failure::Refused { message } => {
            let lower = message.to_lowercase();
            let problem = if lower.contains("authenticat") || lower.contains("sign in") {
                Problem::NotSignedIn
            } else if ["quota", "limit", "exhausted", "429"]
                .iter()
                .any(|word| lower.contains(word))
            {
                Problem::UsageLimit
            } else {
                Problem::Upstream
            };
            TextError::new(problem, format!("Antigravity refused: {message}"))
        }
    }
}

/// What the status says after Antigravity failed with `error`.
fn known_from(error: &TextError) -> Known {
    match error.problem {
        Problem::NotInstalled => Known::NotInstalled,
        Problem::NotSignedIn => Known::SignedOut,
        _ => {
            log::warn!("Antigravity is not available: {error}");
            Known::Unavailable
        }
    }
}

/// What Antigravity offers, from a session's configuration options.
fn offer_of(options: &[Value], audio: bool) -> Offer {
    let model = options
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some("model"));
    let models: Vec<ModelInfo> = model
        .map(choices)
        .unwrap_or_default()
        .into_iter()
        .map(|(id, name)| ModelInfo {
            efforts: Vec::new(),
            id,
            name,
            fast: false,
        })
        .collect();
    Offer {
        dictation_model: (audio && models.iter().any(|m| m.id == DICTATION_MODEL))
            .then_some(DICTATION_MODEL),
        models,
        default_model: model
            .and_then(|model| model.get("currentValue"))
            .and_then(Value::as_str)
            .map(str::to_string),
        thinking: thinking(options).is_some(),
    }
}

/// The values of a choice and their names. A choice may group them.
fn choices(option: &Value) -> Vec<(String, String)> {
    if option.get("type").and_then(Value::as_str) != Some("select") {
        return Vec::new();
    }
    let listed = option
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    listed
        .iter()
        .flat_map(
            |entry| match entry.get("options").and_then(Value::as_array) {
                Some(grouped) => grouped.clone(),
                None => vec![entry.clone()],
            },
        )
        .filter_map(|entry| {
            let value = entry.get("value")?.as_str()?.to_string();
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&value)
                .to_string();
            Some((value, name))
        })
        .collect()
}

/// The choice of how hard the model thinks, when Antigravity offers one.
fn thinking(options: &[Value]) -> Option<&Value> {
    options.iter().find(|option| {
        option.get("category").and_then(Value::as_str) == Some("thought_level")
            && option.get("type").and_then(Value::as_str) == Some("select")
    })
}

/// The option and value that ask Antigravity to think as hard as `effort`,
/// when it offers that and does not do so already.
fn thinking_choice(options: &[Value], effort: Effort) -> Option<(String, String)> {
    let option = thinking(options)?;
    let id = option.get("id")?.as_str()?.to_string();
    let offered = choices(option);
    let simple = |text: &str| {
        text.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_lowercase()
    };
    let wanted: &[&str] = match effort {
        Effort::Off => return None,
        Effort::Minimal => &["minimal"],
        Effort::Low => &["low", "minimal"],
        Effort::Medium => &["medium"],
        Effort::High => &["high"],
        Effort::Xhigh => &["xhigh", "extrahigh", "veryhigh", "high"],
        Effort::Max | Effort::Ultra | Effort::Persistent => {
            &["max", "maximum", "xhigh", "extrahigh", "high"]
        }
    };
    let value = wanted.iter().find_map(|wanted| {
        offered
            .iter()
            .find(|(value, name)| simple(value) == *wanted || simple(name) == *wanted)
            .map(|(value, _)| value.clone())
    })?;
    let current = option.get("currentValue").and_then(Value::as_str);
    (current != Some(value.as_str())).then_some((id, value))
}

/// The text of a session update that is part of the agent's reply.
fn message_text(update: &Value) -> Option<&str> {
    if update.get("sessionUpdate")?.as_str()? != "agent_message_chunk" {
        return None;
    }
    let content = update.get("content")?;
    if content.get("type")?.as_str()? != "text" {
        return None;
    }
    content.get("text")?.as_str()
}

/// The `state` of the sign-in page `agy acp --login` showed, when the page
/// is Google's and sends the browser back to Antigravity's code page.
fn sign_in_state(page: &str) -> Option<String> {
    let url = url::Url::parse(page).ok()?;
    let single = |key: &str| {
        let mut values = url.query_pairs().filter(|(name, _)| name == key);
        let value = values.next()?.1.into_owned();
        values.next().is_none().then_some(value)
    };
    let google = url.origin().ascii_serialization() == "https://accounts.google.com"
        && url.path() == "/o/oauth2/auth"
        && single("response_type").as_deref() == Some("code")
        && single("redirect_uri").as_deref() == Some(CALLBACK);
    let state = single("state").filter(|state| !state.is_empty() && state.len() <= 512)?;
    google.then_some(state)
}

/// What to give `agy acp --login` of what the user pasted: the code Google
/// showed, or the address of the page that showed it, which must belong to
/// this sign-in.
fn code_from(answer: &str, state: &str) -> Option<String> {
    let answer = answer.trim();
    let plain = !answer.is_empty()
        && answer.len() <= 2048
        && answer
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./~-".contains(c));
    if plain {
        return Some(answer.to_string());
    }
    let url = url::Url::parse(answer).ok()?;
    let single = |key: &str| {
        let mut values = url.query_pairs().filter(|(name, _)| name == key);
        let value = values.next()?.1.into_owned();
        values.next().is_none().then_some(value)
    };
    let page = format!("{}{}", url.origin().ascii_serialization(), url.path());
    let ours = page == CALLBACK
        && url.username().is_empty()
        && url.password().is_none()
        && single("state").as_deref() == Some(state)
        && single("code").is_some_and(|code| !code.is_empty());
    ours.then(|| answer.to_string())
}

/// Antigravity's program: `SERVEMATE_ANTIGRAVITY_PROGRAM` (or the older
/// `SERVERMATE_ANTIGRAVITY_PROGRAM`) when set, else `agy` from the PATH, else
/// where Antigravity's installer or package managers put it.
pub(crate) fn program() -> Option<PathBuf> {
    if let Some(custom) = super::install::resolve_custom_program("ANTIGRAVITY_PROGRAM") {
        return custom;
    }
    let names: &[&str] = if cfg!(windows) {
        &["agy.exe", "agy.cmd", "agy.bat"]
    } else {
        &["agy"]
    };
    let mut extra = Vec::new();
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let local = PathBuf::from(local);
        extra.push(local.join("agy").join("bin"));
        extra.push(local.join("pnpm"));
    }
    if let Some(home) = dirs::home_dir() {
        extra.push(home.join(".local").join("bin"));
        extra.push(home.join(".agy").join("bin"));
        extra.push(home.join(".bun").join("bin"));
        extra.push(home.join(".volta").join("bin"));
        #[cfg(unix)]
        {
            extra.push(home.join(".npm-global").join("bin"));
            extra.push(home.join(".local").join("share").join("pnpm"));
        }
        #[cfg(windows)]
        extra.push(home.join("scoop").join("shims"));
    }
    #[cfg(unix)]
    extra.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    #[cfg(windows)]
    if let Some(roaming) = dirs::config_dir() {
        extra.push(roaming.join("npm"));
    }
    super::install::find_in_dirs(&super::install::search_dirs(extra), names)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://accounts.google.com/o/oauth2/auth?access_type=offline&client_id=1.apps.googleusercontent.com&code_challenge=abc&code_challenge_method=S256&prompt=consent&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&scope=openid&state=mCIMHwklwLEV4n18psWFXw";

    #[test]
    fn only_googles_page_for_antigravity_starts_a_sign_in() {
        assert_eq!(
            sign_in_state(PAGE).as_deref(),
            Some("mCIMHwklwLEV4n18psWFXw")
        );
        let elsewhere = PAGE.replace("accounts.google.com", "accounts.example.com");
        assert_eq!(sign_in_state(&elsewhere), None);
        let other_return = PAGE.replace("antigravity.google", "example.com");
        assert_eq!(sign_in_state(&other_return), None);
        let no_state = PAGE.replace("&state=mCIMHwklwLEV4n18psWFXw", "");
        assert_eq!(sign_in_state(&no_state), None);
    }

    #[test]
    fn the_code_or_its_pages_address_finishes_a_sign_in() {
        let state = "mCIMHwklwLEV4n18psWFXw";
        assert_eq!(
            code_from(" 4/0Ab-cd_EF ", state).as_deref(),
            Some("4/0Ab-cd_EF")
        );
        let page = format!("{CALLBACK}?state={state}&code=4/0Abc");
        assert_eq!(code_from(&page, state).as_deref(), Some(page.as_str()));
        // Another sign-in's page, another site, or anything else is not.
        assert_eq!(
            code_from(&format!("{CALLBACK}?state=other&code=4/0Abc"), state),
            None
        );
        assert_eq!(
            code_from(
                &format!("https://example.com/oauth-callback?state={state}&code=x"),
                state
            ),
            None
        );
        assert_eq!(code_from("two words", state), None);
        assert_eq!(code_from("", state), None);
    }

    #[test]
    fn a_sessions_options_say_what_antigravity_offers() {
        let options = json!([
            { "id": "mode", "type": "select", "currentValue": "default", "options": [] },
            {
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "gemini-3-flash",
                "options": [
                    { "group": "gemini", "name": "Gemini", "options": [
                        { "value": "gemini-3-flash", "name": "Gemini 3 Flash" },
                        { "value": "gemini-3-pro", "name": "Gemini 3 Pro" },
                    ] },
                    { "value": "claude-sonnet", "name": "Claude Sonnet" },
                ],
            },
            {
                "id": "thinking",
                "category": "thought_level",
                "type": "select",
                "currentValue": "low",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" },
                ],
            },
        ]);
        let options = options.as_array().unwrap();
        let offer = offer_of(options, true);
        assert_eq!(offer.dictation_model, None);
        let ids: Vec<_> = offer.models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["gemini-3-flash", "gemini-3-pro", "claude-sonnet"]);
        assert_eq!(offer.default_model.as_deref(), Some("gemini-3-flash"));
        assert!(offer.thinking);
        assert_eq!(
            thinking_choice(options, Effort::High),
            Some(("thinking".into(), "high".into()))
        );
        // Already so: nothing to change.
        assert_eq!(thinking_choice(options, Effort::Low), None);
        // The most it offers stands in for more.
        assert_eq!(
            thinking_choice(options, Effort::Max),
            Some(("thinking".into(), "high".into()))
        );
        // A level it does not offer is left to it.
        assert_eq!(thinking_choice(options, Effort::Medium), None);
    }

    #[test]
    fn dictation_needs_both_audio_input_and_the_tested_gemini_model() {
        let models = [
            json!({"id":"model","type":"select", "currentValue":"claude",
            "options":[{"value":DICTATION_MODEL},{"value":"claude"}]}),
        ];
        assert_eq!(offer_of(&models, false).dictation_model, None);
        assert_eq!(
            offer_of(&models, true).dictation_model,
            Some(DICTATION_MODEL)
        );
        let blocks = prompt_blocks("Transcribe".into(), Some("wav".into()));
        assert_eq!(
            blocks[1],
            json!({"type":"audio","mimeType":"audio/wav","data":"wav"})
        );
        assert_eq!(prompt_blocks("Clean up".into(), None).len(), 1);
    }

    #[test]
    fn service_warnings_are_never_dictation() {
        assert_eq!(
            checked_reply(" \u{26a0} Individual quota reached.")
                .unwrap_err()
                .problem,
            Problem::UsageLimit
        );
        assert_eq!(
            checked_reply("\u{26a0} NOT_FOUND (code 404)")
                .unwrap_err()
                .problem,
            Problem::Upstream
        );
        assert!(checked_reply("  ").is_err());
        assert_eq!(
            checked_reply("Hello\n  \u{26a0} quota")
                .unwrap_err()
                .problem,
            Problem::UsageLimit
        );
        assert_eq!(
            checked_reply("What is our quota?\n\u{26a0} NOT_FOUND")
                .unwrap_err()
                .problem,
            Problem::Upstream
        );
        assert_eq!(
            checked_reply(" What is our quota? ").unwrap(),
            "What is our quota?"
        );
    }

    #[test]
    fn only_the_agents_message_is_the_reply() {
        let chunk = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Clean text." },
        });
        assert_eq!(message_text(&chunk), Some("Clean text."));
        let thought = json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "Thinking." },
        });
        assert_eq!(message_text(&thought), None);
    }

    #[test]
    fn what_antigravity_refuses_says_what_the_user_can_do() {
        let refused = |message: &str| {
            failed(Failure::Refused {
                message: message.into(),
            })
            .problem
        };
        assert_eq!(refused("Authentication required"), Problem::NotSignedIn);
        assert_eq!(refused("RESOURCE_EXHAUSTED: quota"), Problem::UsageLimit);
        assert_eq!(refused("Something else"), Problem::Upstream);
        assert_eq!(failed(Failure::SignInNeeded).problem, Problem::NotSignedIn);
    }

    #[test]
    fn delayed_session_agent() {
        // Only the child started by the cancellation test speaks ACP.
        if std::env::var_os("SERVEMATE_TEST_DELAYED_SESSION").is_none() {
            return;
        }
        let read = || {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let request = read();
        assert_eq!(request["method"], "session/new");
        std::fs::write("opening", "").unwrap();
        assert_eq!(read()["method"], "release");
        println!(
            "\n{}",
            json!({"id":request["id"], "result":{"sessionId":"late"}})
        );
        let close = read();
        assert_eq!(close["method"], "session/close");
        assert_eq!(close["params"]["sessionId"], "late");
        println!("{}", json!({"id":close["id"],"result":{}}));
        std::fs::write("closed", "").unwrap();
    }

    #[tokio::test]
    async fn a_replaced_session_is_closed_even_if_its_id_arrives_late() {
        let dir = tempfile::tempdir().unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "text::antigravity::tests::delayed_session_agent",
                "--nocapture",
            ])
            .env("SERVEMATE_TEST_DELAYED_SESSION", "1")
            .current_dir(dir.path())
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let agent = Arc::new(Agent {
            connection: Connection::start(child),
            data: dir.path().to_owned(),
            appends: true,
            audio: false,
            used: std::sync::Mutex::new(Instant::now()),
        });
        let slot = Standby::new();
        let opening = Arc::clone(&agent);
        slot.prepare("old", false, async move {
            opening.new_session(json!({})).await.ok().map(|_| 1)
        });
        let wait_for = |name: &'static str| {
            let path = dir.path().join(name);
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !path.exists() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
            }
        };
        wait_for("opening").await;
        slot.prepare("new", true, async { Some(2) });
        assert_eq!(slot.take(&"new").await, Some(2));
        agent.connection.notify("release", json!({}));
        wait_for("closed").await;
        agent.connection.stop_and_wait().await;
    }

    #[test]
    fn closed_conversation_files_are_removed_when_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let ours = "09481afb-0d0d-4bb7-b2a0-9998fe9eda32";
        let other = "3af32d99-e7c9-43db-a0e6-7cde8789261e";
        for id in [ours, other] {
            std::fs::create_dir_all(data.join("brain").join(id)).unwrap();
            std::fs::create_dir_all(data.join("conversations")).unwrap();
            std::fs::write(data.join("conversations").join(format!("{id}.db")), "").unwrap();
            std::fs::write(data.join("conversations").join(format!("{id}.db-wal")), "").unwrap();
        }
        std::fs::write(data.join("conversation_summaries.db"), "").unwrap();
        std::fs::write(data.join("antigravity-oauth-token"), "").unwrap();
        // A closed session's files go; another session's stay.
        forget_session(data, ours);
        assert!(!data.join("brain").join(ours).exists());
        assert!(!data
            .join("conversations")
            .join(format!("{ours}.db"))
            .exists());
        assert!(!data
            .join("conversations")
            .join(format!("{ours}.db-wal"))
            .exists());
        assert!(data.join("brain").join(other).exists());
        // Something that is not an id removes nothing.
        forget_session(data, "");
        forget_session(data, "../brain");
        assert!(data.join("brain").join(other).exists());
        // All of them go, and the sign-in stays.
        forget_all(data);
        assert!(!data.join("brain").join(other).exists());
        assert!(!data.join("conversation_summaries.db").exists());
        assert!(data.join("conversations").is_dir());
        assert!(data.join("antigravity-oauth-token").exists());
    }

    #[test]
    fn the_servers_agent_leaves_out_antigravitys_instructions_and_tools() {
        let dir = tempfile::tempdir().unwrap();
        write_agent(dir.path()).unwrap();
        let file = dir
            .path()
            .join(".agents")
            .join("agents")
            .join("servemate.md");
        let written = std::fs::read_to_string(&file).unwrap();
        assert_eq!(written, AGENT_DEFINITION);
        for line in [
            format!("name: {AGENT}"),
            "mainAgent: true".into(),
            "excludeDefaultComponents: true".into(),
            "inheritCustomizations: false".into(),
            "inheritMcp: false".into(),
            "tools: []".into(),
        ] {
            assert!(written.lines().any(|kept| kept == line), "{line}");
        }
        // An agent that was changed is written again.
        std::fs::write(&file, "---\nname: servemate\n---\nUse every tool.\n").unwrap();
        write_agent(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), AGENT_DEFINITION);
    }

    #[tokio::test]
    async fn an_antigravity_that_does_not_know_the_agent_starts_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs.txt");
        // It stops at `--agent`, else answers `initialize` and `authenticate`.
        #[cfg(windows)]
        let program = {
            let path = dir.path().join("agy.cmd");
            let contents = format!(
                "@echo off\r\n\
                 >>\"{runs}\" echo %*\r\n\
                 echo %* | findstr /c:\"--agent\" >nul && (echo Usage: agy acp [flags] & exit /b 1)\r\n\
                 set /p line=\r\n\
                 echo {{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}\r\n\
                 set /p line=\r\n\
                 echo {{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}\r\n",
                runs = runs.display()
            );
            std::fs::write(&path, contents).unwrap();
            path
        };
        #[cfg(not(windows))]
        let program = {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join("agy");
            let contents = format!(
                "#!/bin/sh\n\
                 echo \"$*\" >> '{runs}'\n\
                 case \" $* \" in *\" --agent \"*) echo 'Usage: agy acp [flags]'; exit 1;; esac\n\
                 read line\n\
                 echo '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'\n\
                 read line\n\
                 echo '{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{{}}}}'\n",
                runs = runs.display()
            );
            std::fs::write(&path, contents).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let home = dir.path().join("home");
        let settings = Arc::new(Settings::open(crate::config::Home::at(&home)).unwrap());
        let provider = Antigravity::new(settings);
        if let Err(error) = provider.start(&program).await {
            panic!("Antigravity did not start: {}", error.message);
        }
        let log = std::fs::read_to_string(&runs).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].contains(&format!("--agent {AGENT}")),
            "{}",
            lines[0]
        );
        assert!(!lines[1].contains("--agent"), "{}", lines[1]);
        let agent = home.join(WORKSPACE).join(".agents").join("agents");
        let file = agent.join(format!("{AGENT}.md"));
        assert!(file.is_file());
        // Simulate a blocked write without relying on OS-specific permissions.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(provider.start(&program).await.is_ok());
        let log = std::fs::read_to_string(&runs).unwrap();
        assert_eq!(log.lines().count(), 3);
        assert!(!log.lines().last().unwrap().contains("--agent"));
    }

    #[tokio::test]
    async fn a_server_that_never_signed_in_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(crate::config::Home::at(dir.path())).unwrap());
        let provider = Arc::new(Antigravity::new(settings));
        let status = provider.status().await;
        assert!(!status.ready);
        assert!(matches!(
            status.action,
            Some(Action::SignIn) | Some(Action::Install)
        ));
        assert!(provider.agent.lock().await.is_none());
    }
}
