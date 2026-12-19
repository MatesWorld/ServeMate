//! The Claude Code text provider: the user's Claude plan through the Claude
//! Code program they installed and signed in to. ServeMate never signs
//! in to Claude itself and never touches Claude's credentials; it only runs
//! the unmodified program, as the user could from a terminal. Its sign-in
//! and sign-out too are Claude Code's own `claude auth login` (which T3 Code
//! also runs: the server shows its page and passes it the code the page shows)
//! and `claude auth logout`.
//!
//! Claude Code takes about a second to start. A dictation and a result form
//! can each prepare one process. On a verified CLI a space finishes startup
//! during recording or typing. Each request starts a fresh conversation.
//!
//! The process runs with no tools, no project settings and no saved session:
//! it can only read the instructions and the input, and write a reply.
//!
//! Which models Claude Code offers is a list (`claude_models.json`): the one
//! built in, or a newer one in the signed model catalogue
//! (`crate::models::claude_models`). So a new Claude model needs no new
//! ServeMate. A new list never moves a request without a model off the
//! built-in default while the list still has it. What the signed-in account
//! may use of a model (one its plan does not include, Fast) is learned from
//! what Claude Code says while it answers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use super::code_sign_in::{self, Ended, Waiting};
use super::install::{file_stamp, FileStamp};
use super::result::{self, Form};
use super::{
    Action, GeneratedText, ModelInfo, Problem, ProviderKind, ProviderStatus, Reply, TextError,
    TextRequest,
};
use crate::config::{Effort, Settings};

pub const ID: &str = "claude_code";
const NAME: &str = "Claude Code";
/// Where a person gets Claude Code.
const INSTALL_PAGE: &str = "https://claude.com/product/claude-code";

/// The models Claude Code offers, as built into this server.
const BUILT_IN_MODELS: &str = include_str!("claude_models.json");
/// What the signed-in account may use, as Claude Code last said.
const PLAN_FILE: &str = "claude-plan.json";
/// A plan changes rarely: what it includes is asked again after a week.
const PLAN_LIFETIME: Duration = Duration::from_secs(7 * 24 * 3600);
/// A question about the plan that got no answer is asked again after this.
const PLAN_RETRY: Duration = Duration::from_secs(3600);

/// The models Claude Code offers, by Claude Code's own names for the newest
/// model of each size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ModelList {
    /// The day the list was written, as `2026-12-04`: an older list never
    /// replaces a newer one.
    updated: String,
    /// The model a request without one runs. It thinks at the configured
    /// effort, Low unless chosen, so even the largest answers quickly.
    default: String,
    models: Vec<ListedModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ListedModel {
    id: String,
    name: String,
    /// Whether Claude offers Fast for it.
    #[serde(default)]
    fast: bool,
    /// Whether only some plans include it. It is offered once Claude Code
    /// answered with it without billing the account's usage credits.
    #[serde(default)]
    plan_check: bool,
}

impl ModelList {
    /// A list a server can use: it has models, and its default is one of them.
    fn usable(self) -> Option<Self> {
        let usable = self.models.iter().any(|model| model.id == self.default)
            && self.models.iter().all(|model| !model.id.trim().is_empty());
        usable.then_some(self)
    }

    fn built_in() -> &'static Self {
        static BUILT_IN: OnceLock<ModelList> = OnceLock::new();
        BUILT_IN.get_or_init(|| {
            serde_json::from_str::<Self>(BUILT_IN_MODELS)
                .ok()
                .and_then(Self::usable)
                .expect("the built-in Claude model list is valid")
        })
    }

    /// The list in the signed catalogue while it is newer than the built-in
    /// one, else the built-in one. A newer list keeps the built-in default
    /// while it still has it: a new recommendation moves nobody.
    fn current(signed: Option<serde_json::Value>) -> Self {
        let built_in = Self::built_in();
        let Some(mut signed) = signed
            .and_then(|json| serde_json::from_value::<Self>(json).ok())
            .and_then(Self::usable)
            .filter(|signed| signed.updated > built_in.updated)
        else {
            return built_in.clone();
        };
        if signed.model(&built_in.default).is_some() {
            signed.default.clone_from(&built_in.default);
        }
        signed
    }

    fn model(&self, id: &str) -> Option<&ListedModel> {
        self.models.iter().find(|model| model.id == id)
    }
}

/// What the signed-in account may use, learned from Claude Code's answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Plan {
    /// The account it is true of; another account starts from nothing.
    #[serde(default)]
    account: Option<String>,
    /// When the models were last asked about, in seconds since 1970.
    #[serde(default)]
    checked: u64,
    /// Each model that only some plans include, with whether this one does.
    #[serde(default)]
    includes: HashMap<String, bool>,
    /// Whether the account can pay with usage credits, which Fast needs.
    #[serde(default)]
    credits: Option<bool>,
    /// Whether Claude refused Fast when it was last asked for.
    #[serde(default)]
    fast_refused: bool,
}

impl Plan {
    fn fast(&self) -> bool {
        self.credits == Some(true) && !self.fast_refused
    }
}

/// What Claude Code said of the account while it answered one request.
#[derive(Debug, Default, PartialEq, Eq)]
struct Seen {
    /// Whether the account can pay with usage credits.
    credits: Option<bool>,
    /// Whether this answer was billed to them.
    billed_to_credits: Option<bool>,
    /// Whether the answer ran in Fast.
    fast: Option<bool>,
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A waiting process nobody used for this long is stopped.
const WARM_LIFETIME: Duration = Duration::from_secs(600);
/// The first Claude Code that refuses a schema it cannot use. Older ones
/// answered in text instead.
const RESULT_VERSION: &str = "2.1.205";
/// How the `result` form reaches Claude Code: as its own form tool.
const RESULT_NOTE: &str =
    "Here the `result` tool is named `StructuredOutput`: call it once, with the result's fields.";
// Bound the extra wait if a very short dictation beats the acknowledgement.
const BLANK_TIMEOUT: Duration = Duration::from_millis(650);
// Refreshing ChatGPT models must not launch the Claude CLI every minute.
// Sign-in and "Check again" explicitly clear this cache.
const AUTH_LIFETIME: Duration = Duration::from_secs(3600);
/// How long `claude auth status` may take to say whether it is signed in.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `claude auth logout` may take to finish.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(15);

/// Variables a Claude Code session sets for the programs it starts. A Claude
/// Code started with them would act as part of that session.
pub(crate) const HOST_SESSION_VARIABLES: [&str; 9] = [
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_ENTRYPOINT",
];

pub struct ClaudeCode {
    settings: Arc<Settings>,
    warm: Mutex<Option<Warm>>,
    warm_form: Mutex<Option<Warm>>,
    warm_turn: AtomicU64,
    auth: Mutex<Option<(Instant, Auth)>>,
    plan: RwLock<Plan>,
    /// When the plan was last asked about, for which account and which
    /// models: one asking at a time, and none again soon after one that got
    /// no answer. A model new to the list is asked about at once.
    plan_asked: Mutex<Option<(Instant, Option<String>, Vec<String>)>>,
    /// Whether a request learned something the status does not show yet.
    learned: AtomicBool,
    /// A sign-in that waits for the code Claude's page shows.
    sign_in: Mutex<Option<Waiting>>,
    #[cfg(test)]
    test_program: RwLock<Option<Option<PathBuf>>>,
}

/// What a process was started for; only a request for the same can use it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Purpose {
    model: String,
    instructions: String,
    /// Whether it answers in Fast.
    fast: bool,
    /// How hard the model thinks first.
    effort: Effort,
    /// Whether it replies with the `result` form.
    result: bool,
}

struct Warm {
    purpose: Purpose,
    process: Process,
    started: Instant,
    recording: bool,
    blank_pending: bool,
}

#[derive(PartialEq, Eq)]
enum Preparation {
    AfterReply,
    Start,
    LocalBlank(FileStamp),
}

impl Warm {
    /// A failed preparation can be replaced safely because the dictation
    /// has not been sent yet. Never read the blank reply as cleaned text.
    async fn ready(mut self) -> Option<Process> {
        if self.blank_pending {
            tokio::time::timeout(BLANK_TIMEOUT, self.process.confirm_blank())
                .await
                .ok()??;
        }
        self.process.alive().then_some(self.process)
    }
}

