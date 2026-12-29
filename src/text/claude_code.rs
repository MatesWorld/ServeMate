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
//! Which models are offered is what Claude Code itself lists for the
//! signed-in account, asked without sending a prompt: each by its exact name,
//! such as Opus 5.5, with whether it offers Fast. A request names the exact
//! model, so Claude Code never picks another one. The model list
//! (`manifest.rs`) says which of them are worth offering beside the ones
//! Claude Code puts first, and stands in until Claude Code has answered. What
//! the account may use of a model (one its plan does not include, Fast) is
//! learned from what Claude Code says while it answers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use super::code_sign_in::{self, Ended, Waiting};
use super::install::{file_stamp, FileStamp};
use super::manifest::{self, Listed, ListedModel};
use super::result::{self, Form};
use super::{
    Action, GeneratedText, ModelInfo, Problem, ProviderKind, ProviderStatus, Reply, TextError,
    TextRequest,
};
use crate::config::{Config, Effort, Settings};

pub const ID: &str = "claude_code";
const NAME: &str = "Claude Code";
/// Where a person gets Claude Code.
const INSTALL_PAGE: &str = "https://claude.com/product/claude-code";

/// What the signed-in account may use, as Claude Code last said.
const PLAN_FILE: &str = "claude-plan.json";
/// A plan changes rarely: what it includes is asked again after a week.
const PLAN_LIFETIME: Duration = Duration::from_secs(7 * 24 * 3600);
/// A question about the plan that got no answer is asked again after this.
const PLAN_RETRY: Duration = Duration::from_secs(3600);

/// How long Claude Code's own model list is kept before it is asked again.
const REPORT_LIFETIME: Duration = Duration::from_secs(3600);
/// A list Claude Code did not give is asked for again after this.
const REPORT_RETRY: Duration = Duration::from_secs(60);
/// How long Claude Code may take to say which models it offers.
const REPORT_TIMEOUT: Duration = Duration::from_secs(15);
/// Asks a Claude Code that was sent no prompt what it offers the account.
const REPORT_REQUEST: &str =
    r#"{"type":"control_request","request_id":"models","request":{"subtype":"initialize"}}"#;

/// A model as Claude Code itself lists it for the signed-in account.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reported {
    /// The exact model, as `claude-opus-5-5`.
    id: String,
    /// Claude Code's short name for it, as `opus`, on the row that has one.
    alias: Option<String>,
    /// Claude Code's own name for it.
    name: String,
    /// Whether Claude Code offers Fast for it.
    fast: bool,
    /// Whether Claude Code lists it among its older models.
    older: bool,
}

/// What Claude Code last said it offers, and whom and which program it was
/// asked for.
#[derive(Debug, Clone)]
struct Report {
    at: Instant,
    /// How long it stands: less when Claude Code did not answer.
    lifetime: Duration,
    account: Option<String>,
    binary: Option<FileStamp>,
    models: Vec<Reported>,
}

/// A model id without the context window Claude Code may append, as `[1m]`.
fn exact(id: &str) -> &str {
    id.split('[').next().unwrap_or(id).trim()
}

/// The models in Claude Code's answer to [`REPORT_REQUEST`].
fn reported_models(answer: &serde_json::Value) -> Vec<Reported> {
    let rows = answer["response"]["response"]["models"].as_array();
    rows.into_iter()
        .flatten()
        .filter_map(|row| {
            let value = exact(row["value"].as_str()?);
            // `default` points at Claude Code's own default, not at a model.
            if value.is_empty() || value == "default" {
                return None;
            }
            let id = row["resolvedModel"]
                .as_str()
                .map(exact)
                .filter(|id| !id.is_empty())
                .unwrap_or(value);
            Some(Reported {
                id: id.to_string(),
                alias: (value != id).then(|| value.to_string()),
                name: row["displayName"].as_str().unwrap_or_default().to_string(),
                fast: row["supportsFastMode"] == true,
                older: row["overflow"] == true,
            })
        })
        .collect()
}

