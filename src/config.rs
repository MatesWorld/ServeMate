//! Where ServeMate keeps its settings and sign-ins on disk.
//!
//! Everything lives in one folder: `config.json` (the settings and the
//! Server Key), one file per sign-in and `devices.json` (see `devices.rs`).
//! The files hold secrets, so they are written for the owner only where the
//! platform lets a file say so.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::styling::{CategoryStyles, ChosenPlace};
use crate::text::instructions::Instructions;

/// The port ServeMate listens on unless the settings name another.
pub const DEFAULT_PORT: u16 = 47800;

/// The server's folder in the user's settings folder.
const FOLDER: &str = "servemate";
/// Its earlier names, newest first: `servermate`, and `talkmate-server`
/// from before it was its own product. The first one there moves to
/// [`FOLDER`] once, with its settings, sign-ins, devices and models.
const OLD_FOLDERS: [&str; 2] = ["servermate", "talkmate-server"];
/// What the server's environment variables start with, and what they
/// started with before ServeMate was renamed: both are read (see [`env`]).
const ENV_PREFIX: &str = "SERVEMATE_";
const OLD_ENV_PREFIX: &str = "SERVERMATE_";

/// The environment variable `SERVEMATE_<name>`, else `SERVERMATE_<name>`,
/// its name before the rename; `None` when neither is set or both are empty.
pub fn env(name: &str) -> Option<std::ffi::OsString> {
    env_in(name, |key| std::env::var_os(key))
}

fn env_in(
    name: &str,
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    [ENV_PREFIX, OLD_ENV_PREFIX]
        .iter()
        .find_map(|prefix| get(&format!("{prefix}{name}")).filter(|value| !value.is_empty()))
}

/// The folder that holds the settings and sign-ins.
#[derive(Debug, Clone)]
pub struct Home {
    dir: PathBuf,
}

impl Home {
    /// `chosen`, else `SERVEMATE_HOME` (or `SERVERMATE_HOME`) when set,
    /// else the user's own folder.
    pub fn locate(chosen: Option<PathBuf>) -> Result<Self> {
        if let Some(dir) = chosen {
            return Ok(Self::at(dir));
        }
        if let Some(dir) = env("HOME") {
            return Ok(Self::at(dir));
        }
        let settings = dirs::config_dir().context("this computer has no settings folder")?;
        let old = OLD_FOLDERS.map(|name| settings.join(name));
        Ok(Self::at(moved_once(&old, &settings.join(FOLDER))))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Reads a JSON file; `None` when it does not exist.
    pub fn read<T: for<'de> Deserialize<'de>>(&self, name: &str) -> Result<Option<T>> {
        let path = self.file(name);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("{} is not valid", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Writes a JSON file whole: a reader never sees half of it.
    pub fn write<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        self.write_private(name, &serde_json::to_vec_pretty(value)?)
    }

    /// Writes a file whole that only this user can read: a reader never
    /// sees half of it.
    pub fn write_private(&self, name: &str, bytes: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("cannot create {}", self.dir.display()))?;
        let path = self.file(name);
        let staged = self.file(&format!("{name}.new"));
        write_private(&staged, bytes)?;
        fs::rename(&staged, &path).with_context(|| format!("cannot write {}", path.display()))
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.file(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("cannot remove {name}"))
            }
            _ => Ok(()),
        }
    }
}