/// A started Claude Code waiting for its one dictation or plan check.
struct Process {
    binary: Option<FileStamp>,
    // Stopped when dropped.
    _child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    // Holds the instructions file until the process is done with it.
    _instructions: PathBuf,
}

impl Process {
    fn alive(&mut self) -> bool {
        matches!(self._child.try_wait(), Ok(None))
    }

    async fn send(&mut self, input: &str) -> std::io::Result<()> {
        let message = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": input },
        });
        self.stdin
            .write_all(format!("{message}\n").as_bytes())
            .await?;
        self.stdin.flush().await
    }

    async fn confirm_blank(&mut self) -> Option<()> {
        while let Some(line) = self.stdout.next_line().await.ok()? {
            let event: serde_json::Value = serde_json::from_str(&line).ok()?;
            match event["type"].as_str()? {
                "system" => continue,
                "result" if local_blank(&event) => return Some(()),
                _ => return None,
            }
        }
        None
    }
}

// Verify zero-turn startup separately with and without a schema.
// Never assume newer CLIs handle whitespace the same way.
fn supports_local_blank(version: &str, result: bool) -> bool {
    version == "2.1.353" || (!result && version == "2.1.347")
}

fn local_blank(event: &serde_json::Value) -> bool {
    event["subtype"] == "success"
        && event["is_error"] == false
        && event["num_turns"] == 0
        && event["duration_api_ms"] == 0
        && event["total_cost_usd"].as_f64() == Some(0.0)
        && event["modelUsage"]
            .as_object()
            .is_some_and(|m| m.is_empty())
        && event["usage"]["input_tokens"] == 0
        && event["usage"]["output_tokens"] == 0
        && event["usage"]["cache_read_input_tokens"] == 0
        && event["usage"]["cache_creation_input_tokens"] == 0
        && event["result"]
            .as_str()
            .is_some_and(|s| s.starts_with("Blank prompt"))
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self._instructions);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Auth {
    NotInstalled,
    SignedOut,
    SignedIn { account: Option<String> },
}

#[derive(Deserialize)]
struct AuthStatus {
    #[serde(rename = "loggedIn", default)]
    logged_in: bool,
    #[serde(default)]
    email: Option<String>,
}

impl ClaudeCode {
    pub fn new(settings: Arc<Settings>) -> Self {
        let home = settings.home();
        let plan = home.read(PLAN_FILE).ok().flatten().unwrap_or_default();
        Self {
            settings,
            warm: Mutex::new(None),
            warm_form: Mutex::new(None),
            warm_turn: AtomicU64::new(0),
            auth: Mutex::new(None),
            plan: RwLock::new(plan),
            plan_asked: Mutex::new(None),
            learned: AtomicBool::new(false),
            sign_in: Mutex::new(None),
            #[cfg(test)]
            test_program: RwLock::new(None),
        }
    }

    /// The models Claude Code offers, from the newest trusted list.
    fn models(&self) -> ModelList {
        ModelList::current(crate::models::claude_models())
    }

    fn plan(&self) -> Plan {
        self.plan
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Changes what is known of the plan, and keeps it for the next start.
    fn change_plan(&self, change: impl FnOnce(&mut Plan)) {
        let mut plan = self.plan.write().unwrap_or_else(|p| p.into_inner());
        let before = plan.clone();
        change(&mut plan);
        if *plan != before {
            if let Err(error) = self.settings.home().write(PLAN_FILE, &*plan) {
                log::warn!("Claude's plan could not be saved: {error:#}");
            }
            self.learned.store(true, Ordering::Relaxed);
        }
    }

    /// Whether a request learned something of the plan since this was last
    /// asked: the status must then be asked for again.
    pub fn learned(&self) -> bool {
        self.learned.swap(false, Ordering::Relaxed)
    }

    pub fn default_name(&self) -> String {
        self.models().default
    }

    fn default_model(&self) -> String {
        self.settings
            .get()
            .claude_model
            .unwrap_or_else(|| self.models().default)
    }

    /// Asks Claude Code for one short answer from each model that only some
    /// plans include, when that is not known for `account` or is old. The
    /// answers also say whether the account can use Fast.
    async fn refresh_plan(self: &Arc<Self>, account: &Option<String>) {
        let plan = self.plan();
        let same_account = &plan.account == account;
        let fresh = same_account && now().saturating_sub(plan.checked) < PLAN_LIFETIME.as_secs();
        let mut ask: Vec<String> = self
            .models()
            .models
            .into_iter()
            .filter(|model| model.plan_check)
            .filter(|model| !fresh || !plan.includes.contains_key(&model.id))
            .map(|model| model.id)
            .collect();
        // Fast needs the same answer, from any model.
        if ask.is_empty() && (!fresh || plan.credits.is_none()) {
            ask.push(self.models().default);
        }
        if ask.is_empty() {
            return;
        }
        {
            let mut asked = self.plan_asked.lock().await;
            let lately = asked.as_ref().is_some_and(|(at, whose, models)| {
                at.elapsed() < PLAN_RETRY
                    && whose == account
                    && ask.iter().all(|model| models.contains(model))
            });
            if lately {
                return;
            }
            *asked = Some((Instant::now(), account.clone(), ask.clone()));
        }
        // A test never runs the real program for this.
        if cfg!(test) {
            return;
        }
        if !same_account {
            self.change_plan(|plan| {
                *plan = Plan {
                    account: account.clone(),
                    ..Plan::default()
                }
            });
        }
        let mut answered = true;
        for model in ask {
            let purpose = Purpose {
                model: model.clone(),
                instructions: "Reply with the word OK.".to_string(),
                fast: false,
                effort: Effort::Low,
                result: false,
            };
            let Ok(process) = self.start(&purpose) else {
                return;
            };
            let asked =
                tokio::time::timeout(REQUEST_TIMEOUT, converse(process, "OK", false, false)).await;
            match asked {
                Ok((Ok(_), seen)) => {
                    // Only when Claude said the answer was not billed to
                    // the usage credits.
                    let included = seen.billed_to_credits == Some(false);
                    self.learn(&purpose, &seen);
                    self.change_plan(|plan| {
                        plan.includes.insert(model, included);
                    });
                }
                // Claude would not run the model, or could not be reached:
                // it is not offered, and asked about again before long.
                Ok((Err(error), _)) if error.problem == Problem::Upstream => {
                    self.change_plan(|plan| {
                        plan.includes.insert(model, false);
                    });
                    answered = false;
                }
                // Not signed in, a limit, no answer in time: nothing was learned.
                _ => answered = false,
            }
        }
        if answered {
            // Fast is tried again too: what refused it may have changed.
            self.change_plan(|plan| {
                plan.checked = now();
                plan.fast_refused = false;
            });
        }
        // The status that asked shows it at once.
        self.learned.store(false, Ordering::Relaxed);
    }

    /// Keeps what one answer said of the account.
    fn learn(&self, purpose: &Purpose, seen: &Seen) {
        self.change_plan(|plan| {
            if seen.credits.is_some() {
                plan.credits = seen.credits;
            }
            if let (true, Some(fast)) = (purpose.fast, seen.fast) {
                plan.fast_refused = !fast;
            }
            // A model the plan stopped including is no longer offered.
            if seen.billed_to_credits == Some(true) && plan.includes.contains_key(&purpose.model) {
                plan.includes.insert(purpose.model.clone(), false);
            }
        });
    }

    pub async fn status(self: &Arc<Self>) -> ProviderStatus {
        let auth = self.auth().await;
        if let Auth::SignedIn { account } = &auth {
            self.refresh_plan(account).await;
        }
        let list = self.models();
        let plan = self.plan();
        let settings = self.settings.get();
        let (problem, action, account) = match auth {
            Auth::NotInstalled => (Some(Problem::NotInstalled), Action::Install, None),
            Auth::SignedOut => (Some(Problem::NotSignedIn), Action::SignIn, None),
            Auth::SignedIn { account } => (None, Action::Use, account),
        };
        ProviderStatus {
            id: ID,
            name: NAME,
            kind: ProviderKind::Chat,
            ready: problem.is_none(),
            problem,
            action: Some(action),
            link: (action == Action::Install).then_some(INSTALL_PAGE),
            writing_style: true,
            // Known once the installed version is (see `TextProviders::statuses`).
            result: false,
            account,
            models: list
                .models
                .iter()
                .filter(|model| !model.plan_check || plan.includes.get(&model.id) == Some(&true))
                .map(|model| ModelInfo {
                    efforts: Vec::new(),
                    id: model.id.clone(),
                    name: model.name.clone(),
                    fast: model.fast,
                })
                .collect(),
            dictation_model: None,
            fast: settings
                .cloud
                .fast_for(ID, settings.claude_model.as_ref().unwrap_or(&list.default)),
            default_model: Some(settings.claude_model.unwrap_or(list.default)),
            fast_allowed: plan.fast(),
            fast_refused: plan.fast_refused,
            effort: Some(settings.claude_effort),
            version: None,
            latest_version: None,
            install: None,
        }
    }

    /// Resolves the Claude Code CLI for read-only checks and requests, honoring
    /// any per-instance test override.
    fn resolved_program(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(override_program) = self
            .test_program
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            return override_program;
        }
        program()
    }

