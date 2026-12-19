//! Installs and updates the local CLI programs that chat providers run
//! (`codex`, `claude`, `agy`), using their makers' official install and update
//! commands on the server's computer. T3 Code manages them the same way.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use tokio::process::Command;

use super::{antigravity, claude_code, codex, Action, Problem, ProviderStatus};
use crate::changes::Changes;

/// How long an installer or updater may take: it downloads the whole program.
const TIMEOUT: Duration = Duration::from_secs(600);
/// How long `<cli> --version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an installed version reading stays cached when the binary on disk
/// has not changed.
const VERSION_LIFETIME: Duration = Duration::from_secs(3600);
/// How long a known latest version stays cached before asking online again.
const LATEST_LIFETIME: Duration = Duration::from_secs(6 * 3600);
/// How long a failed latest-version check rests before retrying.
const LATEST_RETRY: Duration = Duration::from_secs(15 * 60);
/// Network timeouts for latest-version metadata checks.
const LATEST_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const LATEST_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// Bounded wait for `POST /v1/text/check` latest-version refreshes.
const CHECK_LATEST_TIMEOUT: Duration = Duration::from_secs(4);

const CLAUDE_LATEST_URL: &str = "https://downloads.claude.ai/claude-code-releases/latest";
const CODEX_RELEASES_LATEST_URL: &str = "https://releases.openai.com/codex/channels/latest";
const CODEX_NPM_LATEST_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";
const AGY_MANIFEST_BASE_URL: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

const MANAGED_PROVIDERS: [&str; 3] = [codex::ID, claude_code::ID, antigravity::ID];

/// A provider's install or update state, shown both while missing (install)
/// and while installed (in-place update, progress, retry).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Install {
    /// The official command, for a person to run in a terminal instead.
    pub command: &'static str,
    /// Whether the installer or updater runs now.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub installing: bool,
    /// Whether it failed when it last ran.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

/// Discovered executables for one managed CLI provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CliTarget {
    /// Executable used to run the CLI and probe `--version`.
    pub runtime: PathBuf,
    /// Executable used to run `update` in place.
    pub updater: PathBuf,
    /// Whether the installation is npm/bun/pnpm-managed.
    pub npm_managed: bool,
}

/// Whether `provider` is a local CLI provider ServeMate can install and update.
pub fn is_managed(provider: &str) -> bool {
    MANAGED_PROVIDERS.contains(&provider)
}

/// The official install command of `provider`'s program on this computer.
pub fn install_command(provider: &str) -> Option<&'static str> {
    let (windows, posix) = match provider {
        claude_code::ID => (
            "irm https://claude.ai/install.ps1 | iex",
            "curl -fsSL https://claude.ai/install.sh | bash",
        ),
        antigravity::ID => (
            "irm https://antigravity.google/cli/install.ps1 | iex",
            "curl -fsSL https://antigravity.google/cli/install.sh | bash",
        ),
        codex::ID => (
            "irm https://chatgpt.com/codex/install.ps1 | iex",
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        ),
        _ => return None,
    };
    Some(if cfg!(windows) { windows } else { posix })
}

/// The official in-place update command of `provider`'s installed CLI.
pub fn update_command(provider: &str) -> Option<&'static str> {
    match provider {
        claude_code::ID => Some("claude update"),
        antigravity::ID => Some("agy update"),
        codex::ID => Some("codex update"),
        _ => None,
    }
}

/// Discovers the installed CLI target for `provider`, if present.
pub(crate) fn target(provider: &str) -> Option<CliTarget> {
    match provider {
        claude_code::ID => claude_code::program().map(|path| CliTarget {
            runtime: path.clone(),
            updater: path,
            npm_managed: false,
        }),
        antigravity::ID => antigravity::program().map(|path| CliTarget {
            runtime: path.clone(),
            updater: path,
            npm_managed: false,
        }),
        codex::ID => crate::codex::discover().map(|found| CliTarget {
            runtime: found.runtime,
            updater: found.updater,
            npm_managed: found.npm_managed,
        }),
        _ => None,
    }
}

/// Resolves an explicit `SERVEMATE_<env_name>` / `SERVERMATE_<env_name>` override.
/// Returns `None` if unset, `Some(Some(path))` if set and found, and `Some(None)`
/// if explicitly set to a missing executable (preventing fallback to another copy).
pub(crate) fn resolve_custom_program(env_name: &str) -> Option<Option<PathBuf>> {
    let chosen = crate::config::env(env_name)?;
    Some(resolve_custom_value(&chosen, std::env::var_os("PATH")))
}