/// `claude-opus-5-5-20260101` as `Opus 5.5`: the name of a model the list
/// does not know yet. Nothing for an id of another shape.
fn name_of(id: &str) -> Option<String> {
    let mut parts = id.strip_prefix("claude-")?.split('-');
    let family = parts.next()?;
    let mut letters = family.chars();
    let first = letters.next().filter(char::is_ascii_alphabetic)?;
    let version: Vec<&str> = parts
        .take_while(|part| {
            (1..=2).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
        })
        .collect();
    (!version.is_empty()).then(|| {
        format!(
            "{}{} {}",
            first.to_ascii_uppercase(),
            letters.as_str(),
            version.join(".")
        )
    })
}

/// The models to offer, each as exactly what would run. Until Claude Code
/// has said what it offers, the list's. Then the list's models Claude Code
/// has, in the list's order, and any model Claude Code puts first that the
/// list does not know yet: a new one. Fast is as Claude Code says.
fn offered(list: &Listed, reported: &[Reported]) -> Vec<ListedModel> {
    let known = |row: &Reported| list.model(&row.id).map(|model| &model.id);
    // An older Claude Code names no model that offers Fast; the list does.
    let says_fast = reported.iter().any(|row| row.fast);
    let mut offered: Vec<ListedModel> = list
        .models
        .iter()
        .filter_map(|model| {
            let mut rows = reported
                .iter()
                .filter(|row| known(row) == Some(&model.id))
                .peekable();
            rows.peek()?;
            Some(ListedModel {
                fast: if says_fast {
                    rows.any(|row| row.fast)
                } else {
                    model.fast
                },
                ..model.clone()
            })
        })
        .collect();
    for row in reported {
        if row.older || known(row).is_some() || offered.iter().any(|model| model.id == row.id) {
            continue;
        }
        offered.push(unlisted(row));
    }
    if offered.is_empty() {
        return list.models.clone();
    }
    offered
}

/// A model Claude Code has that the list does not know.
fn unlisted(row: &Reported) -> ListedModel {
    let name = name_of(&row.id)
        .or_else(|| Some(row.name.clone()).filter(|name| !name.trim().is_empty()))
        .unwrap_or_else(|| row.id.clone());
    ListedModel {
        id: row.id.clone(),
        name,
        aliases: Vec::new(),
        efforts: Vec::new(),
        fast: row.fast,
        plan_check: false,
    }
}

/// The exact model `name` stands for. The list's reading of a short name such
/// as `opus` stands while Claude Code has that model, so a new model moves
/// nobody until a newer list says so. Then Claude Code's own reading, else
/// `name` itself.
fn resolve(list: &Listed, reported: &[Reported], name: &str) -> String {
    let name = exact(name);
    let listed = list.model(name).map(|model| model.id.as_str());
    let has = |id: &str| reported.is_empty() || reported.iter().any(|row| row.id == id);
    let said = reported
        .iter()
        .find(|row| row.alias.as_deref() == Some(name))
        .map(|row| row.id.as_str());
    listed
        .filter(|id| has(id))
        .or(said)
        .or(listed)
        .unwrap_or(name)
        .to_string()
}