    /// Resolves the Claude Code CLI for state-changing auth commands
    /// (`auth login` / `auth logout`). Tests must configure an isolated fake
    /// command so they can never alter a real account.
    fn auth_change_program(&self) -> Option<PathBuf> {
        #[cfg(test)]
        {
            self.test_program
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .expect(
                    "tests must configure an isolated fake Claude Code program before changing auth",
                )
        }
        #[cfg(not(test))]
        {
            program()
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_program(&self, program: Option<PathBuf>) {
        *self
            .test_program
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(program);
    }

    /// Forgets what Claude Code last said of its sign-in, so the next status
    /// asks the program again: the user may just have installed it or signed in.
    pub async fn check_again(&self) {
        *self.auth.lock().await = None;
    }

    /// Clears the cached account plan details learned from past answers.
    async fn clear_plan(&self) {
        {
            let mut plan = self.plan.write().unwrap_or_else(|p| p.into_inner());
            *plan = Plan::default();
        }
        *self.plan_asked.lock().await = None;
        self.learned.store(false, Ordering::Relaxed);
        if let Err(error) = self.settings.home().remove(PLAN_FILE) {
            log::warn!("Claude's plan could not be removed: {error:#}");
        }
    }

    /// Stop both waiting processes before an update or sign-out.
    pub async fn stop_warm(&self) {
        self.warm_turn.fetch_add(1, Ordering::SeqCst);
        for slot in [&self.warm, &self.warm_form] {
            if let Some(mut warm) = slot.lock().await.take() {
                let _ = warm.process._child.kill().await;
                let _ = warm.process._child.wait().await;
            }
        }
    }

    /// Starts Claude Code's own sign-in, to a Claude plan, and returns
    /// Claude's sign-in page, for the user to open in any browser, with how
    /// it ends. The code the page shows finishes it
    /// ([`Self::finish_sign_in`]). A sign-in already waiting is dropped.
    pub async fn begin_sign_in(&self) -> Result<(String, Ended), TextError> {
        let program = self.auth_change_program().ok_or_else(|| {
            TextError::new(
                Problem::NotInstalled,
                "Claude Code is not installed on this computer",
            )
        })?;
        let mut pending = self.sign_in.lock().await;
        pending.take();
        let mut command = command(&program, &["auth", "login", "--claudeai"]);
        // Claude Code shows its page instead of opening a browser here: the
        // user may be at another device.
        command.env("BROWSER", "true");
        let (page, waiting) = code_sign_in::start(command, NAME, is_sign_in_page).await?;
        let ended = waiting.ended();
        *pending = Some(waiting);
        Ok((page, ended))
    }

    /// Finishes the waiting sign-in with the code Claude's page showed.
    pub async fn finish_sign_in(&self, code: &str) -> Result<(), TextError> {
        let code = code.trim();
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_whitespace) {
            return Err(TextError::new(
                Problem::BadRequest,
                "that is not the code claude.ai showed",
            ));
        }
        let waiting = self.sign_in.lock().await.take().ok_or_else(|| {
            TextError::new(
                Problem::BadRequest,
                "no Claude Code sign-in is waiting for a code; start one first",
            )
        })?;
        waiting.finish(code, NAME).await?;
        self.stop_warm().await;
        self.check_again().await;
        Ok(())
    }

    /// Signs out of Claude Code by running its official `claude auth logout`
    /// command, after stopping any pending sign-in or warm process.
    pub async fn sign_out(&self) -> Result<(), TextError> {
        self.sign_out_within(LOGOUT_TIMEOUT).await
    }

    async fn sign_out_within(&self, timeout: Duration) -> Result<(), TextError> {
        self.sign_in.lock().await.take();
        self.stop_warm().await;
        let Some(program) = self.auth_change_program() else {
            self.check_again().await;
            return Err(TextError::new(
                Problem::NotInstalled,
                "Claude Code is not installed on this computer",
            ));
        };
        let mut logout = command(&program, &["auth", "logout"]);
        logout.stdout(Stdio::null());
        let mut child = match logout.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.stop_warm().await;
                self.check_again().await;
                return Err(if error.kind() == std::io::ErrorKind::NotFound {
                    TextError::new(
                        Problem::NotInstalled,
                        "Claude Code is not installed on this computer",
                    )
                } else {
                    TextError::upstream("Claude Code could not sign out")
                });
            }
        };
        let outcome = tokio::time::timeout(timeout, child.wait()).await;
        if outcome.is_err() {
            let _ = child.kill().await;
        }
        self.stop_warm().await;
        self.check_again().await;
        match outcome {
            Ok(Ok(status)) if status.success() => {
                self.clear_plan().await;
                Ok(())
            }
            Ok(Ok(_)) | Ok(Err(_)) => Err(TextError::upstream("Claude Code could not sign out")),
            Err(_) => Err(TextError::new(
                Problem::Timeout,
                "Claude Code did not finish signing out in time",
            )),
        }
    }

    /// Whether Claude Code is installed and signed in, asked of the program
    /// itself and remembered for a minute.
    async fn auth(&self) -> Auth {
        let mut cached = self.auth.lock().await;
        if let Some((at, auth)) = cached.as_ref() {
            if at.elapsed() < AUTH_LIFETIME {
                return auth.clone();
            }
        }
        let Some(program) = self.resolved_program() else {
            let auth = Auth::NotInstalled;
            *cached = Some((Instant::now(), auth.clone()));
            return auth;
        };
        let asked = tokio::time::timeout(
            AUTH_TIMEOUT,
            command(&program, &["auth", "status"]).output(),
        );
        let auth = match asked.await {
            Ok(Err(_)) => Auth::NotInstalled,
            Ok(Ok(output)) => match serde_json::from_slice::<AuthStatus>(&output.stdout) {
                Ok(AuthStatus {
                    logged_in: true,
                    email,
                }) => Auth::SignedIn { account: email },
                _ => Auth::SignedOut,
            },
            // It did not answer; dropping the wait stops the program.
            Err(_) => Auth::SignedOut,
        };
        *cached = Some((Instant::now(), auth.clone()));
        auth
    }

    fn purpose(&self, model: Option<String>, instructions: String) -> Purpose {
        let model = model.unwrap_or_else(|| self.default_model());
        let settings = self.settings.get();
        Purpose {
            effort: settings.claude_effort,
            // Fast only where Claude offers it and the account can use it.
            fast: settings.cloud.fast_for(ID, &model)
                && self.plan().fast()
                && self.models().model(&model).is_some_and(|model| model.fast),
            model,
            instructions,
            result: false,
        }
    }

    fn warm_slot(&self, result: bool) -> &Mutex<Option<Warm>> {
        if result {
            &self.warm_form
        } else {
            &self.warm
        }
    }

    pub async fn warm(
        self: &Arc<Self>,
        model: Option<String>,
        instructions: String,
        result: bool,
        binary: Option<(String, FileStamp)>,
    ) {
        let turn = self.warm_turn.load(Ordering::SeqCst);
        let preparation = match binary {
            Some((version, stamp)) if supports_local_blank(&version, result) => {
                Preparation::LocalBlank(stamp)
            }
            _ => Preparation::Start,
        };
        let purpose = Purpose {
            result,
            ..self.purpose(model, instructions)
        };
        self.prepare(purpose, turn, preparation).await;
    }

    pub async fn generate(
        self: &Arc<Self>,
        request: TextRequest,
    ) -> Result<super::GeneratedText, TextError> {
        let turn = self.warm_turn.load(Ordering::SeqCst);
        let purpose = Purpose {
            result: request.result,
            ..self.purpose(request.model, request.instructions)
        };
        let started = Instant::now();
        let waiting = self
            .warm_slot(purpose.result)
            .lock()
            .await
            .take_if(|warm| warm.purpose == purpose);
        let blank_pending = waiting.as_ref().is_some_and(|warm| warm.blank_pending);
        let waiting = match waiting {
            Some(warm) => warm.ready().await,
            None => None,
        };
        if turn != self.warm_turn.load(Ordering::SeqCst) {
            return Err(TextError::upstream(
                "Claude Code stopped during preparation",
            ));
        }
        let prepared = waiting.is_some();
        let process = match waiting {
            Some(process) => process,
            None => self
                .start(&purpose)
                .map_err(|error| self.start_failure(error))?,
        };
        log::info!(
            "cleanup claude_code: prepared={prepared} blank_confirmed={} setup_ms={}",
            blank_pending && prepared,
            started.elapsed().as_millis()
        );
        let conversation = converse(process, &request.input, true, purpose.result);
        let reply = match tokio::time::timeout(REQUEST_TIMEOUT, conversation).await {
            Ok((reply, seen)) => {
                self.learn(&purpose, &seen);
                reply
            }
            Err(_) => Err(TextError::new(
                Problem::Timeout,
                "Claude Code did not answer in time",
            )),
        };
        match &reply {
            // A new writing session will prepare its own form on demand.
            Ok(_) if purpose.result => {}
            // The next request most likely asks for the same.
            Ok(_) => {
                let provider = Arc::clone(self);
                tokio::spawn(async move {
                    provider
                        .prepare(purpose, turn, Preparation::AfterReply)
                        .await
                });
            }
            // The sign-in may have changed; ask again next time.
            Err(_) => *self.auth.lock().await = None,
        }
        reply
    }

    /// A recording knows its style. A guess after the previous reply must
    /// never evict a process already prepared for the next recording.
    async fn prepare(self: &Arc<Self>, purpose: Purpose, turn: u64, preparation: Preparation) {
        let result = purpose.result;
        let mut slot = self.warm_slot(result).lock().await;
        if self.warm_turn.load(Ordering::SeqCst) != turn {
            return;
        }
        let recording = preparation != Preparation::AfterReply;
        if !recording && slot.as_ref().is_some_and(|warm| warm.recording) {
            return;
        }
        let started = Instant::now();
        let existing = slot.take_if(|warm| warm.purpose == purpose && warm.process.alive());
        let mut warm = match existing {
            Some(warm) => warm,
            None => {
                let Ok(process) = self.start(&purpose) else {
                    return;
                };
                Warm {
                    purpose,
                    process,
                    started,
                    recording,
                    blank_pending: false,
                }
            }
        };
        // Only a real recording primes the process. Duplicate warm requests
        // renew the idle timer without putting another reply in the pipe.
        // An external update can leave the previous executable running.
        // Only prime the process that matches the verified binary.
        if matches!(preparation, Preparation::LocalBlank(ref stamp) if warm.process.binary.as_ref() == Some(stamp))
            && !warm.blank_pending
        {
            if warm.process.send(" ").await.is_err() {
                return;
            }
            warm.blank_pending = true;
        }
        warm.started = started;
        warm.recording = recording;
        *slot = Some(warm);
        let provider = Arc::downgrade(self);
        tokio::spawn(async move {
            let lifetime = if result {
                Duration::from_secs(90)
            } else {
                WARM_LIFETIME
            };
            tokio::time::sleep(lifetime).await;
            if let Some(provider) = provider.upgrade() {
                provider
                    .warm_slot(result)
                    .lock()
                    .await
                    .take_if(|warm| warm.started == started);
            }
        });
    }

    fn start(&self, purpose: &Purpose) -> std::io::Result<Process> {
        let program = self.resolved_program().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "claude is not installed")
        })?;
        let home = self.settings.home();
        // An empty folder of its own, so no project's files are in reach.
        let folder = home.file("claude-code");
        std::fs::create_dir_all(&folder)?;
        // A file, not an argument: instructions hold line breaks and quotes,
        // which a Windows command line does not carry safely.
        let instructions = folder.join(format!("instructions-{}.txt", uuid::Uuid::new_v4()));
        let mut said = purpose.instructions.clone();
        if purpose.result {
            said = format!("{said}\n\n{RESULT_NOTE}");
        }
        std::fs::write(&instructions, said)?;
        let instructions_file = instructions.to_string_lossy().into_owned();
        // A file too, for the same reason.
        let fast = folder.join("fast.json");
        if purpose.fast {
            std::fs::write(&fast, r#"{"fastMode":true}"#)?;
        }
        let fast = fast.to_string_lossy().into_owned();
        // Short and on one line, so it travels as an argument.
        let schema = result::schema(false).to_string();
        let mut arguments = vec![
            "-p",
            "--model",
            &purpose.model,
            "--system-prompt-file",
            &instructions_file,
        ];
        if purpose.fast {
            arguments.extend(["--settings", &fast]);
        }
        if purpose.result {
            arguments.extend(["--json-schema", &schema]);
        }
        arguments.extend([
            "--tools",
            "",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
        let binary = file_stamp(&program);
        let mut command = command(&program, &arguments);
        if purpose.result {
            // A form that does not fit is asked for once more at most, not
            // again and again on the account.
            command.env("MAX_STRUCTURED_OUTPUT_RETRIES", "1");
        }
        let mut child = command
            // No request but its own.
            .env("CLAUDE_CODE_EFFORT_LEVEL", purpose.effort.name())
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .current_dir(&folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&instructions);
            })?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        Ok(Process {
            binary: binary.filter(|stamp| file_stamp(&program).as_ref() == Some(stamp)),
            _child: child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            _instructions: instructions,
        })
    }

    fn start_failure(&self, error: std::io::Error) -> TextError {
        if error.kind() == std::io::ErrorKind::NotFound {
            TextError::new(
                Problem::NotInstalled,
                "Claude Code is not installed on this computer",
            )
        } else {
            TextError::upstream(format!("Claude Code could not be started: {error}"))
        }
    }
}