/// `new`, after moving the first of the `old` folders there when `new` does
/// not exist yet. While a server of an older version runs in that folder,
/// or when it cannot be moved, it stays in use: it is moved at a later start.
fn moved_once(old: &[PathBuf], new: &Path) -> PathBuf {
    if new.exists() {
        return new.to_path_buf();
    }
    let Some(old) = old.iter().find(|old| old.is_dir()) else {
        return new.to_path_buf();
    };
    let lock = fs::File::options()
        .write(true)
        .open(old.join(crate::lifetime::LOCK_FILE));
    // Dropped before the move: Windows moves no folder with a file open.
    let running = lock.is_ok_and(|lock| lock.try_lock().is_err());
    if running {
        return old.to_path_buf();
    }
    match fs::rename(old, new) {
        Ok(()) => {
            log::info!("Moved {} to {}", old.display(), new.display());
            new.to_path_buf()
        }
        Err(error) => {
            log::warn!("{} was not moved: {error}", old.display());
            old.to_path_buf()
        }
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    // The mode above applies only to a new file: one left from before keeps
    // its own until it is set here.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// The settings in `config.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    /// The Server Key: what the owner's own programs send to use this server.
    pub key: String,
    /// This server's name among others on a network: stable, and no secret.
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// The model each text provider uses when a request names none.
    #[serde(default)]
    pub chatgpt_model: Option<String>,
    #[serde(default)]
    pub cloud: crate::cloud::Preferences,
    #[serde(default)]
    pub claude_model: Option<String>,
    #[serde(default)]
    pub antigravity_model: Option<String>,
    /// The speech model in use, for every device that uses this server.
    #[serde(default)]
    pub speech_model: Option<String>,
    /// The newer models (see `replaces` in the catalogue) that an earlier
    /// server moved this user to. Kept so they are not offered again; a
    /// server no longer moves anyone to a newer model.
    #[serde(default)]
    pub moved_to_new_models: Vec<String>,
    /// The newer models the user was asked to download and answered, so
    /// they are asked once.
    #[serde(default)]
    pub answered_new_models: Vec<String>,
    /// What cleans up a dictation for the devices that use this server;
    /// `None` leaves cleanup to each device.
    #[serde(default)]
    pub cleanup: Option<CleanupChoice>,
    /// The writing style of the cleanup in use: a name the app chose, which
    /// the server only keeps. With Automatic styling, it is the style of
    /// Everything else.
    #[serde(default)]
    pub writing_style: Option<String>,
    /// Whether the writing style follows the place the user dictates in
    /// (Automatic styling).
    #[serde(default = "on")]
    pub automatic_styling: bool,
    /// The writing style of each other category.
    #[serde(default)]
    pub category_styles: CategoryStyles,
    /// The apps and websites the owner chose a category for.
    #[serde(default)]
    pub chosen_places: Vec<ChosenPlace>,
    /// The languages the user dictates in, as ISO codes in the order picked;
    /// never empty. The server only keeps them for its clients: they stay
    /// across speech models, and while `auto_detect_language` is on.
    #[serde(default = "default_dictation_languages")]
    pub dictation_languages: Vec<String>,
    /// Whether the speech model finds the language itself, in place of
    /// `dictation_languages`.
    #[serde(default)]
    pub auto_detect_language: bool,
    /// Older releases kept one Fast preference for all Claude Code models.
    #[serde(default, skip_serializing)]
    claude_fast: bool,
    /// How hard each plan's model thinks before it answers.
    #[serde(default)]
    pub claude_effort: Effort,
    #[serde(default)]
    pub chatgpt_effort: Effort,
    #[serde(default)]
    pub antigravity_effort: Effort,
    /// The cleanup instructions the owner wrote in place of the app's own.
    #[serde(default)]
    pub instructions: Instructions,
}

/// How hard a model thinks before it answers. Cleanup starts at Low. Off and
/// Minimal are offered only on models that support them.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Off,
    Minimal,
    #[default]
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra,
    Persistent,
}

impl Effort {
    /// Structured results have only been checked at Low and above.
    pub fn for_request(self, result: bool) -> Self {
        match self {
            Self::Off | Self::Minimal if result => Self::Low,
            _ => self,
        }
    }

    /// The name a plan's model is asked with.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
            Self::Persistent => "persistent",
        }
    }
}

/// The text provider that cleans up, and its model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CleanupChoice {
    /// A text provider's id, such as `chatgpt`.
    pub provider: String,
    /// One of the provider's models; its default when `None`.
    #[serde(default)]
    pub model: Option<String>,
}

fn on() -> bool {
    true
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

/// English, as a new app starts.
fn default_dictation_languages() -> Vec<String> {
    vec!["en".into()]
}

/// Whether `code` looks like an ISO 639 language code, as `en` or `yue`.
pub fn is_language_code(code: &str) -> bool {
    (2..=3).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_lowercase())
}

const CONFIG_FILE: &str = "config.json";

impl Config {
    /// The saved settings; a first run creates them with a new Server Key.
    pub fn load_or_create(home: &Home) -> Result<Self> {
        let saved: Option<Self> = home.read(CONFIG_FILE)?;
        // Settings saved before servers had an id get one now.
        if let Some(config) = saved.as_ref().filter(|config| !config.id.is_empty()) {
            return Ok(config.clone());
        }
        let config = Self {
            // Hexadecimal: it is also part of a host name on the network.
            id: uuid::Uuid::new_v4().simple().to_string()[..16].to_string(),
            ..saved.unwrap_or_else(|| Self {
                key: new_key(),
                id: String::new(),
                port: DEFAULT_PORT,
                chatgpt_model: None,
                cloud: Default::default(),
                claude_model: None,
                antigravity_model: None,
                speech_model: None,
                moved_to_new_models: Vec::new(),
                answered_new_models: Vec::new(),
                cleanup: None,
                writing_style: None,
                automatic_styling: true,
                category_styles: CategoryStyles::default(),
                chosen_places: Vec::new(),
                dictation_languages: default_dictation_languages(),
                auto_detect_language: false,
                claude_fast: false,
                claude_effort: Effort::default(),
                chatgpt_effort: Effort::default(),
                antigravity_effort: Effort::default(),
                instructions: Instructions::default(),
            })
        };
        config.save(home)?;
        Ok(config)
    }