fn resolve_custom_value(
    chosen: &std::ffi::OsStr,
    path_env: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let candidate = PathBuf::from(chosen);
    if is_executable_file(&candidate) {
        return Some(candidate);
    }
    let text = chosen.to_string_lossy();
    let has_separator = text.contains('/') || text.contains('\\') || candidate.is_absolute();
    if has_separator {
        return None;
    }
    // Bare executable name: search PATH.
    let dirs: Vec<PathBuf> = path_env
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let names = bare_command_names(&text);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    find_in_dirs(&dirs, &refs)
}

fn bare_command_names(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        if Path::new(name).extension().is_some() {
            vec![name.to_string()]
        } else {
            vec![
                format!("{name}.exe"),
                format!("{name}.cmd"),
                format!("{name}.bat"),
            ]
        }
    }
    #[cfg(not(windows))]
    {
        vec![name.to_string()]
    }
}

/// Builds a deduplicated list of absolute directories starting with `PATH`,
/// followed by `extra`.
pub(crate) fn search_dirs(extra: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let from_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    for dir in from_path.into_iter().chain(extra) {
        if dir.is_absolute() && seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Whether `path` points to a regular file that can be executed.
pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Finds the first matching executable name in `dirs` (directory order first,
/// then `names` order within each directory).
pub(crate) fn find_in_dirs(dirs: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    for dir in dirs {
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Extracts the first semantic version (`MAJOR.MINOR.PATCH[-pre][+build]`) from
/// CLI `--version` or release tag output.
pub fn parse_version(raw: &str) -> Option<String> {
    for token in raw.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';' | ':')
        });
        for candidate in [
            cleaned,
            cleaned.strip_prefix("rust-v").unwrap_or(""),
            cleaned.strip_prefix("rust-V").unwrap_or(""),
            cleaned.strip_prefix('v').unwrap_or(""),
            cleaned.strip_prefix('V').unwrap_or(""),
        ] {
            if parse_semver(candidate).is_some() {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
struct SemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
}

fn parse_semver(text: &str) -> Option<SemVer<'_>> {
    if text.is_empty() {
        return None;
    }
    let (without_build, build) = match text.split_once('+') {
        Some((before, after)) => (before, Some(after)),
        None => (text, None),
    };
    if let Some(build) = build {
        if build.is_empty()
            || !build
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(is_semver_ident_byte))
        {
            return None;
        }
    }
    let (core, pre) = match without_build.split_once('-') {
        Some((before, after)) => (before, Some(after)),
        None => (without_build, None),
    };
    if let Some(pre) = pre {
        if pre.is_empty()
            || !pre
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(is_semver_ident_byte))
        {
            return None;
        }
    }
    let mut parts = core.split('.');
    let major = parse_numeric_part(parts.next()?)?;
    let minor = parse_numeric_part(parts.next()?)?;
    let patch = parse_numeric_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

fn parse_numeric_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn is_semver_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

/// Compares two semantic version strings according to SemVer 2.0.0.
pub fn compare_versions(left: &str, right: &str) -> Option<Ordering> {
    let a = parse_semver(left)?;
    let b = parse_semver(right)?;
    let core = (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch));
    if core != Ordering::Equal {
        return Some(core);
    }
    Some(match (a.pre, b.pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(ap), Some(bp)) => compare_prerelease(ap, bp),
    })
}