/// Seconds since 1970.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// `claude` with `arguments`, as a quiet background program.
fn command(program: &std::path::Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for variable in HOST_SESSION_VARIABLES {
        command.env_remove(variable);
    }
    #[cfg(windows)]
    {
        // No console window flashes up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Whether `line` is Claude's sign-in page: an `https` page of Claude or
/// Anthropic.
fn is_sign_in_page(line: &str) -> bool {
    let Ok(url) = url::Url::parse(line) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let ours = ["claude.ai", "claude.com", "anthropic.com"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")));
    url.scheme() == "https" && url.username().is_empty() && url.password().is_none() && ours
}

/// Claude Code's program: `SERVEMATE_CLAUDE_PROGRAM` (or the older
/// `SERVERMATE_CLAUDE_PROGRAM`) when set, else `claude` from the PATH, else
/// where Claude's installer or package managers put it.
pub(crate) fn program() -> Option<PathBuf> {
    if let Some(custom) = super::install::resolve_custom_program("CLAUDE_PROGRAM") {
        return custom;
    }
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd", "claude.bat"]
    } else {
        &["claude"]
    };
    let mut extra = Vec::new();
    if let Some(home) = dirs::home_dir() {
        extra.push(home.join(".local").join("bin"));
        extra.push(home.join(".claude").join("local"));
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
    {
        if let Some(roaming) = dirs::config_dir() {
            extra.push(roaming.join("npm"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            extra.push(PathBuf::from(local).join("pnpm"));
        }
    }
    super::install::find_in_dirs(&super::install::search_dirs(extra), names)
}

/// Sends `input` as the model's one message and reads the reply, with what
/// Claude Code said of the account on the way. With `form`, the reply is the
/// `result` form.
async fn converse(
    mut process: Process,
    input: &str,
    cleanup: bool,
    form: bool,
) -> (Result<GeneratedText, TextError>, Seen) {
    let mut seen = Seen::default();
    let reply = async {
        let broken =
            |error: std::io::Error| TextError::upstream(format!("Claude Code stopped: {error}"));
        process.send(input).await.map_err(broken)?;
        while let Some(line) = process.stdout.next_line().await.map_err(broken)? {
            let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            see(&event, &mut seen);
            let reply = if form {
                form_of(&event).map(|form| form.map(Reply::Result))
            } else {
                result_of(&event).map(|text| text.map(Reply::Text))
            };
            if let Some(reply) = reply {
                if cleanup {
                    if let Some(ms) = event["duration_api_ms"].as_u64() {
                        log::info!("cleanup claude_code: api_ms={ms}");
                    }
                }
                return reply.map(|reply| GeneratedText {
                    reply,
                    usage: super::TokenUsage::claude(&event),
                });
            }
        }
        Err(TextError::upstream("Claude Code stopped without a reply"))
    }
    .await;
    (reply, seen)
}

/// Notes what one line of Claude Code's output says of the account.
fn see(event: &serde_json::Value, seen: &mut Seen) {
    match event.get("type").and_then(|kind| kind.as_str()) {
        Some("rate_limit_event") => {
            let Some(limits) = event.get("rate_limit_info") else {
                return;
            };
            if let Some(status) = limits.get("overageStatus").and_then(|s| s.as_str()) {
                seen.credits = Some(status != "rejected");
            }
            if let Some(billed) = limits.get("isUsingOverage").and_then(|b| b.as_bool()) {
                seen.billed_to_credits = Some(billed);
            }
        }
        // The first line says Fast is on when it was asked for; only the
        // result says whether Claude gave it.
        Some("result") => {
            if let Some(state) = event.get("fast_mode_state").and_then(|s| s.as_str()) {
                seen.fast = Some(state == "on");
            }
        }
        _ => {}
    }
}

/// The reply in one line of Claude Code's output, when the line is the
/// turn's result.
fn result_of(event: &serde_json::Value) -> Option<Result<String, TextError>> {
    if event.get("type")?.as_str()? != "result" {
        return None;
    }
    // Even a duplicate CLI acknowledgement must never become inserted text.
    if local_blank(event) {
        return Some(Err(TextError::upstream(
            "Unexpected Claude Code warm-up reply",
        )));
    }
    let text = event
        .get("result")
        .and_then(|result| result.as_str())
        .unwrap_or_default()
        .to_string();
    let failed = event
        .get("is_error")
        .and_then(|failed| failed.as_bool())
        .unwrap_or(false);
    Some(if !failed {
        Ok(text)
    } else if text.contains("Not logged in") || text.contains("/login") {
        Err(TextError::new(
            Problem::NotSignedIn,
            "Claude Code is not signed in",
        ))
    } else if text.to_lowercase().contains("limit") {
        Err(TextError::new(Problem::UsageLimit, text))
    } else {
        Err(TextError::upstream(format!(
            "Claude Code could not answer: {text}"
        )))
    })
}

/// The `result` form in one line of Claude Code's output, when the line is
/// the turn's result. Claude Code checked it against the schema; it is read
/// again all the same.
fn form_of(event: &serde_json::Value) -> Option<Result<Form, TextError>> {
    if event.get("type")?.as_str()? != "result" {
        return None;
    }
    if event["subtype"] == "error_max_structured_output_retries" {
        return Some(Err(TextError::upstream(
            "the model did not fill in the result form",
        )));
    }
    Some(
        result_of(event)?.and_then(|_| match event.get("structured_output") {
            Some(form) if !form.is_null() => result::read(form.clone()),
            _ => Err(TextError::upstream(
                "the model replied without the result form",
            )),
        }),
    )
}

/// Whether the Claude Code of `version` can reply with the `result` form.
pub fn returns_results(version: Option<&str>) -> bool {
    version
        .and_then(|version| super::install::compare_versions(version, RESULT_VERSION))
        .is_some_and(|order| order.is_ge())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn event(json: &str) -> serde_json::Value {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn only_claudes_own_page_is_taken_for_the_sign_in() {
        assert!(is_sign_in_page(
            "https://claude.ai/oauth/authorize?code=true"
        ));
        assert!(is_sign_in_page(
            "https://platform.claude.com/oauth/authorize"
        ));
        assert!(!is_sign_in_page("http://claude.ai/oauth/authorize"));
        assert!(!is_sign_in_page("https://claude.ai.example.com/"));
        assert!(!is_sign_in_page("https://user@claude.ai/"));
        assert!(!is_sign_in_page("If the browser didn't open, visit:"));
    }

    #[test]
    fn only_the_result_line_ends_a_turn() {
        assert!(result_of(&event(r#"{"type":"system","subtype":"init"}"#)).is_none());
        assert!(result_of(&event(r#"{"type":"assistant","message":{}}"#)).is_none());
        let reply = result_of(&event(
            r#"{"type":"result","is_error":false,"result":"Clean text."}"#,
        ));
        assert_eq!(reply.unwrap().unwrap(), "Clean text.");
    }

    #[test]
    fn a_failed_turn_says_what_the_user_can_do_about_it() {
        let problem = |text: &str| {
            let line = serde_json::json!({ "type": "result", "is_error": true, "result": text });
            result_of(&line).unwrap().unwrap_err().problem
        };
        assert_eq!(
            problem("Not logged in · Please run /login"),
            Problem::NotSignedIn
        );
        assert_eq!(problem("Usage limit reached"), Problem::UsageLimit);
        assert_eq!(problem("Something else"), Problem::Upstream);
    }

    #[test]
    fn an_answer_says_what_the_account_may_use() {
        let mut seen = Seen::default();
        // Fast was asked for, so the first line calls it on.
        see(
            &event(r#"{"type":"system","subtype":"init","fast_mode_state":"on"}"#),
            &mut seen,
        );
        see(
            &event(
                r#"{"type":"rate_limit_event","rate_limit_info":
                    {"overageStatus":"rejected","isUsingOverage":false}}"#,
            ),
            &mut seen,
        );
        see(
            &event(r#"{"type":"result","fast_mode_state":"off","result":"Hi."}"#),
            &mut seen,
        );
        assert_eq!(
            seen,
            Seen {
                credits: Some(false),
                billed_to_credits: Some(false),
                fast: Some(false),
            }
        );
    }

    #[tokio::test]
    async fn fast_and_a_plans_model_are_offered_only_once_claude_allowed_them() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(crate::config::Home::at(dir.path())).unwrap());
        let claude = Arc::new(ClaudeCode::new(Arc::clone(&settings)));
        let offered = |claude: &ClaudeCode| {
            let (list, plan) = (claude.models(), claude.plan());
            list.models
                .iter()
                .filter(|m| !m.plan_check || plan.includes.get(&m.id) == Some(&true))
                .map(|m| (m.id.clone(), m.fast && plan.fast()))
                .collect::<Vec<_>>()
        };
        assert!(offered(&claude)
            .iter()
            .all(|(id, fast)| id != "fable" && !fast));

        claude.change_plan(|plan| {
            plan.includes.insert("fable".into(), true);
        });
        let fast = Purpose {
            model: "opus".into(),
            instructions: String::new(),
            fast: true,
            effort: Effort::Low,
            result: false,
        };
        let allowed = Seen {
            credits: Some(true),
            billed_to_credits: Some(false),
            fast: Some(true),
        };
        claude.learn(&fast, &allowed);
        assert!(offered(&claude).contains(&("fable".into(), true)));
        assert!(offered(&claude).contains(&("haiku".into(), false)));
        assert!(claude.learned());

        // Claude refused Fast, and billed Fable to the usage credits.
        let refused = Seen {
            fast: Some(false),
            ..allowed
        };
        claude.learn(&fast, &refused);
        let billed = Seen {
            credits: Some(true),
            billed_to_credits: Some(true),
            fast: None,
        };
        let fable = Purpose {
            model: "fable".into(),
            fast: false,
            ..fast
        };
        claude.learn(&fable, &billed);
        assert!(offered(&claude)
            .iter()
            .all(|(id, fast)| id != "fable" && !fast));
        // It is kept for the next start.
        assert_eq!(ClaudeCode::new(settings).plan(), claude.plan());
    }

    #[test]
    fn an_older_or_broken_model_list_is_not_used() {
        let built_in = ModelList::built_in();
        let current = |json: serde_json::Value| ModelList::current(Some(json));
        assert_eq!(ModelList::current(None), *built_in);
        assert_eq!(current(serde_json::json!({})), *built_in);
        // Its default must be one of its models.
        assert_eq!(
            current(serde_json::json!({
                "updated": "2999-01-01", "default": "gone",
                "models": [{ "id": "haiku", "name": "H" }],
            })),
            *built_in
        );
        let list = |updated: &str| {
            serde_json::json!({
                "updated": updated, "default": "new",
                "models": [{ "id": "new", "name": "New" }],
            })
        };
        assert_eq!(current(list("2000-01-01")), *built_in);
        assert_eq!(current(list("2999-01-01")).default, "new");
    }

    #[test]
    fn a_newer_list_adds_models_and_keeps_the_default() {
        let built_in = ModelList::built_in();
        let mut models = built_in.models.clone();
        models.push(ListedModel {
            id: "claude-next".into(),
            name: "Claude Next".into(),
            fast: false,
            plan_check: false,
        });
        let newer = serde_json::json!({
            "updated": "2999-01-01",
            "default": "claude-next",
            "models": models,
        });
        let current = ModelList::current(Some(newer));
        assert!(current.model("claude-next").is_some());
        assert_eq!(current.default, built_in.default);
    }

    pub(crate) fn write_fake_cli(
        dir: &std::path::Path,
        state_file: &std::path::Path,
        logout_log: &std::path::Path,
    ) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join("fake-claude.cmd");
            let contents = format!(
                "@echo off\r\n\
                 if \"%~1\"==\"auth\" if \"%~2\"==\"status\" goto status\r\n\
                 if \"%~1\"==\"auth\" if \"%~2\"==\"logout\" goto logout\r\n\
                 if \"%~1\"==\"auth\" if \"%~2\"==\"login\" goto login\r\n\
                 if \"%~1\"==\"-p\" goto warm\r\n\
                 exit /b 2\r\n\
                 :status\r\n\
                 if exist \"{state}\" (\r\n\
                   echo {{\"loggedIn\":true,\"email\":\"owner@example.com\"}}\r\n\
                   exit /b 0\r\n\
                 )\r\n\
                 echo {{\"loggedIn\":false}}\r\n\
                 exit /b 0\r\n\
                 :logout\r\n\
                 >\"{log}\" echo %*\r\n\
                 if exist \"{state}\" del /f /q \"{state}\"\r\n\
                 exit /b 0\r\n\
                 :login\r\n\
                 echo https://claude.ai/oauth/authorize?code=true\r\n\
                 set /p _code=\r\n\
                 exit /b 1\r\n\
                 :warm\r\n\
                 set /p _msg=\r\n\
                 exit /b 0\r\n",
                state = state_file.display(),
                log = logout_log.display(),
            );
            std::fs::write(&path, contents).unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("fake-claude");
            let contents = format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ]; then\n\
                   if [ -f '{state}' ]; then\n\
                     printf '%s\\n' '{{\"loggedIn\":true,\"email\":\"owner@example.com\"}}'\n\
                   else\n\
                     printf '%s\\n' '{{\"loggedIn\":false}}'\n\
                   fi\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"logout\" ]; then\n\
                   printf '%s\\n' \"$*\" > '{log}'\n\
                   rm -f '{state}'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"login\" ]; then\n\
                   printf '%s\\n' 'https://claude.ai/oauth/authorize?code=true'\n\
                   read _code\n\
                   exit 1\n\
                 fi\n\
                 if [ \"$1\" = \"-p\" ]; then\n\
                   read _msg\n\
                   exit 0\n\
                 fi\n\
                 exit 2\n",
                state = state_file.display(),
                log = logout_log.display(),
            );
            std::fs::write(&path, contents).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    pub(crate) fn write_failing_cli(dir: &std::path::Path, secret: &str) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join("fail-claude.cmd");
            let contents = format!(
                "@echo off\r\n\
                 echo {secret}\r\n\
                 echo {secret} 1>&2\r\n\
                 exit /b 1\r\n"
            );
            std::fs::write(&path, contents).unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("fail-claude");
            let contents = format!(
                "#!/bin/sh\n\
                 printf '%s\\n' '{secret}'\n\
                 printf '%s\\n' '{secret}' >&2\n\
                 exit 1\n"
            );
            std::fs::write(&path, contents).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    fn write_hanging_cli(dir: &std::path::Path) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join("hang-claude.cmd");
            std::fs::write(
                &path,
                "@echo off\r\nping -n 6 127.0.0.1 >nul\r\nexit /b 0\r\n",
            )
            .unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("hang-claude");
            std::fs::write(&path, "#!/bin/sh\nexec sleep 5\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    #[test]
    fn logout_command_uses_normal_launcher_and_strips_host_session_variables() {
        let cmd = command(std::path::Path::new("claude"), &["auth", "logout"]);
        let args: Vec<&std::ffi::OsStr> = cmd.as_std().get_args().collect();
        assert_eq!(args, ["auth", "logout"]);
        let removed: Vec<&std::ffi::OsStr> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| value.is_none().then_some(key))
            .collect();
        for variable in HOST_SESSION_VARIABLES {
            assert!(
                removed.contains(&std::ffi::OsStr::new(variable)),
                "missing stripped host session variable {variable}"
            );
        }
    }

    fn blank_result() -> serde_json::Value {
        serde_json::json!({
            "type": "result", "subtype": "success", "result": "Blank prompt",
            "is_error": false, "duration_api_ms": 0, "num_turns": 0,
            "total_cost_usd": 0, "modelUsage": {},
            "usage": { "input_tokens": 0, "output_tokens": 0,
                       "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0 }
        })
    }

    #[test]
    fn only_verified_cli_and_schema_combinations_receive_a_blank() {
        assert!(supports_local_blank("2.1.347", false));
        assert!(!supports_local_blank("2.1.347", true));
        for result in [false, true] {
            assert!(supports_local_blank("2.1.353", result));
            assert!(!supports_local_blank("2.1.354", result));
            assert!(!supports_local_blank("unknown", result));
        }
    }

    #[test]
    fn blank_acknowledgement_requires_a_successful_local_no_op() {
        assert!(local_blank(&blank_result()));
        assert!(matches!(result_of(&blank_result()), Some(Err(_))));
        for (key, value) in [
            ("num_turns", event("1")),
            ("duration_api_ms", event("3")),
            ("is_error", event("true")),
            ("result", event(r#""A real reply""#)),
            ("modelUsage", event(r#"{"opus":{}}"#)),
            ("usage", event("null")),
        ] {
            let mut reply = blank_result();
            reply[key] = value;
            assert!(!local_blank(&reply));
        }
    }

    // The first line is either a normal request or the space. A second
    // space would produce another acknowledgement instead of "cleaned".
    fn cleanup_cli(dir: &std::path::Path, ack: serde_json::Value) -> PathBuf {
        let answer = r#"{"type":"result","result":"cleaned"}"#;
        #[cfg(windows)]
        {
            let path = dir.join("cleanup.cmd");
            std::fs::write(
                &path,
                format!(
                    "@echo off\r\nset /p _msg=\r\n\
                 set _msg | findstr /c:dictated >nul && goto answer\r\n\
                 echo {ack}\r\nset /p _msg=\r\n\
                 set _msg | findstr /c:dictated >nul || exit /b 1\r\n\
                 :answer\r\necho {answer}\r\n"
                ),
            )
            .unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("cleanup");
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\nread -r msg\n\
                 case $msg in *dictated*) ;; *) echo '{ack}'; read -r msg ;; esac\n\
                 case $msg in *dictated*) echo '{answer}' ;; *) exit 1 ;; esac\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    #[tokio::test]
    async fn only_the_dictation_reply_survives_a_blank_or_a_failed_preparation() {
        for valid in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let ack = if valid {
                blank_result()
            } else {
                event(r#"{"type":"result","result":"unexpected"}"#)
            };
            let fake = cleanup_cli(dir.path(), ack);
            let settings = Settings::open(crate::config::Home::at(dir.path())).unwrap();
            let claude = Arc::new(ClaudeCode::new(Arc::new(settings)));
            let verified = ("2.1.347".to_owned(), file_stamp(&fake).unwrap());
            claude.set_test_program(Some(fake));
            let purpose = claude.purpose(None, "Chat".into());
            claude.prepare(purpose, 0, Preparation::AfterReply).await;
            for _ in 0..2 {
                claude
                    .warm(None, "Chat".into(), false, Some(verified.clone()))
                    .await;
            }
            assert!(claude.warm.lock().await.as_ref().unwrap().blank_pending);
            if valid {
                // A fresh process cannot rescue an incorrectly rejected reply.
                claude.set_test_program(None);
            }
            let request = TextRequest {
                model: None,
                instructions: "Chat".into(),
                input: "dictated".into(),
                result: false,
            };
            let reply = claude.generate(request).await.unwrap().reply;
            assert_eq!(reply, Reply::Text("cleaned".into()));
            claude.stop_warm().await;
        }
    }

    #[tokio::test]
    async fn a_missing_blank_reply_falls_back_before_sending_the_dictation() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open(crate::config::Home::at(dir.path())).unwrap();
        let claude = Arc::new(ClaudeCode::new(Arc::new(settings)));
        let hanging = write_hanging_cli(dir.path());
        let verified = ("2.1.347".to_owned(), file_stamp(&hanging).unwrap());
        claude.set_test_program(Some(hanging));
        claude
            .warm(None, "Chat".into(), false, Some(verified))
            .await;
        claude.set_test_program(Some(cleanup_cli(dir.path(), blank_result())));
        let request = TextRequest {
            model: None,
            instructions: "Chat".into(),
            input: "dictated".into(),
            result: false,
        };
        let result = tokio::time::timeout(Duration::from_secs(3), claude.generate(request)).await;
        assert_eq!(
            result.unwrap().unwrap().reply,
            Reply::Text("cleaned".into())
        );
        claude.stop_warm().await;
    }

    #[tokio::test]
    async fn a_late_cleanup_does_not_consume_the_next_recordings_process() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open(crate::config::Home::at(dir.path())).unwrap();
        let claude = Arc::new(ClaudeCode::new(Arc::new(settings)));
        claude.set_test_program(Some(cleanup_cli(dir.path(), blank_result())));
        claude.warm(None, "Email".into(), false, None).await;
        let email = claude
            .warm
            .lock()
            .await
            .as_ref()
            .unwrap()
            .process
            ._instructions
            .clone();
        let request = TextRequest {
            model: None,
            instructions: "Chat".into(),
            input: "dictated".into(),
            result: false,
        };
        let reply = claude.generate(request).await.unwrap().reply;
        assert_eq!(reply, Reply::Text("cleaned".into()));
        let slot = claude.warm.lock().await;
        assert_eq!(slot.as_ref().unwrap().process._instructions, email);
        drop(slot);
        claude.stop_warm().await;
    }

    #[tokio::test]
    async fn warm_prepares_the_requested_style_once_and_respects_sign_out() {
        let dir = tempfile::tempdir().unwrap();
        let fake = write_fake_cli(
            dir.path(),
            &dir.path().join("state"),
            &dir.path().join("log"),
        );
        let settings = Arc::new(Settings::open(crate::config::Home::at(dir.path())).unwrap());
        let claude = Arc::new(ClaudeCode::new(settings));
        let original = file_stamp(&fake).unwrap();
        claude.set_test_program(Some(fake));
        claude.warm(None, "Chat".into(), false, None).await;
        let waiting = async || {
            let slot = claude.warm.lock().await;
            let warm = slot.as_ref().unwrap();
            (warm.process._instructions.clone(), warm.purpose.clone())
        };
        let first = waiting().await;
        claude
            .warm(
                None,
                "Chat".into(),
                false,
                Some(("unknown".into(), original)),
            )
            .await;
        assert_eq!(waiting().await, first);
        assert!(!claude.warm.lock().await.as_ref().unwrap().blank_pending);

        // An external update verified a new executable, but the waiting
        // process still runs the old one.
        let next = cleanup_cli(dir.path(), blank_result());
        let verified = ("2.1.347".to_owned(), file_stamp(&next).unwrap());
        claude.set_test_program(Some(next));
        claude
            .warm(None, "Chat".into(), false, Some(verified))
            .await;
        assert_eq!(waiting().await, first);
        assert!(!claude.warm.lock().await.as_ref().unwrap().blank_pending);

        claude.warm(None, "Email".into(), false, None).await;
        let previous = claude.purpose(None, "Chat".into());
        let turn = claude.warm_turn.load(Ordering::SeqCst);
        claude
            .prepare(previous.clone(), turn, Preparation::AfterReply)
            .await;
        assert_eq!(waiting().await.1.instructions, "Email");
        claude.warm(None, "Write".into(), true, None).await;
        assert!(claude.warm_form.lock().await.is_some());
        assert_eq!(waiting().await.1.instructions, "Email");
        claude.stop_warm().await;
        assert!(claude.warm_form.lock().await.is_none());
        claude
            .prepare(previous, turn, Preparation::AfterReply)
            .await;
        assert!(claude.warm.lock().await.is_none());
    }

    #[tokio::test]
    async fn sign_out_runs_claude_auth_logout_and_clears_state() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("signed-in");
        let logout_log = dir.path().join("logout.log");
        std::fs::write(&state_file, "1").unwrap();
        let fake = write_fake_cli(dir.path(), &state_file, &logout_log);

        let settings = Arc::new(Settings::open(crate::config::Home::at(dir.path())).unwrap());
        settings
            .update(|config| {
                config.claude_model = Some("sonnet".into());
                config.cloud.set_fast(ID, "sonnet", true);
                config.claude_effort = Effort::High;
            })
            .unwrap();
        let claude = Arc::new(ClaudeCode::new(Arc::clone(&settings)));
        claude.set_test_program(Some(fake));

        // Seed cached auth via status, plus learned plan state, a pending sign-in, and a warm process.
        let before = claude.status().await;
        assert!(before.ready);
        assert_eq!(before.account.as_deref(), Some("owner@example.com"));
        assert_eq!(before.action, Some(Action::Use));

        claude.change_plan(|plan| {
            plan.account = Some("owner@example.com".into());
            plan.credits = Some(true);
            plan.includes.insert("fable".into(), true);
        });
        assert!(settings.home().file(PLAN_FILE).exists());

        let (page, mut ended) = claude.begin_sign_in().await.unwrap();
        assert_eq!(page, "https://claude.ai/oauth/authorize?code=true");
        assert!(claude.sign_in.lock().await.is_some());

        let purpose = Purpose {
            model: "sonnet".into(),
            instructions: "Clean.".into(),
            fast: false,
            effort: Effort::Low,
            result: false,
        };
        let process = claude.start(&purpose).unwrap();
        *claude.warm.lock().await = Some(Warm {
            purpose,
            process,
            started: Instant::now(),
            recording: false,
            blank_pending: false,
        });

        claude.sign_out().await.unwrap();

        assert_eq!(
            std::fs::read_to_string(&logout_log).unwrap().trim(),
            "auth logout"
        );
        assert!(!state_file.exists());
        assert!(claude.warm.lock().await.is_none());
        assert!(claude.sign_in.lock().await.is_none());
        assert!(claude.auth.lock().await.is_none());
        assert!(claude.plan_asked.lock().await.is_none());
        assert_eq!(claude.plan(), Plan::default());
        assert!(!claude.learned());
        assert!(!settings.home().file(PLAN_FILE).exists());
        let stopped = tokio::time::timeout(
            Duration::from_secs(5),
            ended.wait_for(|done| *done == Some(false)),
        )
        .await;
        assert!(stopped.is_ok());

        // User settings stay untouched.
        let config = settings.get();
        assert_eq!(config.claude_model.as_deref(), Some("sonnet"));
        assert!(config.cloud.fast_for(ID, "sonnet"));
        assert_eq!(config.claude_effort, Effort::High);

        // Next status asks the CLI again and sees it signed out.
        let after = claude.status().await;
        assert!(!after.ready);
        assert_eq!(after.problem, Some(Problem::NotSignedIn));
        assert_eq!(after.action, Some(Action::SignIn));
        assert_eq!(after.account, None);
        assert!(!after.fast_allowed);
    }

    #[tokio::test]
    async fn sign_out_reports_missing_failed_and_timed_out_cli_privately() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(crate::config::Home::at(dir.path())).unwrap());
        let claude = Arc::new(ClaudeCode::new(settings));

        // Missing binary reports NotInstalled and clears cached auth.
        claude.set_test_program(None);
        *claude.auth.lock().await = Some((
            Instant::now(),
            Auth::SignedIn {
                account: Some("owner@example.com".into()),
            },
        ));
        let missing = claude.sign_out().await.unwrap_err();
        assert_eq!(missing.problem, Problem::NotInstalled);
        assert_eq!(
            missing.message,
            "Claude Code is not installed on this computer"
        );
        assert!(claude.auth.lock().await.is_none());

        // Non-zero exit returns a private error message without leaking CLI stdout/stderr.
        let secret = "sk-ant-secret-token-do-not-leak";
        claude.set_test_program(Some(write_failing_cli(dir.path(), secret)));
        *claude.auth.lock().await = Some((
            Instant::now(),
            Auth::SignedIn {
                account: Some("owner@example.com".into()),
            },
        ));
        let failed = claude.sign_out().await.unwrap_err();
        assert_eq!(failed.problem, Problem::Upstream);
        assert_eq!(failed.message, "Claude Code could not sign out");
        assert!(!failed.message.contains(secret));
        assert!(claude.auth.lock().await.is_none());

        // Hanging logout respects the bounded timeout and clears cached auth.
        claude.set_test_program(Some(write_hanging_cli(dir.path())));
        *claude.auth.lock().await = Some((
            Instant::now(),
            Auth::SignedIn {
                account: Some("owner@example.com".into()),
            },
        ));
        let timed_out = claude
            .sign_out_within(Duration::from_millis(150))
            .await
            .unwrap_err();
        assert_eq!(timed_out.problem, Problem::Timeout);
        assert_eq!(
            timed_out.message,
            "Claude Code did not finish signing out in time"
        );
        assert!(claude.auth.lock().await.is_none());
    }

    #[tokio::test]
    #[should_panic(expected = "isolated fake Claude Code program")]
    async fn sign_out_refuses_to_run_real_cli_in_tests_without_fake_override() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open(crate::config::Home::at(dir.path())).unwrap());
        let claude = ClaudeCode::new(settings);
        let _ = claude.sign_out().await;
    }

    /// Notes the retry limit and its arguments, then answers one message
    /// with `reply`.
    fn form_cli(dir: &std::path::Path, reply: &str, log: &std::path::Path) -> PathBuf {
        #[cfg(windows)]
        {
            let path = dir.join("form.cmd");
            std::fs::write(
                &path,
                format!(
                    "@echo off\r\n>\"{log}\" echo %MAX_STRUCTURED_OUTPUT_RETRIES% %*\r\n\
                     set /p _msg=\r\necho {reply}\r\n",
                    log = log.display(),
                ),
            )
            .unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("form");
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$MAX_STRUCTURED_OUTPUT_RETRIES $*\" > '{log}'\n\
                     read -r msg\nprintf '%s\\n' '{reply}'\n",
                    log = log.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    #[tokio::test]
    async fn a_result_request_reads_the_form_and_keeps_the_cleanup_process() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open(crate::config::Home::at(dir.path())).unwrap();
        let claude = Arc::new(ClaudeCode::new(Arc::new(settings)));
        claude.set_test_program(Some(cleanup_cli(dir.path(), blank_result())));
        claude.warm(None, "Chat".into(), false, None).await;
        let waiting = claude
            .warm
            .lock()
            .await
            .as_ref()
            .unwrap()
            .process
            ._instructions
            .clone();

        let log = dir.path().join("arguments");
        let reply = r#"{"type":"result","subtype":"success","is_error":false,"result":"","structured_output":{"status":"write","text":"Hi there"},"usage":{"input_tokens":3,"output_tokens":2}}"#;
        claude.set_test_program(Some(form_cli(dir.path(), reply, &log)));
        claude.warm(None, "Chat".into(), true, None).await;
        // Only the prepared form process can answer now.
        claude.set_test_program(None);
        let request = TextRequest {
            model: None,
            instructions: "Chat".into(),
            input: "Say hi".into(),
            result: true,
        };
        let generated = claude.generate(request).await.unwrap();
        let form = result::read(serde_json::json!({"status":"write","text":"Hi there"})).unwrap();
        assert_eq!(generated.reply, Reply::Result(form));
        assert!(generated.usage.is_some());
        let arguments = std::fs::read_to_string(&log).unwrap();
        assert!(arguments.starts_with("1 "), "{arguments}");
        assert!(arguments.contains("--json-schema"), "{arguments}");
        assert!(arguments.contains("cannot_apply"), "{arguments}");
        assert!(arguments.contains("--tools"), "{arguments}");
        assert!(claude.warm_form.lock().await.is_none());
        // The cleanup process still waits, and nothing took its place.
        let slot = claude.warm.lock().await;
        assert_eq!(slot.as_ref().unwrap().process._instructions, waiting);
        drop(slot);
        claude.stop_warm().await;
    }

    #[tokio::test]
    async fn a_result_request_never_takes_text_for_the_form() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open(crate::config::Home::at(dir.path())).unwrap();
        let claude = Arc::new(ClaudeCode::new(Arc::new(settings)));
        let log = dir.path().join("arguments");
        let text = r#"{"type":"result","subtype":"success","is_error":false,"result":"Hi there"}"#;
        claude.set_test_program(Some(form_cli(dir.path(), text, &log)));
        let request = TextRequest {
            model: None,
            instructions: "Chat".into(),
            input: "Say hi".into(),
            result: true,
        };
        assert!(claude.generate(request).await.is_err());
        // A text request is never sent the schema.
        let request = TextRequest {
            model: None,
            instructions: "Chat".into(),
            input: "Say hi".into(),
            result: false,
        };
        let reply = claude.generate(request).await.unwrap().reply;
        assert_eq!(reply, Reply::Text("Hi there".into()));
        let arguments = std::fs::read_to_string(&log).unwrap();
        assert!(!arguments.contains("--json-schema"), "{arguments}");
        claude.stop_warm().await;
    }

    #[test]
    fn only_a_checked_form_is_a_result() {
        let success = |form: serde_json::Value| serde_json::json!({"type":"result","subtype":"success","is_error":false,"result":"","structured_output":form});
        let form = form_of(&success(
            serde_json::json!({"status":"answer","text":"Yes."}),
        ));
        assert_eq!(form.unwrap().unwrap().status, result::Status::Answer);
        for event in [
            success(serde_json::Value::Null),
            success(serde_json::json!({"status":"answer","text":"Yes.","extra":1})),
            success(serde_json::json!("Yes.")),
            event(r#"{"type":"result","subtype":"success","is_error":false,"result":"Yes."}"#),
            event(
                r#"{"type":"result","subtype":"error_max_structured_output_retries","is_error":true}"#,
            ),
            event(
                r#"{"type":"result","subtype":"error_max_structured_output_retries","is_error":false,"structured_output":{"status":"answer","text":"Yes."}}"#,
            ),
            event(
                r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error","structured_output":{"status":"answer","text":"Yes."}}"#,
            ),
            blank_result(),
        ] {
            assert!(matches!(form_of(&event), Some(Err(_))), "{event}");
        }
        // A retry limit is not the account's usage limit.
        let retries = event(
            r#"{"type":"result","subtype":"error_max_structured_output_retries","is_error":true,"result":"retry limit"}"#,
        );
        assert_eq!(
            form_of(&retries).unwrap().unwrap_err().problem,
            Problem::Upstream
        );
        assert!(form_of(&event(r#"{"type":"system","subtype":"init"}"#)).is_none());
        let signed_out = event(
            r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#,
        );
        assert_eq!(
            form_of(&signed_out).unwrap().unwrap_err().problem,
            Problem::NotSignedIn
        );
    }

    #[test]
    fn only_a_claude_code_that_refuses_bad_schemas_returns_results() {
        assert!(returns_results(Some("2.1.205")));
        assert!(returns_results(Some("2.1.350")));
        assert!(returns_results(Some("3.0.0")));
        assert!(!returns_results(Some("2.1.204")));
        assert!(!returns_results(Some("2.1.205-beta.1")));
        assert!(!returns_results(Some("garbled")));
        assert!(!returns_results(None));
    }
}