    pub fn save(&self, home: &Home) -> Result<()> {
        home.write(CONFIG_FILE, self)
    }
}

/// The settings as the running server shares them: read often, changed
/// rarely, and saved on every change.
pub struct Settings {
    home: Home,
    config: std::sync::RwLock<Config>,
}

impl Settings {
    pub fn open(home: Home) -> Result<Self> {
        let mut config = Config::load_or_create(&home)?;
        if std::mem::take(&mut config.claude_fast) {
            let model = config.claude_model.as_deref().unwrap_or("opus");
            config
                .cloud
                .set_fast(crate::text::claude_code::ID, model, true);
        }
        Ok(Self {
            home,
            config: std::sync::RwLock::new(config),
        })
    }

    pub fn home(&self) -> &Home {
        &self.home
    }

    pub fn get(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Runs `then` on the settings while no change of them can come. For
    /// what must hold together with something outside the settings, as
    /// removing a model's file only while no setting uses the model.
    pub fn hold<T>(&self, then: impl FnOnce(&Config) -> T) -> T {
        let config = self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        then(&config)
    }

    /// Changes the settings and saves them; a failed save changes nothing.
    pub fn update(&self, change: impl FnOnce(&mut Config)) -> Result<Config> {
        self.try_update(|config| {
            change(config);
            Ok(())
        })
    }

    /// As [`Self::update`], for a change that checks itself against the
    /// settings it changes: when it refuses, nothing changes. No other change
    /// comes between its check and the save.
    pub fn try_update<E: From<anyhow::Error>>(
        &self,
        change: impl FnOnce(&mut Config) -> Result<(), E>,
    ) -> Result<Config, E> {
        let mut config = self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut changed = config.clone();
        change(&mut changed)?;
        changed.save(&self.home)?;
        *config = changed.clone();
        Ok(changed)
    }
}

/// A new Server Key: 32 random bytes, in letters a person can copy.
pub fn new_key() -> String {
    format!("tms_{}", random_token(32))
}

/// `bytes` random bytes as URL-safe text.
pub fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    rand::fill(&mut buffer[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer)
}

/// Whether two secrets are the same. It compares without stopping at the
/// first difference, so the time taken tells a guesser nothing about how
/// much of a secret was right.
pub fn same(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_private_even_over_a_file_left_from_before() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        let left = home.file("tls-key.pem.new");
        fs::write(&left, "").unwrap();
        fs::set_permissions(&left, fs::Permissions::from_mode(0o644)).unwrap();
        home.write_private("tls-key.pem", b"key").unwrap();
        let mode = fs::metadata(home.file("tls-key.pem"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_first_run_creates_settings_that_later_runs_keep() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path().join("nested"));
        let first = Config::load_or_create(&home).unwrap();
        assert!(first.key.starts_with("tms_"));
        assert!(!first.id.is_empty());
        assert_eq!(Config::load_or_create(&home).unwrap(), first);
    }

    #[test]
    fn settings_from_before_servers_had_an_id_keep_their_key_and_get_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        std::fs::write(
            home.file(CONFIG_FILE),
            r#"{"key":"tms_old","network":true}"#,
        )
        .unwrap();
        let config = Config::load_or_create(&home).unwrap();
        assert_eq!(config.key, "tms_old");
        assert!(!config.id.is_empty());
        assert_eq!(Config::load_or_create(&home).unwrap().id, config.id);
    }