fn compare_prerelease(left: &str, right: &str) -> Ordering {
    let mut a = left.split('.');
    let mut b = right.split('.');
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ai), Some(bi)) => {
                let ord = match (parse_numeric_part(ai), parse_numeric_part(bi)) {
                    (Some(an), Some(bn)) => an.cmp(&bn),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => ai.cmp(bi),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// The newest usable version, including the one installed. Clients distinguish
/// an up-to-date CLI from an offline check and never suggest a downgrade.
fn latest_version(installed: Option<&str>, latest: Option<&str>) -> Option<String> {
    let installed = installed?;
    let latest = latest?;
    Some(match compare_versions(installed, latest)? {
        Ordering::Less => latest.to_string(),
        _ => installed.to_string(),
    })
}

/// Verifies an in-place update succeeded without disappearing or silently downgrading.
pub fn update_succeeded(
    ran: bool,
    still_installed: bool,
    before: Option<&str>,
    after: Option<&str>,
) -> bool {
    if !ran || !still_installed {
        return false;
    }
    if let (Some(before), Some(after)) = (before, after) {
        if compare_versions(before, after) == Some(Ordering::Greater) {
            log::warn!("CLI update downgraded from {before} to {after}; marking update failed");
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct JobState {
    running: bool,
    failed: bool,
    for_install: bool,
}

pub(super) type FileStamp = (PathBuf, SystemTime, u64);

#[derive(Debug, Clone)]
struct CachedInstalled {
    program: PathBuf,
    stamp: Option<FileStamp>,
    checked_at: Instant,
    version: Option<String>,
}

#[derive(Debug, Clone)]
struct CachedLatest {
    checked_at: Instant,
    version: Option<String>,
    failed: bool,
}

struct Inner {
    jobs: Mutex<HashMap<String, JobState>>,
    installed: Mutex<HashMap<String, CachedInstalled>>,
    latest: Mutex<HashMap<String, CachedLatest>>,
    latest_inflight: Mutex<HashSet<String>>,
    /// Serializes `--version` probes so concurrent status checks share one run.
    version_probe: tokio::sync::Mutex<()>,
    http: reqwest::Client,
    changes: Option<Changes>,
}

/// Tracks running/failed installs and updates and caches installed and latest
/// CLI versions for the managed chat providers.
#[derive(Clone)]
pub struct Installs {
    inner: Arc<Inner>,
}

impl Default for Installs {
    fn default() -> Self {
        Self::with_changes(None)
    }
}

impl Installs {
    pub fn new(changes: Changes) -> Self {
        Self::with_changes(Some(changes))
    }

    fn with_changes(changes: Option<Changes>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(LATEST_CONNECT_TIMEOUT)
            .timeout(LATEST_REQUEST_TIMEOUT)
            .user_agent(format!("ServeMate/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Self {
            inner: Arc::new(Inner {
                jobs: Mutex::new(HashMap::new()),
                installed: Mutex::new(HashMap::new()),
                latest: Mutex::new(HashMap::new()),
                latest_inflight: Mutex::new(HashSet::new()),
                version_probe: tokio::sync::Mutex::new(()),
                http,
                changes,
            }),
        }
    }

    /// Populates `version`, `latest_version`, and `install` on each managed
    /// CLI provider's status, both when missing (install) and when installed
    /// (in-place update, progress, retry). Purely in-memory: spawns nothing.
    pub fn mark(&self, statuses: &mut [ProviderStatus]) {
        let jobs = lock(&self.inner.jobs);
        let installed_versions = lock(&self.inner.installed);
        let latest_versions = lock(&self.inner.latest);
        for status in statuses {
            if !is_managed(status.id) {
                continue;
            }
            let missing = status.action == Some(Action::Install)
                || status.problem == Some(Problem::NotInstalled);
            let job = jobs.get(status.id).copied();
            if missing {
                let Some(command) = install_command(status.id) else {
                    continue;
                };
                status.version = None;
                status.latest_version = None;
                status.install = Some(Install {
                    command,
                    installing: job.is_some_and(|j| j.running),
                    failed: job.is_some_and(|j| !j.running && j.failed && j.for_install),
                });
            } else {
                let Some(command) = update_command(status.id) else {
                    continue;
                };
                let version = installed_versions
                    .get(status.id)
                    .and_then(|cached| cached.version.clone());
                let latest = latest_versions
                    .get(status.id)
                    .and_then(|cached| cached.version.as_deref());
                status.latest_version = latest_version(version.as_deref(), latest);
                status.version = version;
                status.install = Some(Install {
                    command,
                    installing: job.is_some_and(|j| j.running),
                    failed: job.is_some_and(|j| !j.running && j.failed && !j.for_install),
                });
            }
        }
    }

    /// A cached version only describes the executable we actually probed.
    pub fn installed_version(&self, provider: &str) -> Option<String> {
        self.installed_binary(provider).map(|(version, _)| version)
    }

    pub(super) fn installed_binary(&self, provider: &str) -> Option<(String, FileStamp)> {
        let cached = lock(&self.inner.installed).get(provider)?.clone();
        let runtime = target(provider)?.runtime;
        let stamp = cached.stamp?;
        if cached.program != runtime || stamp != file_stamp(&runtime)? {
            return None;
        }
        Some((cached.version?, stamp))
    }

    /// Refreshes installed CLI versions only when uncached, stale, or when the
    /// discovered binary changed on disk, and kicks off non-blocking background
    /// latest-version checks when stale.
    pub async fn refresh_versions(&self) {
        let _guard = self.inner.version_probe.lock().await;
        let mut to_check_latest = Vec::new();
        for provider in MANAGED_PROVIDERS {
            let Some(found) = target(provider) else {
                lock(&self.inner.installed).remove(provider);
                continue;
            };
            let stamp = file_stamp(&found.runtime);
            let fresh = lock(&self.inner.installed)
                .get(provider)
                .is_some_and(|cached| {
                    cached.program == found.runtime
                        && cached.stamp == stamp
                        && cached.checked_at.elapsed() < VERSION_LIFETIME
                });
            if !fresh {
                let version = probe_version(provider, &found.runtime).await;
                lock(&self.inner.installed).insert(
                    provider.to_string(),
                    CachedInstalled {
                        program: found.runtime.clone(),
                        stamp,
                        checked_at: Instant::now(),
                        version,
                    },
                );
            }
            to_check_latest.push((provider, found.npm_managed));
        }
        drop(_guard);
        if !cfg!(test) {
            for (provider, npm_managed) in to_check_latest {
                self.maybe_refresh_latest_in_background(provider, npm_managed);
            }
        }
    }

    /// Refreshes latest-version metadata with a short bounded timeout, used by
    /// explicit `POST /v1/text/check` requests. Skipped in unit tests.
    pub async fn refresh_latest_now(&self) {
        if cfg!(test) {
            return;
        }
        let targets: Vec<(&'static str, bool)> = MANAGED_PROVIDERS
            .into_iter()
            .filter_map(|provider| target(provider).map(|found| (provider, found.npm_managed)))
            .collect();
        if targets.is_empty() {
            return;
        }
        let futures = targets
            .into_iter()
            .map(|(provider, npm_managed)| self.fetch_and_store_latest(provider, npm_managed));
        let _ = tokio::time::timeout(
            CHECK_LATEST_TIMEOUT,
            futures_util::future::join_all(futures),
        )
        .await;
    }

    fn maybe_refresh_latest_in_background(&self, provider: &'static str, npm_managed: bool) {
        let fresh = lock(&self.inner.latest)
            .get(provider)
            .is_some_and(|cached| {
                let lifetime = if cached.failed {
                    LATEST_RETRY
                } else {
                    LATEST_LIFETIME
                };
                cached.checked_at.elapsed() < lifetime
            });
        if fresh {
            return;
        }
        if !lock(&self.inner.latest_inflight).insert(provider.to_string()) {
            return;
        }
        let installs = self.clone();
        tokio::spawn(async move {
            let changed = installs.fetch_and_store_latest(provider, npm_managed).await;
            lock(&installs.inner.latest_inflight).remove(provider);
            if changed {
                if let Some(changes) = &installs.inner.changes {
                    changes.tell();
                }
            }
        });
    }

    async fn fetch_and_store_latest(&self, provider: &'static str, npm_managed: bool) -> bool {
        let fetched = fetch_latest_version(&self.inner.http, provider, npm_managed).await;
        let mut cache = lock(&self.inner.latest);
        let previous = cache.get(provider).and_then(|c| c.version.clone());
        let entry = match fetched {
            Some(version) => CachedLatest {
                checked_at: Instant::now(),
                version: Some(version),
                failed: false,
            },
            None => CachedLatest {
                checked_at: Instant::now(),
                version: previous.clone(),
                failed: true,
            },
        };
        let changed = entry.version != previous;
        cache.insert(provider.to_string(), entry);
        changed
    }

    /// Clears cached installed version (and any failed latest check) for `provider`.
    pub fn invalidate(&self, provider: &str) {
        lock(&self.inner.installed).remove(provider);
        let mut latest = lock(&self.inner.latest);
        if latest.get(provider).is_some_and(|entry| entry.failed) {
            latest.remove(provider);
        }
    }

    /// Clears cached installed and latest versions for every managed provider.
    pub fn invalidate_all(&self) {
        lock(&self.inner.installed).clear();
        lock(&self.inner.latest).clear();
    }

    /// Notes that `provider`'s install or update job starts. Returns false when
    /// one is already running for this provider.
    pub fn begin(&self, provider: &str, for_install: bool) -> bool {
        let mut jobs = lock(&self.inner.jobs);
        if jobs.get(provider).is_some_and(|job| job.running) {
            return false;
        }
        jobs.insert(
            provider.to_string(),
            JobState {
                running: true,
                failed: false,
                for_install,
            },
        );
        true
    }

    /// Notes how `provider`'s install or update job ended.
    pub fn end(&self, provider: &str, succeeded: bool) {
        let mut jobs = lock(&self.inner.jobs);
        if succeeded {
            jobs.remove(provider);
        } else {
            let for_install = jobs.get(provider).is_none_or(|job| job.for_install);
            jobs.insert(
                provider.to_string(),
                JobState {
                    running: false,
                    failed: true,
                    for_install,
                },
            );
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = std::fs::metadata(&canonical).ok()?;
    Some((canonical, meta.modified().ok()?, meta.len()))
}

/// Runs `<program> --version` quietly and parses its semantic version.
pub async fn probe_version(provider: &str, program: &Path) -> Option<String> {
    let mut process = Command::new(program);
    process
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    strip_provider_env(provider, &mut process, false);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        process.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(VERSION_TIMEOUT, process.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_version(&stdout).or_else(|| parse_version(&String::from_utf8_lossy(&output.stderr)))
}

/// Runs a fixed official install `command`: in PowerShell on Windows, else in
/// `/bin/sh`. Returns whether it succeeded; what went wrong is logged.
pub async fn run_install(provider: &str, command: &str) -> bool {
    let mut process = if cfg!(windows) {
        let mut process = Command::new("powershell.exe");
        process.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            command,
        ]);
        process
    } else {
        let mut process = Command::new("/bin/sh");
        process.args(["-c", command]);
        process
    };
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    strip_provider_env(provider, &mut process, true);
    if provider == codex::ID {
        // Official Codex install scripts honor this to skip prompts and never
        // launch interactive Codex after installation.
        process.env("CODEX_NON_INTERACTIVE", "1");
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        process.creation_flags(CREATE_NO_WINDOW);
    }
    run_command_with_timeout(command, process).await
}

/// Runs the installed CLI's fixed `update` subcommand directly without shell
/// interpolation, noninteractively.
pub async fn run_update(provider: &str, updater: &Path) -> bool {
    let mut process = Command::new(updater);
    process
        .arg("update")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    strip_provider_env(provider, &mut process, true);
    if provider == codex::ID {
        process.env("CODEX_NON_INTERACTIVE", "1");
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        process.creation_flags(CREATE_NO_WINDOW);
    }
    let label = update_command(provider).unwrap_or("update");
    run_command_with_timeout(label, process).await
}

fn strip_provider_env(provider: &str, process: &mut Command, allow_self_update: bool) {
    match provider {
        claude_code::ID => {
            for variable in claude_code::HOST_SESSION_VARIABLES {
                process.env_remove(variable);
            }
        }
        antigravity::ID if allow_self_update => {
            process.env_remove("AGY_CLI_DISABLE_AUTO_UPDATE");
        }
        _ => {}
    }
}

async fn run_command_with_timeout(label: &str, mut process: Command) -> bool {
    match tokio::time::timeout(TIMEOUT, process.output()).await {
        Ok(Ok(output)) if output.status.success() => true,
        Ok(Ok(output)) => {
            log::warn!(
                "`{label}` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            false
        }
        Ok(Err(error)) => {
            log::warn!("`{label}` could not start: {error}");
            false
        }
        Err(_) => {
            log::warn!("`{label}` did not finish in time");
            false
        }
    }
}

async fn fetch_latest_version(
    http: &reqwest::Client,
    provider: &str,
    npm_managed: bool,
) -> Option<String> {
    match provider {
        claude_code::ID => {
            let text = fetch_text(http, CLAUDE_LATEST_URL).await?;
            parse_claude_latest(&text)
        }
        antigravity::ID => {
            let platform = antigravity_platform()?;
            let url = format!("{AGY_MANIFEST_BASE_URL}/{platform}.json");
            let text = fetch_text(http, &url).await?;
            parse_antigravity_latest(&text)
        }
        codex::ID => {
            if npm_managed {
                if let Some(text) = fetch_text(http, CODEX_NPM_LATEST_URL).await {
                    if let Some(version) = parse_codex_npm_latest(&text) {
                        return Some(version);
                    }
                }
                let text = fetch_text(http, CODEX_RELEASES_LATEST_URL).await?;
                parse_codex_releases_latest(&text)
            } else {
                if let Some(text) = fetch_text(http, CODEX_RELEASES_LATEST_URL).await {
                    if let Some(version) = parse_codex_releases_latest(&text) {
                        return Some(version);
                    }
                }
                let text = fetch_text(http, CODEX_NPM_LATEST_URL).await?;
                parse_codex_npm_latest(&text)
            }
        }
        _ => None,
    }
}

async fn fetch_text(http: &reqwest::Client, url: &str) -> Option<String> {
    let response = http.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.text().await.ok()
}

fn parse_claude_latest(body: &str) -> Option<String> {
    parse_version(body)
}

fn parse_antigravity_latest(body: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    parse_version(json.get("version")?.as_str()?)
}

fn parse_codex_npm_latest(body: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    parse_version(json.get("version")?.as_str()?)
}

fn parse_codex_releases_latest(body: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    json.get("tag_name")
        .or_else(|| json.get("version"))
        .and_then(serde_json::Value::as_str)
        .and_then(parse_version)
}

fn antigravity_platform() -> Option<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return Some("windows_amd64");
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    return Some("windows_arm64");
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return Some("darwin_amd64");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Some("darwin_arm64");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Some(if is_musl_linux() {
        "linux_amd64_musl"
    } else {
        "linux_amd64"
    });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return Some(if is_musl_linux() {
        "linux_arm64_musl"
    } else {
        "linux_arm64"
    });
    #[allow(unreachable_code)]
    None
}

#[cfg(target_os = "linux")]
fn is_musl_linux() -> bool {
    Path::new("/lib/libc.musl-x86_64.so.1").exists()
        || Path::new("/lib/libc.musl-aarch64.so.1").exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::ProviderKind;

    fn status(
        id: &'static str,
        action: Option<Action>,
        problem: Option<Problem>,
    ) -> ProviderStatus {
        ProviderStatus {
            id,
            name: id,
            kind: ProviderKind::Chat,
            ready: problem.is_none(),
            problem,
            action,
            link: None,
            writing_style: true,
            result: false,
            account: None,
            models: Vec::new(),
            dictation_model: None,
            default_model: None,
            fast: false,
            fast_allowed: false,
            fast_refused: false,
            effort: None,
            version: None,
            latest_version: None,
            install: None,
        }
    }

    #[test]
    fn official_install_and_update_commands_cover_all_three_clis() {
        assert!(install_command(claude_code::ID)
            .unwrap()
            .contains("https://claude.ai/install"));
        assert!(install_command(antigravity::ID)
            .unwrap()
            .contains("https://antigravity.google/cli/install"));
        if cfg!(windows) {
            assert_eq!(
                install_command(codex::ID),
                Some("irm https://chatgpt.com/codex/install.ps1 | iex")
            );
        } else {
            assert_eq!(
                install_command(codex::ID),
                Some("curl -fsSL https://chatgpt.com/codex/install.sh | sh")
            );
        }
        assert_eq!(update_command(codex::ID), Some("codex update"));
        assert_eq!(update_command(claude_code::ID), Some("claude update"));
        assert_eq!(update_command(antigravity::ID), Some("agy update"));
        assert_eq!(install_command("chatgpt"), None);
        assert_eq!(update_command("chatgpt"), None);
    }

    #[test]
    fn install_object_is_present_when_missing_and_when_installed() {
        let installs = Installs::default();
        lock(&installs.inner.installed).insert(
            antigravity::ID.into(),
            CachedInstalled {
                program: PathBuf::from("/fake/agy"),
                stamp: None,
                checked_at: Instant::now(),
                version: Some("1.5.30".into()),
            },
        );
        lock(&installs.inner.latest).insert(
            antigravity::ID.into(),
            CachedLatest {
                checked_at: Instant::now(),
                version: Some("1.6.0".into()),
                failed: false,
            },
        );
        lock(&installs.inner.installed).insert(
            codex::ID.into(),
            CachedInstalled {
                program: PathBuf::from("/fake/codex"),
                stamp: None,
                checked_at: Instant::now(),
                version: Some("0.177.4".into()),
            },
        );
        // A successful check confirms Codex is current.
        lock(&installs.inner.latest).insert(
            codex::ID.into(),
            CachedLatest {
                checked_at: Instant::now(),
                version: Some("0.177.4".into()),
                failed: false,
            },
        );

        let mut statuses = [
            status(
                claude_code::ID,
                Some(Action::Install),
                Some(Problem::NotInstalled),
            ),
            status(
                antigravity::ID,
                Some(Action::SignIn),
                Some(Problem::NotSignedIn),
            ),
            status(codex::ID, None, None),
            status("chatgpt", Some(Action::SignIn), Some(Problem::NotSignedIn)),
        ];
        installs.mark(&mut statuses);

        // Missing Claude Code: install command, no versions.
        let claude_install = statuses[0].install.as_ref().unwrap();
        assert!(claude_install.command.contains("https://claude.ai/install"));
        assert!(!claude_install.installing && !claude_install.failed);
        assert_eq!(statuses[0].version, None);
        assert_eq!(statuses[0].latest_version, None);

        // Installed Antigravity with newer version known: update command + both versions.
        assert_eq!(statuses[1].version.as_deref(), Some("1.5.30"));
        assert_eq!(statuses[1].latest_version.as_deref(), Some("1.6.0"));
        assert_eq!(
            statuses[1].install,
            Some(Install {
                command: "agy update",
                installing: false,
                failed: false,
            })
        );

        // Installed Codex in use (action None), up to date: update command still present for manual update.
        assert_eq!(statuses[2].version.as_deref(), Some("0.177.4"));
        assert_eq!(statuses[2].latest_version, statuses[2].version);
        assert_eq!(
            statuses[2].install,
            Some(Install {
                command: "codex update",
                installing: false,
                failed: false,
            })
        );

        // ChatGPT direct has no CLI install/update.
        assert_eq!(statuses[3].install, None);
        assert_eq!(statuses[3].version, None);
        assert_eq!(statuses[3].latest_version, None);
    }

    #[test]
    fn concurrent_jobs_are_guarded_and_install_failures_do_not_bleed_into_updates() {
        let installs = Installs::default();
        assert!(installs.begin(codex::ID, true));
        assert!(!installs.begin(codex::ID, true));
        assert!(!installs.begin(codex::ID, false));

        let mut missing = [status(
            codex::ID,
            Some(Action::Install),
            Some(Problem::NotInstalled),
        )];
        installs.mark(&mut missing);
        assert!(missing[0].install.as_ref().unwrap().installing);

        installs.end(codex::ID, false);
        installs.mark(&mut missing);
        assert!(missing[0].install.as_ref().unwrap().failed);

        // If user installed manually outside ServeMate, past install failure does not mark update failed.
        let mut installed = [status(codex::ID, Some(Action::Use), None)];
        installs.mark(&mut installed);
        assert!(!installed[0].install.as_ref().unwrap().failed);
        assert_eq!(
            installed[0].install.as_ref().unwrap().command,
            "codex update"
        );

        // Update failure is surfaced and retryable.
        assert!(installs.begin(codex::ID, false));
        installs.end(codex::ID, false);
        installs.mark(&mut installed);
        assert!(installed[0].install.as_ref().unwrap().failed);

        assert!(installs.begin(codex::ID, false));
        installs.end(codex::ID, true);
        installs.mark(&mut installed);
        assert!(!installed[0].install.as_ref().unwrap().failed);
    }

    #[test]
    fn parses_cli_versions_and_compares_semver_without_silent_downgrades() {
        assert_eq!(
            parse_version("codex-cli 0.177.4\n").as_deref(),
            Some("0.177.4")
        );
        assert_eq!(
            parse_version("2.1.346 (Claude Code)").as_deref(),
            Some("2.1.346")
        );
        assert_eq!(parse_version("1.5.30").as_deref(), Some("1.5.30"));
        assert_eq!(parse_version("rust-v0.177.4").as_deref(), Some("0.177.4"));
        assert_eq!(
            parse_version("v1.2.3-beta.2").as_deref(),
            Some("1.2.3-beta.2")
        );
        assert_eq!(parse_version("192.168.1.20"), None);
        assert_eq!(parse_version("2026-12-14"), None);
        assert_eq!(parse_version(""), None);

        assert_eq!(compare_versions("0.177.4", "0.178.0"), Some(Ordering::Less));
        assert_eq!(
            compare_versions("0.177.4", "0.177.4"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_versions("0.178.0", "0.177.4"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_versions("1.0.0-beta.2", "1.0.0-beta.10"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_versions("1.0.0-beta.2", "1.0.0"),
            Some(Ordering::Less)
        );

        assert_eq!(
            latest_version(Some("0.177.4"), Some("0.178.0")).as_deref(),
            Some("0.178.0")
        );
        for current in ["0.177.4", "0.178.0"] {
            assert_eq!(
                latest_version(Some(current), Some("0.177.4")).as_deref(),
                Some(current)
            );
        }
        assert_eq!(latest_version(None, Some("0.178.0")), None);
        assert_eq!(latest_version(Some("0.178.0"), None), None);

        assert!(update_succeeded(
            true,
            true,
            Some("0.177.4"),
            Some("0.178.0")
        ));
        assert!(update_succeeded(
            true,
            true,
            Some("0.177.4"),
            Some("0.177.4")
        ));
        assert!(!update_succeeded(
            true,
            true,
            Some("0.178.0"),
            Some("0.177.4")
        ));
        assert!(!update_succeeded(
            false,
            true,
            Some("0.177.4"),
            Some("0.178.0")
        ));
        assert!(!update_succeeded(true, false, Some("0.177.4"), None));
    }

    #[test]
    fn parses_official_latest_version_payloads() {
        assert_eq!(parse_claude_latest("2.1.346\n").as_deref(), Some("2.1.346"));
        assert_eq!(
            parse_antigravity_latest(r#"{"version":"1.5.30","url":"https://example.com"}"#)
                .as_deref(),
            Some("1.5.30")
        );
        assert_eq!(
            parse_codex_npm_latest(r#"{"name":"@openai/codex","version":"0.177.4"}"#).as_deref(),
            Some("0.177.4")
        );
        assert_eq!(
            parse_codex_releases_latest(r#"{"tag_name":"rust-v0.177.4","assets":[]}"#).as_deref(),
            Some("0.177.4")
        );
    }

    #[test]
    fn resolves_custom_program_paths_and_bare_names_on_path() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = if cfg!(windows) { "tool.exe" } else { "tool" };
        let tool = dir.path().join(file_name);
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(
            resolve_custom_value(tool.as_os_str(), None),
            Some(tool.clone())
        );
        assert_eq!(
            resolve_custom_value(dir.path().join("missing-tool").as_os_str(), None),
            None
        );
        let path_env = std::env::join_paths([dir.path()]).unwrap();
        assert_eq!(
            resolve_custom_value(std::ffi::OsStr::new("tool"), Some(path_env)),
            Some(tool)
        );
    }

    #[tokio::test]
    async fn probes_version_and_runs_update_against_a_local_fake_cli() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("updated.txt");
        #[cfg(windows)]
        let script = {
            let path = dir.path().join("fake-codex.cmd");
            let contents = format!(
                "@echo off\r\n\
                 if \"%~1\"==\"--version\" (echo codex-cli 0.177.4 & exit /b 0)\r\n\
                 if \"%~1\"==\"update\" (>\"{}\" echo %CODEX_NON_INTERACTIVE% & exit /b 0)\r\n\
                 exit /b 2\r\n",
                marker.display()
            );
            std::fs::write(&path, contents).unwrap();
            path
        };
        #[cfg(not(windows))]
        let script = {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join("fake-codex");
            let contents = format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo 'codex-cli 0.177.4'; exit 0; fi\n\
                 if [ \"$1\" = \"update\" ]; then printf '%s' \"$CODEX_NON_INTERACTIVE\" > '{}'; exit 0; fi\n\
                 exit 2\n",
                marker.display()
            );
            std::fs::write(&path, contents).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };

        assert_eq!(
            probe_version(codex::ID, &script).await.as_deref(),
            Some("0.177.4")
        );
        assert!(run_update(codex::ID, &script).await);
        assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "1");

        // A failing updater returns false instead of reporting success.
        #[cfg(windows)]
        let failing = {
            let path = dir.path().join("fail-codex.cmd");
            std::fs::write(&path, "@echo off\r\nexit /b 1\r\n").unwrap();
            path
        };
        #[cfg(not(windows))]
        let failing = {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join("fail-codex");
            std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        assert!(!run_update(codex::ID, &failing).await);
    }
}