/// The model saved for Claude Code: the one cleanup names, else its own.
fn saved_model(config: &Config) -> Option<&str> {
    let cleanup = config.cleanup.as_ref();
    cleanup
        .filter(|choice| choice.provider == ID)
        .and_then(|choice| choice.model.as_deref())
        .or(config.claude_model.as_deref())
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
    /// What Claude Code last said it offers.
    report: RwLock<Option<Report>>,
    /// One asking at a time.
    report_asking: Mutex<()>,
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
            report: RwLock::new(None),
            report_asking: Mutex::new(()),
            plan_asked: Mutex::new(None),
            learned: AtomicBool::new(false),
            sign_in: Mutex::new(None),
            #[cfg(test)]
            test_program: RwLock::new(None),
        }
    }

    /// The newest trusted list of Claude Code's models.
    fn list(&self) -> Listed {
        manifest::provider(ID)
    }

    /// What Claude Code last said it offers; nothing until it has.
    fn reported(&self) -> Vec<Reported> {
        let report = self.report.read().unwrap_or_else(|p| p.into_inner());
        report
            .as_ref()
            .map_or_else(Vec::new, |report| report.models.clone())
    }

    /// The models to offer now, each as exactly what would run.
    fn models(&self) -> Vec<ListedModel> {
        offered(&self.list(), &self.reported())
    }

    /// The models to offer, and each of `used` that Claude Code now lists
    /// among its older ones: a model in use stays in view and keeps its Fast.
    fn models_and(&self, used: &[&str]) -> Vec<ListedModel> {
        let mut models = self.models();
        let reported = self.reported();
        for id in used {
            if !models.iter().any(|model| model.id == *id) {
                models.extend(reported.iter().find(|row| row.id == *id).map(unlisted));
            }
        }
        models
    }

    /// The names a speed choice is kept under: the model as chosen, which is
    /// a short name or the default's until an exact model is picked, and the
    /// exact model it stands for. Normal speed then outlasts a short name
    /// moving to a newer model, and does not follow a switch to another model.
    fn speed_names(&self, chosen: Option<&str>) -> [String; 2] {
        let list = self.list();
        let name = exact(chosen.unwrap_or(list.default_name()));
        [name.to_string(), resolve(&list, &self.reported(), name)]
    }

    /// Whether Fast is chosen for the model `chosen`, else the default.
    fn fast_chosen(&self, config: &Config, chosen: Option<&str>) -> bool {
        let names = self.speed_names(chosen);
        names.iter().all(|name| config.cloud.fast_for(ID, name))
    }

    /// Keeps a speed for the model `config` has Claude Code use.
    pub fn choose_speed(&self, config: &mut Config, fast: bool) {
        for name in self.speed_names(saved_model(config)) {
            config.cloud.set_fast(ID, &name, fast);
        }
    }

    /// The exact model a request runs: the one `chosen`, else the default.
    pub fn exact_model(&self, chosen: Option<&str>) -> String {
        let list = self.list();
        resolve(
            &list,
            &self.reported(),
            chosen.unwrap_or(list.default_name()),
        )
    }

    /// Asks Claude Code which models it offers `account`, when that is not
    /// known, is old, or was said by another Claude Code. No prompt is sent,
    /// so it spends nothing of the account's.
    async fn refresh_report(&self, account: &Option<String>) {
        let Some(program) = self.resolved_program() else {
            return;
        };
        let binary = file_stamp(&program);
        let fresh = |report: &Option<Report>| {
            report.as_ref().is_some_and(|report| {
                report.at.elapsed() < report.lifetime
                    && &report.account == account
                    && report.binary == binary
            })
        };
        let _asking = self.report_asking.lock().await;
        if fresh(&self.report.read().unwrap_or_else(|p| p.into_inner())) {
            return;
        }
        // A test never runs the real program for this.
        if cfg!(test) {
            return;
        }
        let folder = self.settings.home().file("claude-code");
        let asked = tokio::time::timeout(REPORT_TIMEOUT, list_models(&program, &folder)).await;
        let models = asked.ok().flatten().unwrap_or_default();
        let answered = !models.is_empty();
        if !answered {
            log::warn!("Claude Code did not say which models it offers");
        }
        let mut report = self.report.write().unwrap_or_else(|p| p.into_inner());
        // An answer that did not come keeps what the same account last got,
        // and is asked for again soon.
        let models = match report.take() {
            Some(last) if !answered && &last.account == account => last.models,
            _ => models,
        };
        *report = Some(Report {
            at: Instant::now(),
            lifetime: if answered {
                REPORT_LIFETIME
            } else {
                REPORT_RETRY
            },
            account: account.clone(),
            binary,
            models,
        });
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

    fn default_model(&self) -> String {
        self.exact_model(self.settings.get().claude_model.as_deref())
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
            .into_iter()
            .filter(|model| model.plan_check)
            .filter(|model| !fresh || !plan.includes.contains_key(&model.id))
            .map(|model| model.id)
            .collect();
        // Fast needs the same answer, from any model.
        if ask.is_empty() && (!fresh || plan.credits.is_none()) {
            ask.push(self.exact_model(None));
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
            self.refresh_report(account).await;
            self.refresh_plan(account).await;
        }
        let plan = self.plan();
        let settings = self.settings.get();
        let chosen = self.default_model();
        let used = self.exact_model(saved_model(&settings));
        let models = self.models_and(&[&chosen, &used]);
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
            models: models
                .into_iter()
                .filter(|model| !model.plan_check || plan.includes.get(&model.id) == Some(&true))
                .map(|model| ModelInfo {
                    efforts: Vec::new(),
                    id: model.id,
                    name: model.name,
                    fast: model.fast,
                })
                .collect(),
            dictation_model: None,
            fast: self.fast_chosen(&settings, saved_model(&settings)),
            default_model: Some(chosen),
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
        // Its models are asked for again; the last answer stands until then.
        let mut report = self.report.write().unwrap_or_else(|p| p.into_inner());
        if let Some(report) = report.as_mut() {
            report.lifetime = Duration::ZERO;
        }
    }

    /// Clears the cached account plan details learned from past answers.
    async fn clear_plan(&self) {
        {
            let mut plan = self.plan.write().unwrap_or_else(|p| p.into_inner());
            *plan = Plan::default();
        }
        *self.plan_asked.lock().await = None;
        *self.report.write().unwrap_or_else(|p| p.into_inner()) = None;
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
        let settings = self.settings.get();
        let chosen = model.as_deref().or(settings.claude_model.as_deref());
        // The exact model, so Claude Code never picks another one.
        let model = self.exact_model(chosen);
        let offers_fast = |one: &ListedModel| one.id == model && one.fast;
        Purpose {
            effort: settings.claude_effort,
            // Fast only where Claude offers it and the account can use it.
            fast: self.fast_chosen(&settings, chosen)
                && self.plan().fast()
                && self.models_and(&[&model]).iter().any(offers_fast),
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

/// Asks a Claude Code started for nothing else which models it offers the
/// signed-in account. It is sent no prompt, so no model answers.
async fn list_models(program: &std::path::Path, folder: &std::path::Path) -> Option<Vec<Reported>> {
    std::fs::create_dir_all(folder).ok()?;
    let arguments = [
        "-p",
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
    ];
    // Claude Code may ask Claude here: only then does it also name the
    // models it lists as older, which the account can still choose.
    let mut child = command(program, &arguments)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    stdin
        .write_all(format!("{REPORT_REQUEST}\n").as_bytes())
        .await
        .ok()?;
    stdin.flush().await.ok()?;
    let mut lines = BufReader::new(child.stdout.take()?).lines();
    while let Some(line) = lines.next_line().await.ok()? {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if event["type"] == "control_response" {
            return Some(reported_models(&event));
        }
    }
    None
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
        const FABLE: &str = "claude-fable-5-2";
        let state = dir.path().join("signed-in");
        std::fs::write(&state, "").unwrap();
        claude.set_test_program(Some(write_fake_cli(
            dir.path(),
            &state,
            &dir.path().join("logout"),
        )));
        let status = claude.status().await;
        assert!(status.ready);
        assert!(!status.models.iter().any(|m| m.id == FABLE));
        assert!(!status.fast_allowed);
        assert!(!status.fast_refused);

        claude.change_plan(|plan| {
            plan.includes.insert(FABLE.into(), true);
        });
        let fast = Purpose {
            model: "claude-opus-5-5".into(),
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
        let status = claude.status().await;
        assert!(status.fast_allowed);
        assert!(!status.fast_refused);
        assert!(status.models.iter().any(|m| m.id == FABLE && m.fast));
        assert!(status
            .models
            .iter()
            .any(|m| m.id == "claude-haiku-5-5" && !m.fast));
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
            model: FABLE.into(),
            fast: false,
            ..fast
        };
        claude.learn(&fable, &billed);
        let status = claude.status().await;
        assert!(!status.models.iter().any(|m| m.id == FABLE));
        assert!(!status.fast_allowed);
        assert!(status.fast_refused);
        // It is kept for the next start.
        assert_eq!(ClaudeCode::new(settings).plan(), claude.plan());
    }

    /// Claude Code's answer, as 2.1.353 gave it once a newer Opus was out.
    fn report() -> Vec<Reported> {
        reported_models(&event(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"models","response":{"models":[
                {"value":"default","resolvedModel":"claude-opus-5-6","displayName":"Default (recommended)"},
                {"value":"opus","resolvedModel":"claude-opus-5-6","displayName":"Opus"},
                {"value":"fable","resolvedModel":"claude-fable-5-2","displayName":"Fable","supportsFastMode":true},
                {"value":"sonnet[1m]","resolvedModel":"claude-sonnet-5-5[1m]","displayName":"Sonnet"},
                {"value":"haiku","resolvedModel":"claude-haiku-5-5","displayName":"Haiku"},
                {"value":"claude-opus-5-5","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5","overflow":true,"supportsFastMode":true},
                {"value":"claude-opus-4-8","resolvedModel":"claude-opus-4-8","displayName":"Opus 4.8","overflow":true,"supportsFastMode":true}
            ]}}}"#,
        ))
    }

    #[tokio::test]
    #[ignore = "uses the installed Claude Code's sign-in"]
    async fn the_installed_claude_code_says_which_models_it_offers() {
        let dir = tempfile::tempdir().unwrap();
        let claude = program().unwrap();
        let asked = list_models(&claude, dir.path());
        let reported = tokio::time::timeout(REPORT_TIMEOUT, asked)
            .await
            .unwrap()
            .unwrap();
        for row in &reported {
            println!("{row:?}");
        }
        let opus = reported
            .iter()
            .find(|row| row.alias.as_deref() == Some("opus"))
            .unwrap();
        assert!(opus.id.starts_with("claude-opus-"));
        let list = manifest::provider(ID);
        for model in offered(&list, &reported) {
            println!("offered: {} ({}) fast={}", model.name, model.id, model.fast);
        }
    }

    #[test]
    fn claude_codes_own_list_names_each_exact_model() {
        let reported = report();
        // `default` is a pointer, not a model.
        assert_eq!(reported.len(), 6);
        assert_eq!(
            reported[0],
            Reported {
                id: "claude-opus-5-6".into(),
                alias: Some("opus".into()),
                name: "Opus".into(),
                fast: false,
                older: false,
            }
        );
        // The context window is no part of the model.
        assert_eq!(reported[2].id, "claude-sonnet-5-5");
        assert_eq!(reported[2].alias.as_deref(), Some("sonnet"));
        assert!(reported[4].older && reported[4].fast && reported[4].alias.is_none());
        assert!(reported_models(&event(r#"{"type":"control_response"}"#)).is_empty());
    }

    #[test]
    fn a_new_model_is_offered_at_once_beside_the_ones_the_list_names() {
        let list = manifest::provider(ID);
        // Until Claude Code has answered, the list's models.
        assert_eq!(offered(&list, &[]), list.models);

        let offered = offered(&list, &report());
        let ids: Vec<_> = offered.iter().map(|model| model.id.as_str()).collect();
        // The list's order, then the new model. An older model the list
        // does not name stays out.
        assert_eq!(
            ids,
            [
                "claude-haiku-5-5",
                "claude-sonnet-5-5",
                "claude-opus-5-5",
                "claude-fable-5-2",
                "claude-opus-5-6"
            ]
        );
        let model = |id: &str| offered.iter().find(|model| model.id == id).unwrap();
        // The new model is named by what it is, and offers no Fast.
        assert_eq!(model("claude-opus-5-6").name, "Opus 5.6");
        assert!(!model("claude-opus-5-6").fast);
        assert!(model("claude-opus-5-5").fast && model("claude-fable-5-2").fast);
        assert!(model("claude-fable-5-2").plan_check);
    }

    #[test]
    fn fast_is_as_claude_code_says_once_it_says_so() {
        let list = manifest::provider(ID);
        let row = |id: &str, fast| Reported {
            id: id.into(),
            alias: None,
            name: String::new(),
            fast,
            older: false,
        };
        // Claude Code stopped offering Fast for Opus 5.5.
        let reported = [row("claude-opus-5-5", false), row("claude-fable-5-2", true)];
        let fast: Vec<_> = offered(&list, &reported)
            .into_iter()
            .map(|model| (model.id, model.fast))
            .collect();
        assert_eq!(
            fast,
            [
                ("claude-opus-5-5".to_string(), false),
                ("claude-fable-5-2".to_string(), true)
            ]
        );
        // An older Claude Code names no Fast at all: the list says.
        let silent = [row("claude-opus-5-5", false)];
        assert!(offered(&list, &silent)[0].fast);
    }

    #[test]
    fn a_short_name_moves_nobody_while_claude_code_has_the_model() {
        let list = manifest::provider(ID);
        // Before Claude Code has answered, as the list reads it.
        assert_eq!(resolve(&list, &[], "opus"), "claude-opus-5-5");
        // Claude Code moved `opus` on, and still has the model the list names.
        let mut reported = report();
        assert_eq!(resolve(&list, &reported, "opus"), "claude-opus-5-5");
        // Once it is gone, the short name is read as Claude Code reads it.
        reported.retain(|row| row.id != "claude-opus-5-5");
        assert_eq!(resolve(&list, &reported, "opus"), "claude-opus-5-6");
        assert_eq!(resolve(&list, &reported, "sonnet[1m]"), "claude-sonnet-5-5");
        // A chosen model stays the one chosen.
        assert_eq!(
            resolve(&list, &reported, "claude-opus-5-5"),
            "claude-opus-5-5"
        );
        assert_eq!(resolve(&list, &reported, "claude-next"), "claude-next");
    }

    /// A Claude Code that has said what it offers and can use Fast.
    fn claude_with(dir: &std::path::Path, models: Vec<Reported>) -> (Arc<Settings>, ClaudeCode) {
        let settings = Arc::new(Settings::open(crate::config::Home::at(dir)).unwrap());
        let claude = ClaudeCode::new(Arc::clone(&settings));
        claude.change_plan(|plan| plan.credits = Some(true));
        *claude.report.write().unwrap() = Some(Report {
            at: Instant::now(),
            lifetime: REPORT_LIFETIME,
            account: None,
            binary: None,
            models,
        });
        (settings, claude)
    }

    #[test]
    fn normal_speed_outlasts_a_short_name_that_moves_and_stays_with_its_model() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, claude) = claude_with(dir.path(), report());
        let purpose = |model: Option<&str>| claude.purpose(model.map(str::to_owned), "Chat".into());
        assert_eq!(purpose(None).model, "claude-opus-5-5");
        assert!(purpose(None).fast);
        settings
            .update(|config| claude.choose_speed(config, false))
            .unwrap();
        assert!(!purpose(None).fast);
        // The same model, picked by its exact name.
        assert!(!purpose(Some("claude-opus-5-5")).fast);
        // Another model has its own speed.
        assert!(purpose(Some("claude-fable-5-2")).fast);
        // Claude Code drops the model: the default moves on, and stays normal.
        claude
            .report
            .write()
            .unwrap()
            .as_mut()
            .unwrap()
            .models
            .retain(|row| row.id != "claude-opus-5-5");
        assert_eq!(purpose(None).model, "claude-opus-5-6");
        assert!(!purpose(None).fast);
    }

    #[test]
    fn speed_is_kept_for_the_model_cleanup_names() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, claude) = claude_with(dir.path(), report());
        settings
            .update(|config| {
                config.cleanup = Some(crate::config::CleanupChoice {
                    provider: ID.into(),
                    model: Some("claude-fable-5-2".into()),
                });
                claude.choose_speed(config, false);
            })
            .unwrap();
        let config = settings.get();
        assert!(!claude.fast_chosen(&config, saved_model(&config)));
        assert!(
            !claude
                .purpose(Some("claude-fable-5-2".into()), "Chat".into())
                .fast
        );
        // The provider's own model was not the one in use.
        assert!(claude.purpose(None, "Chat".into()).fast);
    }

    #[test]
    fn an_older_model_in_use_keeps_the_fast_claude_code_offers_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let (_settings, claude) = claude_with(dir.path(), report());
        assert!(!claude
            .models()
            .iter()
            .any(|one| one.id == "claude-opus-4-8"));
        let purpose = claude.purpose(Some("claude-opus-4-8".into()), "Chat".into());
        assert_eq!(purpose.model, "claude-opus-4-8");
        assert!(purpose.fast);
    }

    #[test]
    fn an_unlisted_model_is_named_by_its_id() {
        assert_eq!(name_of("claude-opus-5-6").as_deref(), Some("Opus 5.6"));
        assert_eq!(
            name_of("claude-haiku-4-5-20251001").as_deref(),
            Some("Haiku 4.5")
        );
        assert_eq!(name_of("claude-fable-6").as_deref(), Some("Fable 6"));
        assert_eq!(name_of("claude-next"), None);
        assert_eq!(name_of("gpt-6"), None);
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
                config.cloud.set_fast(ID, "sonnet", false);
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
        stopped
            .expect("sign-in did not stop in time")
            .expect("sign-in ended without reporting that it stopped");

        // User settings stay untouched.
        let config = settings.get();
        assert_eq!(config.claude_model.as_deref(), Some("sonnet"));
        assert!(!config.cloud.fast_for(ID, "sonnet"));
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