    #[test]
    fn a_missing_file_reads_as_nothing_and_removes_quietly() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::at(dir.path());
        assert_eq!(home.read::<Config>("absent.json").unwrap(), None);
        home.remove("absent.json").unwrap();
    }

    /// The folder of an old name moves to the new one once, and never
    /// while a server runs there.
    #[test]
    fn an_old_folder_moves_once_when_no_server_runs_there() {
        let dir = tempfile::tempdir().unwrap();
        let old = OLD_FOLDERS.map(|name| dir.path().join(name));
        let new = dir.path().join(FOLDER);
        // Nothing to move.
        assert_eq!(moved_once(&old, &new), new);

        fs::create_dir_all(&old[0]).unwrap();
        fs::write(old[0].join("config.json"), "{}").unwrap();
        let lock = crate::lifetime::lock(&Home::at(&old[0])).unwrap().unwrap();
        assert_eq!(moved_once(&old, &new), old[0]);
        assert!(!new.exists());
        drop(lock);

        assert_eq!(moved_once(&old, &new), new);
        assert!(new.join("config.json").is_file() && !old[0].exists());
        // A folder made again at an old name stays apart.
        fs::create_dir_all(&old[0]).unwrap();
        assert_eq!(moved_once(&old, &new), new);
        assert!(old[0].exists());
    }

    /// An upgrade from ServerMate: the server in `servemate` has the same
    /// Server Key and id, sign-ins, added devices, TLS key and models.
    #[test]
    fn an_upgrade_from_servermate_keeps_everything_it_saved() {
        use crate::changes::Changes;
        use crate::devices::{DeviceKind, Devices};
        use crate::tls::Tls;

        let dir = tempfile::tempdir().unwrap();
        let old = OLD_FOLDERS.map(|name| dir.path().join(name));
        let new = dir.path().join(FOLDER);
        let saved = [
            (CONFIG_FILE, r#"{"key":"tms_kept","id":"0123456789abcdef"}"#),
            ("apps.json", r#"{"talkmate":{}}"#),
            ("chatgpt.json", "sign-in"),
            ("antigravity/acp_token.json", "sign-in"),
            ("models/fluid_speech_pro/model.bin", "model"),
        ];
        for (name, contents) in saved {
            let file = old[0].join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents).unwrap();
        }

        let previous = Home::at(&old[0]);
        let fingerprint = Tls::open(&previous).unwrap().fingerprint;
        let devices = Devices::open(&previous, Changes::default());
        let code = devices.start_pairing();
        let (phone, key) = devices
            .pair(&code.secret, "Phone", DeviceKind::Phone, None)
            .unwrap();
        drop(devices);

        let home = Home::at(moved_once(&old, &new));
        assert_eq!(Tls::open(&home).unwrap().fingerprint, fingerprint);
        let reopened = Devices::open(&home, Changes::default());
        assert_eq!(reopened.with_key(&key), Some(phone.id));
        assert_eq!(home.file(CONFIG_FILE), new.join(CONFIG_FILE));
        for (name, contents) in saved {
            assert_eq!(fs::read_to_string(home.file(name)).unwrap(), contents);
        }
        let config = Config::load_or_create(&home).unwrap();
        assert_eq!(
            (config.key.as_str(), config.id.as_str()),
            ("tms_kept", "0123456789abcdef")
        );
        assert!(!old[0].exists());
    }

    /// From before ServerMate: `talkmate-server` moves, unless the newer
    /// `servermate` is there too, which then wins.
    #[test]
    fn the_newest_old_folder_moves() {
        let dir = tempfile::tempdir().unwrap();
        let old = OLD_FOLDERS.map(|name| dir.path().join(name));
        let new = dir.path().join(FOLDER);
        fs::create_dir_all(&old[1]).unwrap();
        fs::write(old[1].join(CONFIG_FILE), "talkmate-server").unwrap();
        assert_eq!(moved_once(&old, &new), new);
        assert_eq!(
            fs::read_to_string(new.join(CONFIG_FILE)).unwrap(),
            "talkmate-server"
        );

        let dir = tempfile::tempdir().unwrap();
        let old = OLD_FOLDERS.map(|name| dir.path().join(name));
        let new = dir.path().join(FOLDER);
        for folder in &old {
            fs::create_dir_all(folder).unwrap();
            fs::write(
                folder.join(CONFIG_FILE),
                folder.file_name().unwrap().as_encoded_bytes(),
            )
            .unwrap();
        }
        assert_eq!(moved_once(&old, &new), new);
        assert_eq!(
            fs::read_to_string(new.join(CONFIG_FILE)).unwrap(),
            "servermate"
        );
        assert!(old[1].exists());
    }

    /// An environment of only these variables.
    fn set(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|&(_, value)| value.into())
        }
    }

    #[test]
    fn an_environment_variable_of_the_old_name_still_counts() {
        assert_eq!(env_in("HOME", set(&[])), None);
        assert_eq!(
            env_in("HOME", set(&[("SERVERMATE_HOME", "/old")])),
            Some("/old".into())
        );
        assert_eq!(
            env_in(
                "HOME",
                set(&[("SERVEMATE_HOME", "/new"), ("SERVERMATE_HOME", "/old")])
            ),
            Some("/new".into())
        );
        // An empty one is as if unset.
        assert_eq!(
            env_in(
                "HOME",
                set(&[("SERVEMATE_HOME", ""), ("SERVERMATE_HOME", "/old")])
            ),
            Some("/old".into())
        );
    }
}
