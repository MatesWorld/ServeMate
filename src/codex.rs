//! Local Codex CLI, signed in separately from the ChatGPT text provider.
//! The CLI owns its credentials. Only callers on this computer can manage the
//! account or send audio recordings. Each request gets a fresh process.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::recording::{wav_base64, Recording};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use crate::config::{Effort, Home};
use crate::problem::{Problem, ServerError};
#[cfg(not(windows))]
use crate::text::install::is_executable_file;
use crate::text::install::{resolve_custom_program, search_dirs};
use crate::text::{result, GeneratedText, ModelInfo, Reply, TokenUsage};

pub const ID: &str = "codex";
pub const NAME: &str = "ChatGPT via Codex";
pub const MODEL: &str = "gpt-6.3-astra";
pub const MODEL_NAME: &str = "GPT-6.3 Astra";
/// Where a person gets Codex CLI.
pub const INSTALL_PAGE: &str = "https://openai.com/codex";
/// Codex's name for the service tier it shows as Fast.
const FAST_TIER: &str = "priority";
/// How the `result` form reaches Codex: as the schema of its final reply,
/// which needs no tool and no second model call.
const RESULT_NOTE: &str =
    "Here `result` is not a tool: your final reply is the result itself, one JSON object of its fields.";

type Result<T> = std::result::Result<T, ServerError>;

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    NotInstalled,
    NotSignedIn,
    Unavailable,
    Ready,
}

/// What one isolated Codex probe learned about audio dictation and text cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub models: Vec<ModelInfo>,
    pub audio: Status,
    pub text: Status,
    pub account: Option<String>,
}

/// Where the local Codex CLI lives and how to run or update it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// Executable for `app-server`, `login`, `logout`, and `--version`.
    /// On Windows npm installs this prefers the vendored native binary so
    /// cancellation stops Codex directly without leaving cmd/node running.
    pub runtime: PathBuf,
    /// Executable for `codex update`. On Windows npm installs this is
    /// `codex.cmd` so its wrapper sets `CODEX_MANAGED_BY_NPM` (or bun/pnpm)
    /// and updates the package-manager install in place.
    pub updater: PathBuf,
    /// Whether this installation is managed by npm/bun/pnpm rather than the
    /// standalone installer.
    pub npm_managed: bool,
}

pub fn discover() -> Option<Discovered> {
    if let Some(custom) = resolve_custom_program("CODEX_PROGRAM") {
        return custom.map(|path| {
            let npm_managed = looks_npm_managed(&path);
            Discovered {
                runtime: path.clone(),
                updater: path,
                npm_managed,
            }
        });
    }
    let mut extra = Vec::new();
    if let Some(dir) = std::env::var_os("CODEX_INSTALL_DIR").filter(|v| !v.is_empty()) {
        extra.push(PathBuf::from(dir));
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let local = PathBuf::from(local);
        // Official Windows installer (`chatgpt.com/codex/install.ps1`) default.
        extra.push(
            local
                .join("Programs")
                .join("OpenAI")
                .join("Codex")
                .join("bin"),
        );
        extra.push(local.join("pnpm"));
    }
    if let Some(home) = dirs::home_dir() {
        extra.push(home.join(".local").join("bin"));
        extra.push(home.join(".codex").join("bin"));
        extra.push(home.join(".bun").join("bin"));
        extra.push(home.join(".volta").join("bin"));
        extra.push(home.join(".cargo").join("bin"));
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
    discover_in_dirs(&search_dirs(extra))
}

fn discover_in_dirs(dirs: &[PathBuf]) -> Option<Discovered> {
    for dir in dirs.iter().filter(|dir| dir.is_absolute()) {
        #[cfg(windows)]
        {
            let native = dir.join("codex.exe");
            if native.is_file() {
                return Some(Discovered {
                    runtime: native.clone(),
                    updater: native,
                    npm_managed: false,
                });
            }
            let vendored = vendored_windows_binary(dir);
            let shim = ["codex.cmd", "codex.bat"]
                .iter()
                .map(|name| dir.join(name))
                .find(|path| path.is_file());
            match (vendored, shim) {
                (Some(runtime), Some(updater)) => {
                    return Some(Discovered {
                        runtime,
                        updater,
                        npm_managed: true,
                    });
                }
                (None, Some(shim)) => {
                    return Some(Discovered {
                        runtime: shim.clone(),
                        updater: shim,
                        npm_managed: true,
                    });
                }
                (Some(runtime), None) => {
                    return Some(Discovered {
                        runtime: runtime.clone(),
                        updater: runtime,
                        npm_managed: true,
                    });
                }
                (None, None) => {}
            }
        }
        #[cfg(not(windows))]
        {
            let binary = dir.join("codex");
            if is_executable_file(&binary) {
                let npm_managed = looks_npm_managed(&binary);
                return Some(Discovered {
                    runtime: binary.clone(),
                    updater: binary,
                    npm_managed,
                });
            }
        }
    }
    None
}

#[cfg(windows)]
fn vendored_windows_binary(dir: &Path) -> Option<PathBuf> {
    let (package, target) = if cfg!(target_arch = "aarch64") {
        ("codex-win32-arm64", "aarch64-pc-windows-msvc")
    } else {
        ("codex-win32-x64", "x86_64-pc-windows-msvc")
    };
    for base in [
        "node_modules/@openai/codex/node_modules/@openai",
        "node_modules/@openai",
    ] {
        for bin in ["bin", "codex"] {
            let path = dir
                .join(base)
                .join(package)
                .join("vendor")
                .join(target)
                .join(bin)
                .join("codex.exe");
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn looks_npm_managed(path: &Path) -> bool {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let has_node_modules = resolved.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|part| part.eq_ignore_ascii_case("node_modules"))
    });
    let is_script = resolved
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("cmd")
                || ext.eq_ignore_ascii_case("bat")
                || ext.eq_ignore_ascii_case("js")
                || ext.eq_ignore_ascii_case("mjs")
                || ext.eq_ignore_ascii_case("cjs")
        });
    has_node_modules || is_script
}

pub fn program() -> Option<PathBuf> {
    discover().map(|found| found.runtime)
}

/// Whether ServeMate's isolated Codex profile holds a sign-in file.
/// Never opens, reads, or exposes its contents.
pub fn has_sign_in(home: &Home) -> bool {
    home.file("codex/auth.json").exists()
}

fn failed() -> ServerError {
    ServerError::upstream("Codex could not complete the request")
}

pub(crate) fn timed_out() -> ServerError {
    ServerError::new(Problem::Timeout, "Codex did not finish in time")
}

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

fn command(program: &Path, home: &Home) -> Result<Command> {
    let folder = home.file("codex");
    let work = folder.join("workspace");
    std::fs::create_dir_all(&work)
        .and_then(|()| keep_private(&folder))
        .map_err(|_| failed())?;
    let mut cmd = Command::new(program);
    cmd.current_dir(work)
        .env("CODEX_HOME", folder)
        .args([
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "-c",
            "forced_login_method=\"chatgpt\"",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in [
        "OPENAI_API_KEY",
        "CODEX_API_KEY",
        "CODEX_ACCESS_TOKEN",
        "OPENAI_BASE_URL",
        "CODEX_THREAD_ID",
        "CODEX_CONFIG",
        "CODEX_CONFIG_PATH",
    ] {
        cmd.env_remove(key);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    Ok(cmd)
}

pub async fn probe_account(home: &Home, action: Option<bool>) -> Result<Probe> {
    let Some(program) = program() else {
        return Ok(Probe {
            models: vec![],
            audio: Status::NotInstalled,
            text: Status::NotInstalled,
            account: None,
        });
    };
    if let Some(login) = action {
        let mut cmd = command(&program, home)?;
        cmd.arg(if login { "login" } else { "logout" });
        let status = timeout(
            Duration::from_secs(if login { 180 } else { 10 }),
            cmd.status(),
        )
        .await
        .map_err(|_| timed_out())?
        .map_err(|_| failed())?;
        if !status.success() {
            return Err(failed());
        }
        if !login {
            return Ok(Probe {
                models: vec![],
                audio: Status::NotSignedIn,
                text: Status::NotSignedIn,
                account: None,
            });
        }
    }
    // The auth file belongs to Codex. Never read or return its contents.
    if !has_sign_in(home) {
        return Ok(Probe {
            models: vec![],
            audio: Status::NotSignedIn,
            text: Status::NotSignedIn,
            account: None,
        });
    }
    timeout(Duration::from_secs(12), async {
        Harness::start(command(&program, home)?)
            .await?
            .probe()
            .await
    })
    .await
    .map_err(|_| timed_out())?
}

pub async fn account(home: &Home, action: Option<bool>) -> Result<Status> {
    Ok(probe_account(home, action).await?.audio)
}

pub async fn dictate(home: &Home, recording: Recording) -> Result<GeneratedText> {
    let program =
        program().ok_or_else(|| ServerError::new(Problem::NotInstalled, "Install Codex first"))?;
    if !has_sign_in(home) {
        return Err(ServerError::new(
            Problem::NotSignedIn,
            "Sign in to ChatGPT through Codex",
        ));
    }
    timeout(Duration::from_secs(60), async {
        let mut harness = Harness::start(command(&program, home)?).await?;
        match harness.probe().await?.audio {
            Status::Ready => harness.transcribe(recording).await,
            Status::NotSignedIn => Err(ServerError::new(
                Problem::NotSignedIn,
                "Sign in to ChatGPT through Codex",
            )),
            _ => Err(ServerError::new(
                Problem::UnknownModel,
                "GPT-6.3 Astra audio is unavailable",
            )),
        }
    })
    .await
    .map_err(|_| timed_out())?
}

/// A single-use process. No thread, instructions or input until cleanup.
pub(crate) struct Cleaner(Harness, Vec<ModelInfo>);

impl Cleaner {
    pub(crate) fn models(&self) -> &[ModelInfo] {
        &self.1
    }

    pub(crate) fn alive(&mut self) -> bool {
        self.0
            ._child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }

    /// Runs one request; with `form` its reply is the `result` form.
    pub(crate) async fn clean(
        mut self,
        instructions: &str,
        input: &str,
        model: &str,
        effort: Effort,
        fast: bool,
        form: bool,
    ) -> Result<GeneratedText> {
        let Some(offered) = self
            .1
            .iter()
            .find(|one| one.id == model && one.efforts.contains(&effort))
        else {
            return Err(ServerError::new(
                Problem::UnknownModel,
                "Codex does not offer that model and effort",
            ));
        };
        // Fast only where this process's Codex offers it.
        let fast = fast && offered.fast;
        self.0
            .complete_with(instructions, input, model, effort, fast, form)
            .await
    }
}

pub(crate) async fn prepare_cleanup(home: &Home) -> Result<Cleaner> {
    let program =
        program().ok_or_else(|| ServerError::new(Problem::NotInstalled, "Install Codex first"))?;
    if !has_sign_in(home) {
        return Err(ServerError::new(
            Problem::NotSignedIn,
            "Sign in to ChatGPT through Codex",
        ));
    }
    let mut harness = Harness::start(command(&program, home)?).await?;
    let probe = harness.probe().await?;
    match probe.text {
        Status::Ready => Ok(Cleaner(harness, probe.models)),
        Status::NotSignedIn => Err(ServerError::new(
            Problem::NotSignedIn,
            "Sign in to ChatGPT through Codex",
        )),
        _ => Err(ServerError::new(
            Problem::UnknownModel,
            "GPT-6.3 Astra is unavailable",
        )),
    }
}

struct Harness<R = ChildStdout, W = ChildStdin> {
    _child: Option<Child>,
    stdin: W,
    messages: Lines<BufReader<R>>,
}

impl Harness<ChildStdout, ChildStdin> {
    async fn start(mut cmd: Command) -> Result<Self> {
        cmd.args(["app-server", "--stdio"]);
        for setting in [
            "model_provider=\"openai\"",
            "history.persistence=\"none\"",
            "web_search=\"disabled\"",
            "features.apps=false",
            "features.shell_tool=false",
            "features.shell_snapshot=false",
            "features.hooks=false",
            "features.plugins=false",
            "features.multi_agent=false",
            "features.skip_host_skill_discovery=true",
            "features.memories=false",
            "project_doc_max_bytes=0",
        ] {
            cmd.args(["-c", setting]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| failed())?;
        let stdin = child.stdin.take().ok_or_else(failed)?;
        let stdout = child.stdout.take().ok_or_else(failed)?;
        Self::handshake(Some(child), stdout, stdin).await
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Harness<R, W> {
    async fn handshake(child: Option<Child>, reader: R, writer: W) -> Result<Self> {
        let messages = BufReader::new(reader).lines();
        let mut session = Self {
            _child: child,
            stdin: writer,
            messages,
        };
        let client = json!({
            "clientInfo": {
                "name": "servemate", "title": "ServeMate", "version": env!("CARGO_PKG_VERSION")
            },
            "capabilities": {"experimentalApi": true}
        });
        session.call(1, "initialize", client).await?;
        session.send(json!({"method":"initialized"})).await?;
        Ok(session)
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message).map_err(|_| failed())?;
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await.map_err(|_| failed())?;
        self.stdin.flush().await.map_err(|_| failed())
    }

    async fn receive(&mut self) -> Result<Value> {
        let line = self
            .messages
            .next_line()
            .await
            .map_err(|_| failed())?
            .ok_or_else(failed)?;
        let message: Value = serde_json::from_str(&line).map_err(|_| failed())?;
        // No tool, permission, or account requests are accepted from an agent.
        if message.get("method").is_some() && message.get("id").is_some() {
            return Err(failed());
        }
        Ok(message)
    }

    async fn call(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut message = self.receive().await?;
            if message["id"] == id {
                return message
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or_else(|| rpc_error(message.get("error")));
            }
        }
    }

    async fn probe(&mut self) -> Result<Probe> {
        let account = self
            .call(2, "account/read", json!({"refreshToken":false}))
            .await?;
        if account["account"]["type"] != "chatgpt" {
            return Ok(Probe {
                models: vec![],
                audio: Status::NotSignedIn,
                text: Status::NotSignedIn,
                account: None,
            });
        }
        let email = extract_account(&account);
        let models = self.call(3, "model/list", json!({"limit":100})).await?;
        Ok(Probe {
            models: text_models(&models),
            audio: if supports_audio(&models) {
                Status::Ready
            } else {
                Status::Unavailable
            },
            text: if supports_text(&models) {
                Status::Ready
            } else {
                Status::Unavailable
            },
            account: email,
        })
    }

    async fn start_thread(
        &mut self,
        instructions: &str,
        model: &str,
        fast: bool,
    ) -> Result<String> {
        let mut params = json!({
            "ephemeral": true,
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "model": model,
            "baseInstructions": instructions,
        });
        // Left out, the thread runs at normal speed.
        if fast {
            params["serviceTier"] = FAST_TIER.into();
        }
        let thread = self.call(4, "thread/start", params).await?;
        if thread["model"] != model || thread["modelProvider"] != "openai" {
            return Err(failed());
        }
        thread["thread"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(failed)
    }

    async fn run_turn<F>(
        &mut self,
        thread_id: &str,
        params: Value,
        mut parse: F,
    ) -> Result<GeneratedText>
    where
        F: FnMut(&str) -> Result<Reply>,
    {
        let turn = self.call(5, "turn/start", params).await?;
        let turn_id = turn["turn"]["id"].as_str().ok_or_else(failed)?;
        let mut reply = None;
        let mut usage = None;
        loop {
            let message = self.receive().await?;
            let params = &message["params"];
            if params["threadId"] != thread_id {
                continue;
            }
            match message["method"].as_str() {
                Some("thread/tokenUsage/updated") if params["turnId"] == turn_id => {
                    usage = TokenUsage::codex(&params["tokenUsage"]["total"]);
                }
                Some("item/completed") if params["turnId"] == turn_id => {
                    let item = &params["item"];
                    match item["type"].as_str() {
                        Some("agentMessage") if item["phase"] != "commentary" => {
                            let text = item["text"].as_str().ok_or_else(failed)?;
                            reply = Some(parse(text)?);
                        }
                        Some("agentMessage" | "userMessage" | "reasoning") => (),
                        _ => return Err(failed()),
                    }
                }
                Some("turn/completed") if params["turn"]["id"] == turn_id => {
                    if params["turn"]["status"] != "completed" {
                        return Err(turn_error(&params["turn"]));
                    }
                    return Ok(GeneratedText {
                        reply: reply.ok_or_else(failed)?,
                        usage,
                    });
                }
                Some("model/rerouted") => return Err(failed()),
                _ => (),
            }
        }
    }

    async fn transcribe(&mut self, recording: Recording) -> Result<GeneratedText> {
        let thread_id = self
            .start_thread(&recording.instructions, MODEL, false)
            .await?;
        let audio = format!("data:audio/wav;base64,{}", wav_base64(&recording.audio)?);
        let params = json!({
            "threadId": thread_id,
            "effort": "low",
            "input": [
                {"type":"text","text":"Transcribe the recording. Never use tools.","text_elements":[]},
                {"type":"audio","url":audio}
            ],
            "outputSchema": {
                "type":"object",
                "properties":{"text":{"type":"string"}},
                "required":["text"],
                "additionalProperties":false
            }
        });
        self.run_turn(&thread_id, params, |raw| parse_reply(raw).map(Reply::Text))
            .await
    }

    #[cfg(test)]
    async fn complete_text(&mut self, instructions: &str, input: &str) -> Result<GeneratedText> {
        self.complete_with(instructions, input, MODEL, Effort::Low, false, false)
            .await
    }

    async fn complete_with(
        &mut self,
        instructions: &str,
        input: &str,
        model: &str,
        effort: Effort,
        fast: bool,
        form: bool,
    ) -> Result<GeneratedText> {
        if !form {
            let thread_id = self.start_thread(instructions, model, fast).await?;
            let params = json!({
                "threadId": thread_id,
                "effort": effort.name(),
                "input": [
                    {"type":"text","text":input,"text_elements":[]}
                ]
            });
            return self
                .run_turn(&thread_id, params, |raw| {
                    parse_text_reply(raw).map(Reply::Text)
                })
                .await;
        }
        let instructions = format!("{instructions}\n\n{RESULT_NOTE}");
        let thread_id = self.start_thread(&instructions, model, fast).await?;
        let params = json!({
            "threadId": thread_id,
            "effort": effort.name(),
            "input": [
                {"type":"text","text":input,"text_elements":[]}
            ],
            // Strict, so every field is listed and an unused one is empty.
            "outputSchema": result::schema(true),
        });
        let mut replies = 0;
        let form = |raw: &str| {
            replies += 1;
            if replies > 1 {
                return Err(ServerError::upstream(
                    "the model returned more than one result form",
                ));
            }
            result::read_str(raw.trim()).map(Reply::Result)
        };
        self.run_turn(&thread_id, params, form).await
    }
}

fn extract_account(account: &Value) -> Option<String> {
    account["account"]["email"]
        .as_str()
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .map(str::to_owned)
}

fn supports_audio(models: &Value) -> bool {
    models["data"].as_array().is_some_and(|list| {
        list.iter().any(|model| {
            model["model"] == MODEL
                && model["inputModalities"]
                    .as_array()
                    .is_some_and(|types| types.iter().any(|t| t == "audio"))
        })
    })
}

fn supports_text(models: &Value) -> bool {
    !text_models(models).is_empty()
}

fn text_models(models: &Value) -> Vec<ModelInfo> {
    models["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["model"].as_str()?;
            if id.is_empty()
                || m["hidden"] == true
                || m["inputModalities"]
                    .as_array()
                    .is_some_and(|types| !types.iter().any(|t| t == "text"))
            {
                return None;
            }
            let efforts = match m["supportedReasoningEfforts"].as_array() {
                None => vec![Effort::Low],
                Some(options) => options
                    .iter()
                    .filter_map(|e| {
                        serde_json::from_value(e.get("reasoningEffort").unwrap_or(e).clone()).ok()
                    })
                    .filter(|e| !matches!(e, Effort::Off | Effort::Minimal))
                    .collect(),
            };
            if efforts.is_empty() {
                return None;
            }
            Some(ModelInfo {
                id: id.into(),
                name: m["displayName"]
                    .as_str()
                    .unwrap_or(if id == MODEL { MODEL_NAME } else { id })
                    .into(),
                fast: m["serviceTiers"]
                    .as_array()
                    .is_some_and(|tiers| tiers.iter().any(|tier| tier["id"] == FAST_TIER)),
                efforts,
            })
        })
        .collect()
}

fn parse_reply(raw: &str) -> Result<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Output {
        text: String,
    }
    let output: Output = serde_json::from_str(raw).map_err(|_| failed())?;
    Ok(output.text.trim().to_owned())
}

fn parse_text_reply(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::upstream("Codex answered nothing"));
    }
    Ok(trimmed.to_owned())
}

fn turn_error(turn: &Value) -> ServerError {
    match turn["error"]["codexErrorInfo"].as_str() {
        Some("unauthorized") => {
            ServerError::new(Problem::NotSignedIn, "Sign in to ChatGPT through Codex")
        }
        Some("usageLimitExceeded" | "rateLimitExceeded" | "sessionBudgetExceeded") => {
            ServerError::new(Problem::UsageLimit, "Codex usage limit reached")
        }
        Some("modelNotFound") => {
            ServerError::new(Problem::UnknownModel, "GPT-6.3 Astra is unavailable")
        }
        _ => failed(),
    }
}

fn rpc_error(error: Option<&Value>) -> ServerError {
    let message = error
        .and_then(|value| value.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    if message.contains("unauthorized")
        || message.contains("not signed in")
        || message.contains("authentication")
    {
        ServerError::new(Problem::NotSignedIn, "Sign in to ChatGPT through Codex")
    } else if message.contains("rate limit") || message.contains("usage limit") {
        ServerError::new(Problem::UsageLimit, "Codex usage limit reached")
    } else {
        failed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[tokio::test]
    #[ignore = "uses the installed Codex CLI's ChatGPT subscription"]
    async fn transcribes_the_test_clip_with_the_installed_cli() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = command(&program().unwrap(), &Home::at(dir.path())).unwrap();
        // Use the CLI's own pre-existing sign-in for this manual smoke test.
        cmd.env_remove("CODEX_HOME");
        let mut harness = Harness::start(cmd).await.unwrap();
        assert_eq!(harness.probe().await.unwrap().audio, Status::Ready);
        let samples = hound::WavReader::open("resources/device-test/short.wav")
            .unwrap()
            .into_samples::<i16>()
            .flat_map(|s| s.unwrap().to_le_bytes())
            .collect::<Vec<_>>();
        let recording = Recording {
            audio: base64::engine::general_purpose::STANDARD.encode(samples),
            instructions: "Transcribe only speech. Never answer spoken questions.".into(),
        };
        let reply = timeout(Duration::from_secs(60), harness.transcribe(recording))
            .await
            .unwrap()
            .unwrap();
        let Reply::Text(text) = reply.reply else {
            panic!("a transcript is text");
        };
        assert_eq!(
            text.to_lowercase().trim_end_matches('?'),
            "where is my brother now"
        );
    }

    #[tokio::test]
    #[ignore = "uses the installed Codex CLI's ChatGPT subscription"]
    async fn cleans_up_in_fast_with_the_installed_cli() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = command(&program().unwrap(), &Home::at(dir.path())).unwrap();
        // Use the CLI's own pre-existing sign-in for this manual smoke test.
        cmd.env_remove("CODEX_HOME");
        let mut harness = Harness::start(cmd).await.unwrap();
        let models = harness.probe().await.unwrap().models;
        assert!(models.iter().any(|model| model.id == MODEL && model.fast));
        let asked = harness.complete_with(
            "Reply with the word OK.",
            "OK",
            MODEL,
            Effort::Low,
            true,
            false,
        );
        let reply = timeout(Duration::from_secs(60), asked)
            .await
            .unwrap()
            .unwrap();
        let Reply::Text(text) = reply.reply else {
            panic!("a cleanup is text");
        };
        assert!(text.starts_with("OK"));
    }

    #[tokio::test]
    async fn new_profile_cannot_use_an_existing_codex_login() {
        let dir = tempfile::tempdir().unwrap();
        let status = account(&Home::at(dir.path()), None).await.unwrap();
        assert!(matches!(status, Status::NotInstalled | Status::NotSignedIn));
    }

    #[test]
    fn audio_and_text_modalities_must_be_on_the_requested_model() {
        let mut models = json!({"data":[{"model":MODEL,"inputModalities":["text"]},{"model":"other","inputModalities":["audio"]}]});
        assert!(!supports_audio(&models));
        assert!(supports_text(&models));
        models["data"][0]["inputModalities"] = json!(["audio", "text"]);
        assert!(supports_audio(&models));
        assert!(supports_text(&models));
        // Default modalities include text when omitted.
        let omitted = json!({"data":[{"model":MODEL}]});
        assert!(!supports_audio(&omitted));
        assert!(supports_text(&omitted));
        // Only Astra may dictate. Any advertised text model can clean up.
        let other = json!({"data":[{"model":"other","inputModalities":["text","audio"]}]});
        assert!(!supports_audio(&other));
        assert!(supports_text(&other));
        assert_eq!(text_models(&other)[0].id, "other");
    }

    #[test]
    fn text_models_keep_the_advertised_efforts() {
        let list = json!({"data":[
            {"model":"other","inputModalities":["text"],"supportedReasoningEfforts":[{"reasoningEffort":"minimal"},{"reasoningEffort":"low"},{"reasoningEffort":"ultra"}]},
            {"model":"hidden","hidden":true},{"model":"speech","inputModalities":["audio"]}
        ]});
        let models = text_models(&list);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].efforts, vec![Effort::Low, Effort::Ultra]);
        assert!(!supports_audio(&list));
    }

    #[test]
    fn a_model_offers_fast_when_codex_lists_the_fast_tier_for_it() {
        let list = json!({"data":[
            {"model":"quick","serviceTiers":[{"id":"priority","name":"Fast","description":"2x speed"}]},
            {"model":"flexible","serviceTiers":[{"id":"flex","name":"Flex","description":"Slower"}]},
            {"model":"plain"}
        ]});
        let fast: Vec<_> = text_models(&list)
            .into_iter()
            .map(|model| (model.id, model.fast))
            .collect();
        assert_eq!(
            fast,
            [
                ("quick".to_string(), true),
                ("flexible".to_string(), false),
                ("plain".to_string(), false)
            ]
        );
    }

    #[test]
    fn only_a_complete_text_object_can_be_inserted() {
        assert_eq!(parse_reply(r#"{"text":" Hi! "}"#).unwrap(), "Hi!");
        assert!(parse_reply("Here is the transcript").is_err());
        assert!(parse_reply(r#"{"text":"a","other":"b"}"#).is_err());
        assert!(parse_reply(r#"{"text":"partial"#).is_err());
    }

    #[test]
    fn text_cleanup_reply_keeps_cleaned_tags_and_rejects_blank() {
        assert_eq!(
            parse_text_reply("  <cleaned>Can you send it by three?</cleaned> \n").unwrap(),
            "<cleaned>Can you send it by three?</cleaned>"
        );
        assert!(parse_text_reply("   \n\t ").is_err());
    }

    async fn mock_harness<F, Fut>(
        server_fn: F,
    ) -> (
        Harness<tokio::io::DuplexStream, tokio::io::DuplexStream>,
        tokio::task::JoinHandle<()>,
    )
    where
        F: FnOnce(Lines<BufReader<tokio::io::DuplexStream>>, tokio::io::DuplexStream) -> Fut
            + Send
            + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let (client_read, server_write) = tokio::io::duplex(8192);
        let (server_read, client_write) = tokio::io::duplex(8192);
        let handle = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            let mut writer = server_write;
            // Handshake: initialize -> result, then initialized notification.
            let init: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(init["method"], "initialize");
            let reply = json!({"id": init["id"], "result": {"userAgent": "codex-test"}});
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            let initialized: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(initialized["method"], "initialized");
            server_fn(lines, writer).await;
        });
        let harness = Harness::handshake(None, client_read, client_write)
            .await
            .unwrap();
        (harness, handle)
    }

    #[tokio::test]
    async fn complete_text_honors_instructions_and_input_on_astra_low_ephemeral() {
        let (mut harness, server) = mock_harness(|mut lines, mut writer| async move {
            let start: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(start["method"], "thread/start");
            assert_eq!(start["params"]["ephemeral"], true);
            assert_eq!(start["params"]["approvalPolicy"], "never");
            assert_eq!(start["params"]["sandbox"], "read-only");
            assert_eq!(start["params"]["model"], MODEL);
            assert_eq!(start["params"]["baseInstructions"], "Clean into <cleaned> tags.");
            // Normal speed unless Fast is asked for.
            assert!(start["params"].get("serviceTier").is_none());
            let thread_res = json!({
                "id": start["id"],
                "result": {"thread": {"id": "th_1"}, "model": MODEL, "modelProvider": "openai"}
            });
            writer.write_all(format!("{thread_res}\n").as_bytes()).await.unwrap();

            let turn: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(turn["method"], "turn/start");
            assert_eq!(turn["params"]["threadId"], "th_1");
            assert_eq!(turn["params"]["effort"], "low");
            assert!(turn["params"].get("outputSchema").is_none());
            assert_eq!(
                turn["params"]["input"],
                json!([{"type": "text", "text": "<dictation>\nuh hi\n</dictation>", "text_elements": []}])
            );
            let turn_res = json!({"id": turn["id"], "result": {"turn": {"id": "tu_1"}}});
            writer.write_all(format!("{turn_res}\n").as_bytes()).await.unwrap();

            // Commentary message is ignored; final answer is returned.
            for note in [
                json!({"method":"item/completed","params":{"threadId":"th_1","turnId":"tu_1","item":{"type":"agentMessage","phase":"commentary","text":"thinking..."}}}),
                json!({"method":"item/completed","params":{"threadId":"th_1","turnId":"tu_1","item":{"type":"agentMessage","phase":"final_answer","text":"<cleaned>Hi.</cleaned>"}}}),
                json!({"method":"thread/tokenUsage/updated","params":{"threadId":"th_1","turnId":"tu_1","tokenUsage":{"total":{"inputTokens":100,"cachedInputTokens":40,"outputTokens":20}}}}),
                json!({"method":"thread/tokenUsage/updated","params":{"threadId":"th_1","turnId":"other","tokenUsage":{"total":{"inputTokens":999,"outputTokens":999}}}}),
                json!({"method":"turn/completed","params":{"threadId":"th_1","turn":{"id":"tu_1","status":"completed"}}}),
            ] {
                writer.write_all(format!("{note}\n").as_bytes()).await.unwrap();
            }
        }).await;

        let out = harness
            .complete_text(
                "Clean into <cleaned> tags.",
                "<dictation>\nuh hi\n</dictation>",
            )
            .await
            .unwrap();
        assert_eq!(out.reply, Reply::Text("<cleaned>Hi.</cleaned>".into()));
        assert_eq!(
            serde_json::to_value(out).unwrap()["usage"],
            json!({"input_tokens":100,"cached_input_tokens":40,"output_tokens":20})
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn complete_text_rejects_tool_items_server_requests_and_model_reroute() {
        // Rejects non-message tool item.
        let (mut harness, server) = mock_harness(|mut lines, mut writer| async move {
            let start: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let thread_res = json!({"id": start["id"], "result": {"thread": {"id": "th_1"}, "model": MODEL, "modelProvider": "openai"}});
            writer.write_all(format!("{thread_res}\n").as_bytes()).await.unwrap();
            let turn: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let turn_res = json!({"id": turn["id"], "result": {"turn": {"id": "tu_1"}}});
            writer.write_all(format!("{turn_res}\n").as_bytes()).await.unwrap();
            let tool = json!({"method":"item/completed","params":{"threadId":"th_1","turnId":"tu_1","item":{"type":"commandExecution","command":"whoami"}}});
            writer.write_all(format!("{tool}\n").as_bytes()).await.unwrap();
        }).await;
        assert_eq!(
            harness
                .complete_text("Clean.", "hi")
                .await
                .unwrap_err()
                .problem,
            Problem::Upstream
        );
        server.await.unwrap();

        // Rejects server-initiated JSON-RPC request.
        let (mut harness, server) = mock_harness(|mut lines, mut writer| async move {
            let start: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let thread_res = json!({"id": start["id"], "result": {"thread": {"id": "th_1"}, "model": MODEL, "modelProvider": "openai"}});
            writer.write_all(format!("{thread_res}\n").as_bytes()).await.unwrap();
            let turn: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let turn_res = json!({"id": turn["id"], "result": {"turn": {"id": "tu_1"}}});
            writer.write_all(format!("{turn_res}\n").as_bytes()).await.unwrap();
            let req = json!({"id": 99, "method": "item/commandExecution/requestApproval", "params": {}});
            writer.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        }).await;
        assert_eq!(
            harness
                .complete_text("Clean.", "hi")
                .await
                .unwrap_err()
                .problem,
            Problem::Upstream
        );
        server.await.unwrap();

        // Rejects model/rerouted notification.
        let (mut harness, server) = mock_harness(|mut lines, mut writer| async move {
            let start: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let thread_res = json!({"id": start["id"], "result": {"thread": {"id": "th_1"}, "model": MODEL, "modelProvider": "openai"}});
            writer.write_all(format!("{thread_res}\n").as_bytes()).await.unwrap();
            let turn: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let turn_res = json!({"id": turn["id"], "result": {"turn": {"id": "tu_1"}}});
            writer.write_all(format!("{turn_res}\n").as_bytes()).await.unwrap();
            let rerouted = json!({"method":"model/rerouted","params":{"threadId":"th_1","toModel":"other"}});
            writer.write_all(format!("{rerouted}\n").as_bytes()).await.unwrap();
        }).await;
        assert_eq!(
            harness
                .complete_text("Clean.", "hi")
                .await
                .unwrap_err()
                .problem,
            Problem::Upstream
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn probe_separates_audio_and_text_availability_and_reads_email() {
        let (mut harness, server) = mock_harness(|mut lines, mut writer| async move {
            let acct: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(acct["method"], "account/read");
            let acct_res = json!({"id": acct["id"], "result": {"account": {"type": "chatgpt", "email": "user@example.com"}}});
            writer.write_all(format!("{acct_res}\n").as_bytes()).await.unwrap();
            let models: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(models["method"], "model/list");
            let models_res = json!({"id": models["id"], "result": {"data": [{"model": MODEL, "inputModalities": ["text"]}]}});
            writer.write_all(format!("{models_res}\n").as_bytes()).await.unwrap();
        }).await;
        let probe = harness.probe().await.unwrap();
        assert_eq!(probe.audio, Status::Unavailable);
        assert_eq!(probe.text, Status::Ready);
        assert_eq!(probe.account.as_deref(), Some("user@example.com"));
        server.await.unwrap();
    }

    #[test]
    fn turn_error_maps_codex_error_info() {
        assert_eq!(
            turn_error(&json!({"error":{"codexErrorInfo":"unauthorized"}})).problem,
            Problem::NotSignedIn
        );
        assert_eq!(
            turn_error(&json!({"error":{"codexErrorInfo":"usageLimitExceeded"}})).problem,
            Problem::UsageLimit
        );
        assert_eq!(
            turn_error(&json!({"error":{"codexErrorInfo":"modelNotFound"}})).problem,
            Problem::UnknownModel
        );
        assert_eq!(turn_error(&json!({})).problem, Problem::Upstream);
    }

    #[cfg(windows)]
    #[test]
    fn discovers_windows_npm_runtime_and_cmd_updater() {
        let dir = tempfile::tempdir().unwrap();
        let npm = dir.path().join("npm");
        let (package, target) = if cfg!(target_arch = "aarch64") {
            ("codex-win32-arm64", "aarch64-pc-windows-msvc")
        } else {
            ("codex-win32-x64", "x86_64-pc-windows-msvc")
        };
        let vendored = npm
            .join("node_modules/@openai/codex/node_modules/@openai")
            .join(package)
            .join("vendor")
            .join(target)
            .join("bin")
            .join("codex.exe");
        std::fs::create_dir_all(vendored.parent().unwrap()).unwrap();
        std::fs::write(&vendored, "").unwrap();
        let cmd = npm.join("codex.cmd");
        std::fs::write(&cmd, "").unwrap();

        let found = discover_in_dirs(&[npm]).unwrap();
        assert_eq!(found.runtime, vendored);
        assert_eq!(found.updater, cmd);
        assert!(found.npm_managed);
    }

    #[cfg(windows)]
    #[test]
    fn discovers_windows_native_codex_before_npm_shim() {
        let dir = tempfile::tempdir().unwrap();
        let native_dir = dir.path().join("native");
        let npm_dir = dir.path().join("npm");
        std::fs::create_dir_all(&native_dir).unwrap();
        std::fs::create_dir_all(&npm_dir).unwrap();
        let native = native_dir.join("codex.exe");
        std::fs::write(&native, "").unwrap();
        std::fs::write(npm_dir.join("codex.cmd"), "").unwrap();

        let found = discover_in_dirs(&[native_dir, npm_dir]).unwrap();
        assert_eq!(found.runtime, native);
        assert_eq!(found.updater, native);
        assert!(!found.npm_managed);
    }

    /// Runs one result request against a mock Codex that checks how the
    /// form was asked for and then sends `items` as the turn's messages.
    async fn form_turn(items: Vec<Value>) -> Result<GeneratedText> {
        let (mut harness, server) = mock_harness(|mut lines, mut writer| async move {
            let start: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(start["params"]["ephemeral"], true);
            assert_eq!(start["params"]["sandbox"], "read-only");
            assert_eq!(start["params"]["approvalPolicy"], "never");
            assert_eq!(
                start["params"]["baseInstructions"],
                format!("Write.\n\n{RESULT_NOTE}")
            );
            assert!(start["params"].get("dynamicTools").is_none());
            assert_eq!(start["params"]["serviceTier"], "priority");
            let thread_res = json!({"id": start["id"], "result": {"thread": {"id": "th_1"}, "model": MODEL, "modelProvider": "openai"}});
            writer.write_all(format!("{thread_res}\n").as_bytes()).await.unwrap();
            let turn: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(turn["params"]["outputSchema"], result::schema(true));
            assert_eq!(
                turn["params"]["input"],
                json!([{"type": "text", "text": "Say hi", "text_elements": []}])
            );
            let turn_res = json!({"id": turn["id"], "result": {"turn": {"id": "tu_1"}}});
            writer.write_all(format!("{turn_res}\n").as_bytes()).await.unwrap();
            for item in items {
                let note = json!({"method":"item/completed","params":{"threadId":"th_1","turnId":"tu_1","item":item}});
                writer.write_all(format!("{note}\n").as_bytes()).await.unwrap();
            }
            let done = json!({"method":"turn/completed","params":{"threadId":"th_1","turn":{"id":"tu_1","status":"completed"}}});
            writer.write_all(format!("{done}\n").as_bytes()).await.unwrap();
        })
        .await;
        let out = harness
            .complete_with("Write.", "Say hi", MODEL, Effort::Low, true, true)
            .await;
        server.await.unwrap();
        out
    }

    #[tokio::test]
    async fn a_result_request_reads_the_one_final_form() {
        let message =
            |text: &str| json!({"type":"agentMessage","phase":"final_answer","text":text});
        let note =
            json!({"type":"agentMessage","phase":"commentary","text":"{\"status\":\"write\"}"});
        let form = r#"{"status":"write","text":"Hi there","reason":""}"#;
        let out = form_turn(vec![note, message(form)]).await.unwrap();
        let expected = result::read_str(form).unwrap();
        assert_eq!(out.reply, Reply::Result(expected));

        for items in [
            vec![message("Hi there")],
            vec![message(form), message(form)],
            vec![message(
                r#"{"status":"write","text":"Hi","reason":"","tool":"shell"}"#,
            )],
            vec![message(r#"{"status":"write","text":"Hi""#)],
            vec![json!({"type":"commandExecution","command":"whoami"})],
            vec![],
        ] {
            assert!(form_turn(items).await.is_err());
        }
    }
}
