//! The model files ServeMate can download and run on this computer:
//! which exist, where they are kept, and their downloads. Loading and running
//! a model belongs to `speech.rs` and `text/local.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::changes::Changes;
use crate::config::Home;
use crate::problem::{Problem, ServerError};

/// What a model does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    /// Turns audio into text.
    Speech,
    /// Continues a prompt with text.
    Text,
}

/// A model's id, kept for as long as the server runs, as the catalogue is.
type ModelId = &'static str;

/// How a model is kept in the models folder. Whatever else sits at a model's
/// place is not the model: it is neither run nor removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Storage {
    /// One file: a GGUF model.
    #[default]
    File,
    /// A folder of files: a CoreML package.
    Folder,
}

impl Storage {
    /// Whether a model kept this way is at `path`.
    fn holds(self, path: &Path) -> bool {
        match self {
            Self::File => path.is_file(),
            Self::Folder => path.is_dir(),
        }
    }

    /// Removes the model at `path`, when one kept this way is there.
    fn remove(self, path: &Path) -> std::io::Result<()> {
        match self {
            Self::File if path.is_file() => std::fs::remove_file(path),
            Self::Folder if path.is_dir() => std::fs::remove_dir_all(path),
            _ => Ok(()),
        }
    }
}

/// One model of the catalogue: where its file comes from, and its card as a
/// client draws it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelFile {
    #[serde(deserialize_with = "kept")]
    pub id: ModelId,
    pub name: String,
    pub kind: ModelKind,
    /// How the model runs, which a client needs to know to use it: a speech
    /// model's family (see [`SPEECH_FAMILIES`]), or `llama` for a text model.
    pub family: String,
    /// What the model is best at, in a few words.
    pub badge: String,
    /// The one model of its kind that suits most people.
    #[serde(default)]
    pub recommended: bool,
    /// Listed under "more models", not in the main list.
    #[serde(default)]
    pub more: bool,
    /// The day the model was added, as `YYYY-MM-DD`: it shows as new for
    /// [`NEW_FOR_DAYS`] days.
    #[serde(default, skip_serializing)]
    added: Option<String>,
    /// Retirement is metadata for clients. It never changes a selection.
    #[serde(default, skip_serializing)]
    retires: Option<String>,
    /// Apps may use this hint when retiring the model in their own releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    successor: Option<String>,
    /// Older models of the same kind. Each app decides whether to offer an upgrade.
    #[serde(default)]
    pub replaces: Vec<String>,
    /// The model's strengths, in the order they are shown.
    pub meters: Vec<Meter>,
    /// The size of the download.
    pub bytes: u64,
    /// Speech: whether the model takes a vocabulary term list.
    #[serde(default)]
    pub vocabulary: bool,
    /// Speech: whether the model takes a language.
    #[serde(default)]
    pub language: bool,
    /// Speech: whether the model can say when each token was spoken. An
    /// audio LLM cannot.
    #[serde(default)]
    pub token_times: bool,
    /// Speech: the languages the model transcribes, as ISO codes.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Text: whether the model writes in the style it is asked for.
    #[serde(default)]
    pub writing_style: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<[String; 2]>,
    /// The name of the model's file, or of its folder.
    #[serde(skip_serializing)]
    file: String,
    /// Pinned to a repository commit, so the size and checksum stay true.
    /// A folder's files are fetched from under it (see [`coreml_files`]).
    #[serde(skip_serializing)]
    url: String,
    /// Of the file, or of a folder's files one after another.
    #[serde(skip_serializing)]
    sha256: String,
    /// The model as a CoreML package, which a Mac runs in place of the file.
    #[serde(default, skip_serializing)]
    coreml: Option<CoremlPackage>,
    #[serde(skip)]
    pub storage: Storage,
}

impl ModelFile {
    /// Whether the model may be a default: it does not retire.
    fn lasting(&self) -> bool {
        self.retires.is_none()
    }
}

/// How long a model added to the catalogue shows as new.
const NEW_FOR_DAYS: i64 = 30;

/// Whether this server is app-managed (see [`set_app_managed`]).
static APP_MANAGED: AtomicBool = AtomicBool::new(false);

/// Makes this server app-managed: the server an app bundles, whose models
/// change only with the app (`serve --app-managed`). A newer catalogue
/// online only adds speech models (see [`read_online`]), and no model retires by
/// date or shows as new or deprecated. Called before the catalogue is
/// first read.
pub fn set_app_managed() {
    APP_MANAGED.store(true, Ordering::Relaxed);
}

/// Whether this server is app-managed (see [`set_app_managed`]).
pub fn app_managed() -> bool {
    APP_MANAGED.load(Ordering::Relaxed)
}

/// The day `days_ago` days before today, in UTC, as `YYYY-MM-DD`.
fn day(days_ago: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    date((now / 86_400) as i64 - days_ago)
}

/// The day `days` days after 1970-01-01, as `YYYY-MM-DD` (Howard Hinnant's
/// `civil_from_days`).
fn date(days: i64) -> String {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let date = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{date:02}")
}

/// Whether `text` is a day as `YYYY-MM-DD`.
fn is_day(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// A compiled CoreML package on Hugging Face, kept as a folder.
#[derive(Debug, Clone, Deserialize)]
struct CoremlPackage {
    /// The folder's name, which FluidAudio's shim expects.
    folder: String,
    url: String,
    bytes: u64,
    sha256: String,
}

/// The files of a Parakeet CoreML package at `url`: where each comes from,
/// and its path in the package's folder.
fn coreml_files(url: &str) -> Vec<(String, String)> {
    /// Plain files beside the compiled models.
    const PLAIN_FILES: [&str; 4] = ["parakeet_vocab.json", "config.json", "LICENSE", "NOTICE"];
    /// The compiled models: each one's name in the repository and in the
    /// folder. FluidAudio's v3-family loader expects the joint as
    /// `JointDecisionv3`.
    const COMPILED_MODELS: [(&str, &str); 4] = [
        ("Preprocessor.mlmodelc", "Preprocessor.mlmodelc"),
        ("Encoder.mlmodelc", "Encoder.mlmodelc"),
        ("Decoder.mlmodelc", "Decoder.mlmodelc"),
        ("JointDecision.mlmodelc", "JointDecisionv3.mlmodelc"),
    ];
    const COMPILED_MODEL_FILES: [&str; 5] = [
        "analytics/coremldata.bin",
        "coremldata.bin",
        "metadata.json",
        "model.mil",
        "weights/weight.bin",
    ];
    let mut files: Vec<(String, String)> = PLAIN_FILES
        .iter()
        .map(|name| (format!("{url}/{name}"), name.to_string()))
        .collect();
    for (remote, local) in COMPILED_MODELS {
        for file in COMPILED_MODEL_FILES {
            files.push((format!("{url}/{remote}/{file}"), format!("{local}/{file}")));
        }
    }
    files
}

/// One strength on a card.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meter {
    pub label: String,
    pub value: MeterValue,
}

/// A number is that many dots of five, a text is shown as it is, and true or
/// false is a yes or a no.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MeterValue {
    Dots(u8),
    Yes(bool),
    Text(String),
}

/// The card for the user's own AI plans, which has no model file.
#[derive(Debug, Serialize, Deserialize)]
pub struct PlanCard {
    pub name: String,
    pub badge: String,
    pub meters: Vec<Meter>,
}

/// The speech model families transcribe.cpp runs here: Parakeet TDT (the
/// Fluid Speech fine-tunes, which return token times and take a vocabulary),
/// Qwen3-ASR (audio LLMs, which take a vocabulary and a language), and Cohere
/// Transcribe 2 (which takes a language). A catalogue model of another family
/// is left out.
pub const SPEECH_FAMILIES: [&str; 3] = ["parakeet", "qwen3_asr", "cohere_v2"];
/// The family of the text models, which llama.cpp runs.
pub const TEXT_FAMILY: &str = "llama";

/// Everything ServeMate can run on this computer, in the order a client
/// lists it. The text models clean a dictation on a device.
#[derive(Debug, Deserialize)]
pub struct Catalogue {
    /// Higher in a newer catalogue: a catalogue replaces only a lower one.
    pub version: u32,
    pub speech_default: SpeechDefault,
    /// Every model listed that runs here, including deprecated models.
    models: Vec<Arc<ModelFile>>,
    pub plan: PlanCard,
    model_manifest: Option<serde_json::Value>,
    chat_instructions: Option<serde_json::Value>,
    /// Whether this is an app-managed server's (see [`set_app_managed`]).
    #[serde(skip)]
    app_managed: bool,
}

/// The speech model recommended to most people: the one a new user gets.
/// A user who chose another keeps it (an older catalogue's `move` is
/// ignored); newer models are offered with `replaces`.
#[derive(Debug, Deserialize)]
pub struct SpeechDefault {
    pub model: String,
}

impl Catalogue {
    /// The catalogue in `json`, as this computer runs it: the models of
    /// families this server cannot run are left out, and a Mac runs a model
    /// that has a CoreML package from that package, through FluidAudio (see
    /// `speech_mac.rs`). An error for a catalogue that would leave a client
    /// without a model to recommend.
    pub fn read(json: &str) -> anyhow::Result<Self> {
        Self::read_for(json, app_managed())
    }

    /// As [`Self::read`], for an app-managed server when `app_managed`.
    fn read_for(json: &str, app_managed: bool) -> anyhow::Result<Self> {
        let mut catalogue: Self = serde_json::from_str(json)?;
        catalogue.app_managed = app_managed;
        catalogue.models.retain(|model| match model.kind {
            ModelKind::Speech => SPEECH_FAMILIES.contains(&model.family.as_str()),
            ModelKind::Text => model.family == TEXT_FAMILY,
        });
        for model in &catalogue.models {
            let same_id = catalogue.models.iter().filter(|other| other.id == model.id);
            anyhow::ensure!(same_id.count() == 1, "{} is listed twice", model.id);
            anyhow::ensure!(
                model.sha256.len() == 64 && model.url.starts_with("https://"),
                "{} has no pinned download",
                model.id
            );
            anyhow::ensure!(
                !model.file.is_empty()
                    && !model.file.contains(['/', '\\'])
                    && !model.file.starts_with('.'),
                "{} has no plain file name",
                model.id
            );
            anyhow::ensure!(
                [&model.added, &model.retires]
                    .into_iter()
                    .flatten()
                    .all(|day| is_day(day)),
                "{} has a day that is not YYYY-MM-DD",
                model.id
            );
        }
        // The defaults never retire, so no one moves to a model that is
        // about to go.
        for kind in [ModelKind::Speech, ModelKind::Text] {
            let recommended = catalogue.models.iter().filter(|model| {
                model.kind == kind && model.recommended && !model.more && model.lasting()
            });
            anyhow::ensure!(
                recommended.count() == 1,
                "no one {kind:?} model is recommended"
            );
        }
        let default = &catalogue.speech_default.model;
        anyhow::ensure!(
            catalogue.models.iter().any(|model| model.id == default
                && model.kind == ModelKind::Speech
                && model.lasting()),
            "the default speech model {default} is not listed"
        );
        if cfg!(target_os = "macos") {
            for model in &mut catalogue.models {
                let model = Arc::get_mut(model).expect("unshared at deserialization");
                if let Some(package) = model.coreml.take() {
                    model.file = package.folder;
                    model.url = package.url;
                    model.bytes = package.bytes;
                    model.sha256 = package.sha256;
                    model.storage = Storage::Folder;
                }
            }
        }
        Ok(catalogue)
    }

    /// The models this server offers now, in the order a client lists them.
    pub fn offered(&self) -> impl Iterator<Item = &ModelFile> {
        self.models.iter().map(Arc::as_ref)
    }

    /// The speech model `id`, when this server offers it.
    pub fn speech_model(&self, id: &str) -> Option<&ModelFile> {
        self.offered()
            .find(|model| model.id == id && model.kind == ModelKind::Speech)
    }

    /// The text model `id`, when this server offers it.
    pub fn text_model(&self, id: &str) -> Option<&ModelFile> {
        self.offered()
            .find(|model| model.id == id && model.kind == ModelKind::Text)
    }

    /// The default cleanup model: the one text model recommended to most
    /// people, which `read` makes sure there is.
    pub fn text_default(&self) -> &str {
        self.models
            .iter()
            .find(|model| {
                model.kind == ModelKind::Text && model.recommended && !model.more && model.lasting()
            })
            .map_or("", |model| model.id)
    }

    /// The offered model of `kind` that is newer than `id` (see `replaces`).
    pub fn newer(&self, id: &str, kind: ModelKind) -> Option<&ModelFile> {
        self.offered()
            .find(|model| model.kind == kind && model.replaces.iter().any(|old| old == id))
    }
}

/// The models of Claude Code and the API keys, when the catalogue in use
/// brings a list of them (see `text/manifest.rs`). Its updates travel in the
/// same signed catalogue as the local models.
pub fn model_manifest() -> Option<serde_json::Value> {
    catalogue().model_manifest.clone()
}

/// The cleanup instructions of the catalogue in use, when it brings any
/// (see `text/chat_instructions.rs`).
pub fn chat_instructions() -> Option<serde_json::Value> {
    catalogue().chat_instructions.clone()
}

/// The catalogue in use: the one built into the server (`catalogue.json`),
/// until a newer one replaces it (see `catalogue_updates.rs`). A replaced
/// catalogue is kept for as long as the server runs, as the models a
/// download or a loaded model still points at are.
static CATALOGUE: RwLock<Option<&'static Catalogue>> = RwLock::new(None);

/// The catalogue in use.
pub fn catalogue() -> &'static Catalogue {
    let read = *CATALOGUE.read().unwrap_or_else(|e| e.into_inner());
    if let Some(catalogue) = read {
        return catalogue;
    }
    let mut current = CATALOGUE.write().unwrap_or_else(|e| e.into_inner());
    current.get_or_insert(built_in())
}

const BUILT_IN: &str = include_str!("catalogue.json");

/// The catalogue built into the server, which is the app's own list in an
/// app-managed server.
fn built_in() -> &'static Catalogue {
    static READ: OnceLock<Catalogue> = OnceLock::new();
    READ.get_or_init(|| Catalogue::read(BUILT_IN).expect("the model catalogue is valid"))
}

/// A catalogue published online, as this server uses it: as it is, or in
/// an app-managed server, the built-in one with the models it adds (see
/// [`with_online_models`]).
pub fn read_online(json: &str) -> anyhow::Result<Catalogue> {
    if app_managed() {
        with_online_models(json)
    } else {
        Catalogue::read(json)
    }
}

/// The app's own catalogue with a newer one from `online`: the built-in
/// catalogue, and the speech models the online one adds, none of them
/// recommended. Nothing built in goes or changes, and no default moves:
/// only an update of the app does that. Cleanup prompts ship with the app.
/// An online list for older apps must not bring back a retired cleanup model.
fn with_online_models(online: &str) -> anyhow::Result<Catalogue> {
    let checked = Catalogue::read_for(online, false)?;
    let app = built_in();
    let mut merged: serde_json::Value = serde_json::from_str(BUILT_IN)?;
    let published: serde_json::Value = serde_json::from_str(online)?;
    let mut added = Vec::new();
    for mut model in published["models"].as_array().cloned().unwrap_or_default() {
        let Some(id) = model["id"].as_str().map(str::to_string) else {
            continue;
        };
        if checked.speech_model(&id).is_none() || app.models.iter().any(|known| known.id == id) {
            continue;
        }
        model["recommended"] = false.into();
        if id == checked.speech_default.model {
            let old = app.speech_default.model.as_str();
            let mut replaces = model["replaces"].as_array().cloned().unwrap_or_default();
            if !replaces.iter().any(|one| one == old) {
                replaces.push(old.into());
            }
            model["replaces"] = replaces.into();
        }
        added.push(model);
    }
    if let Some(models) = merged["models"].as_array_mut() {
        models.extend(added);
    }
    merged["version"] = published["version"].clone();
    merged["model_manifest"] = published["model_manifest"].clone();
    merged["chat_instructions"] = published["chat_instructions"].clone();
    Catalogue::read_for(&merged.to_string(), true)
}

/// Puts `newer` in use when its version is higher than the one in use.
/// Whether it was.
pub fn replace_catalogue(newer: Catalogue) -> bool {
    let in_use = catalogue();
    let mut current = CATALOGUE.write().unwrap_or_else(|e| e.into_inner());
    if newer.version <= current.unwrap_or(in_use).version {
        return false;
    }
    *current = Some(Box::leak(Box::new(newer)));
    true
}

fn kept<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<ModelId, D::Error> {
    Ok(String::deserialize(deserializer)?.leak())
}

/// What a client may know about one model: its card, and how it stands on
/// this computer.
#[derive(Debug, Clone, Serialize)]
pub struct ModelStatus {
    #[serde(flatten)]
    pub model: Arc<ModelFile>,
    pub installed: bool,
    /// How far a running download is, 0.0 to 1.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloading: Option<f64>,
    /// Whether the model is being got ready ahead of its first use.
    pub preparing: bool,
    /// The day a deprecated model retires, as `YYYY-MM-DD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retires: Option<String>,
    /// Whether the model was added in the last [`NEW_FOR_DAYS`] days.
    pub new: bool,
}

impl std::ops::Deref for ModelStatus {
    type Target = ModelFile;

    fn deref(&self) -> &ModelFile {
        &self.model
    }
}

struct Download {
    progress: f64,
    cancelled: Arc<AtomicBool>,
    /// Told on a cancel, so that it does not wait for the network.
    cancel: Arc<tokio::sync::Notify>,
}

/// How many tries in a row may bring nothing new before a download gives up.
/// A silent server takes half a minute to try, and counts as more: with two
/// of those it is over. No clock is read, which would count a sleep.
const FRUITLESS_TRIES: u32 = 5;
const TIMED_OUT_TRIES: u32 = 3;
/// How long an unfinished download is kept.
const PARTIAL_KEPT_FOR: Duration = Duration::from_secs(7 * 86_400);

/// Marks an error after which a download can go on from what it has: the
/// connection or the server failed, not the file.
#[derive(Debug)]
struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the download was interrupted")
    }
}

/// Takes `file`, a download's file or folder, for as long as it is open.
/// Another program can use the folder: `servemate download` beside a server.
fn claim(file: &std::fs::File) -> anyhow::Result<()> {
    match file.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(anyhow::anyhow!("another program is downloading it").context(Interrupted))
        }
        _ => Ok(()),
    }
}

/// One file of a download, as far as it has come.
struct Part {
    file: std::fs::File,
    /// The file's size, once it is known.
    bytes: Option<u64>,
    received: u64,
    /// Of the files before this one and what this one has received.
    hasher: Sha256,
    /// The bytes and the hash of the files before this one.
    before: (u64, Sha256),
}

impl Part {
    /// Takes in what an earlier download left in the file. More than the
    /// whole file is no part of it.
    fn read_back(mut self, cancelled: &AtomicBool) -> anyhow::Result<Self> {
        use std::io::Read;

        let left = self.file.metadata()?.len();
        if self.bytes.is_some_and(|bytes| left > bytes) {
            self.restart()?;
        }
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            anyhow::ensure!(!cancelled.load(Ordering::Relaxed), "download cancelled");
            let read = self.file.read(&mut buffer)?;
            if read == 0 {
                return Ok(self);
            }
            self.hasher.update(&buffer[..read]);
            self.received += read as u64;
        }
    }

    fn restart(&mut self) -> std::io::Result<()> {
        use std::io::Seek;

        self.file.set_len(0)?;
        self.file.rewind()?;
        self.received = 0;
        self.hasher = self.before.1.clone();
        Ok(())
    }
}

mod cohere;
mod custom;
pub use custom::{is_custom, Import, ImportLocation, Imported};

/// The model files on this computer.
pub struct Library {
    directory: PathBuf,
    custom: custom::Registry,
    downloads: Mutex<HashMap<&'static str, Download>>,
    context_changed: tokio::sync::Notify,
    http: reqwest::Client,
    /// The wait before an interrupted download goes on, doubled for each
    /// try that brings nothing new.
    retry_wait: Duration,
    /// Told when a download starts, moves on or ends, and when a model goes.
    changes: Changes,
}

impl Library {
    /// A library nobody follows.
    #[cfg(test)]
    pub fn new(home: &Home) -> Self {
        Self::watched(home, Changes::default())
    }

    /// A library that tells `changes` what happens to its models.
    pub fn watched(home: &Home, changes: Changes) -> Self {
        Self {
            changes,
            directory: home.file("models"),
            custom: custom::Registry::open(home),
            downloads: Mutex::new(HashMap::new()),
            context_changed: tokio::sync::Notify::new(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default(),
            retry_wait: Duration::from_secs(1),
        }
    }

    fn offered(&self) -> impl Iterator<Item = Arc<ModelFile>> + '_ {
        catalogue()
            .models
            .iter()
            .filter(|m| !is_custom(m.id))
            .cloned()
            .map(|mut model| {
                if model.id == cohere::ID && self.context_ready(&model) {
                    Arc::make_mut(&mut model).vocabulary = true;
                }
                model
            })
            .chain(self.custom.models())
    }

    fn find(&self, id: &str) -> Result<Arc<ModelFile>, ServerError> {
        self.offered()
            .find(|model| model.id == id)
            .ok_or_else(|| unknown(id))
    }

    /// Removes everything in the models folder that no model of the
    /// catalogue uses: the files of models it no longer lists, and what a
    /// download left behind. Only a model's file or folder, the device note
    /// beside it, and a download that can go on, stay. Run at start, before
    /// any download begins.
    pub fn remove_unlisted(&self) {
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return;
        };
        let mut kept: HashSet<String> = catalogue()
            .offered()
            .flat_map(|model| [model.file.clone(), format!("{}.device", model.file)])
            .collect();
        if let Some(model) = catalogue().speech_model(cohere::ID) {
            if self.path(model).is_file() {
                kept.insert(format!("{}.{}", model.file, cohere::EXTENSION));
            }
        }
        kept.extend(
            catalogue()
                .offered()
                .filter(|model| model.storage == Storage::File)
                .map(|model| format!("{}.partial", model.file)),
        );
        for entry in entries.flatten() {
            if kept.contains(&*entry.file_name().to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match removed {
                Ok(()) => log::info!("Removed {}, which no model uses", path.display()),
                Err(error) => log::warn!("{} could not be removed: {error}", path.display()),
            }
        }
    }

    /// Removes the partial files of listed models that are installed, or too
    /// old to go on from, and nothing else. Run at start.
    pub fn remove_old_partials(&self) {
        let files = catalogue().offered().filter(|m| m.storage == Storage::File);
        for model in files {
            let modified = self.partial(model).metadata().and_then(|m| m.modified());
            // A time in the future, after a change of the clock, is recent.
            let old = modified.is_ok_and(|at| at.elapsed().unwrap_or_default() > PARTIAL_KEPT_FOR);
            if old || self.path(model).is_file() {
                self.remove_partial(model);
            }
        }
    }

    /// Removes what a download of `model` left, unless another program is
    /// downloading it.
    fn remove_partial(&self, model: &ModelFile) {
        let partial = self.partial(model);
        // Windows opens no folder, and has no folder models to share.
        let in_use = std::fs::File::open(&partial).is_ok_and(|file| claim(&file).is_err());
        if !in_use {
            let _ = model.storage.remove(&partial);
        }
    }

    /// The model of `kind` named `id`.
    pub fn model(&self, id: &str, kind: ModelKind) -> Result<Arc<ModelFile>, ServerError> {
        self.find(id)
            .ok()
            .filter(|model| model.kind == kind)
            .ok_or_else(|| unknown(id))
    }

    /// Where `model`'s file or folder is, when it is downloaded.
    pub fn installed(&self, model: &ModelFile) -> Result<PathBuf, ServerError> {
        let path = self.path(model);
        if model.storage.holds(&path) {
            Ok(path)
        } else {
            Err(ServerError::new(
                Problem::NotInstalled,
                format!("{} is not downloaded on the server", model.name),
            ))
        }
    }

    /// Puts something at a speech model's place, so it counts as downloaded.
    #[cfg(test)]
    pub fn pretend_installed(&self, id: &str) {
        let model = self.model(id, ModelKind::Speech).unwrap();
        let path = self.path(&model);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        match model.storage {
            Storage::File => std::fs::write(path, b"model").unwrap(),
            Storage::Folder => std::fs::create_dir(path).unwrap(),
        }
    }

    fn path(&self, model: &ModelFile) -> PathBuf {
        if is_custom(model.id) {
            return self.custom.path(model.id);
        }
        self.directory.join(&model.file)
    }

    /// Where the device chosen for a speech model is saved (see
    /// `speech_device.rs`). It is removed with the model.
    #[cfg(not(target_os = "macos"))]
    pub fn device_choice(&self, model: &ModelFile) -> PathBuf {
        self.note(model, "device")
    }

    /// A small file kept beside `model`'s file. A download in progress is
    /// kept there too, as the model is: a file or a folder.
    fn note(&self, model: &ModelFile, kind: &str) -> PathBuf {
        if is_custom(model.id) {
            return self.custom.path(model.id).with_extension(kind);
        }
        self.directory.join(format!("{}.{kind}", model.file))
    }

    fn partial(&self, model: &ModelFile) -> PathBuf {
        self.note(model, "partial")
    }

    pub fn statuses(&self) -> Vec<ModelStatus> {
        let downloads = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
        // An app-managed server shows no model as new or retiring: its list
        // changes only with the app.
        let catalogue = catalogue();
        let app_managed = catalogue.app_managed;
        let since = (!app_managed).then(|| day(NEW_FOR_DAYS));
        self.offered()
            .map(|model| ModelStatus {
                installed: model.storage.holds(&self.path(&model)),
                downloading: downloads.get(model.id).map(|download| download.progress),
                preparing: false,
                retires: model.retires.clone().filter(|_| !app_managed),
                new: since
                    .as_deref()
                    .zip(model.added.as_deref())
                    .is_some_and(|(since, added)| added > since),
                model,
            })
            .collect()
    }

    /// Starts downloading a model; `statuses` reports how far it is. Nothing
    /// happens when it is installed or already downloading.
    pub fn start_download(self: &Arc<Self>, id: &str) -> Result<(), ServerError> {
        let model = self.find(id)?;
        if model.storage.holds(&self.path(&model)) {
            return Ok(());
        }
        if is_custom(id) {
            return Err(unknown(id));
        }
        self.start(model);
        Ok(())
    }

    fn start(self: &Arc<Self>, model: Arc<ModelFile>) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(tokio::sync::Notify::new());
        {
            let mut downloads = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
            if downloads.contains_key(model.id) {
                return;
            }
            let left = std::fs::metadata(self.partial(&model)).map_or(0, |left| left.len());
            downloads.insert(
                model.id,
                Download {
                    progress: progress(&model, left),
                    cancelled: Arc::clone(&cancelled),
                    cancel: Arc::clone(&cancel),
                },
            );
        }
        self.changes.tell();
        let library = Arc::clone(self);
        tokio::spawn(async move {
            // The fetch first: it sees whether another program has the file.
            let fetched = tokio::select! {
                biased;
                fetched = library.fetch(&model, &cancelled) => fetched,
                () = cancel.notified() => Err(anyhow::anyhow!("download cancelled")),
            };
            // Under the lock: a removal either finds the download to cancel
            // or the partial file to remove.
            let mut downloads = library.downloads.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(error) = fetched {
                if model.storage == Storage::Folder {
                    library.remove_partial(&model);
                } else if !error.is::<Interrupted>() {
                    let _ = model.storage.remove(&library.partial(&model));
                }
                if !cancelled.load(Ordering::Relaxed) {
                    log::warn!("{} could not be downloaded: {error:#}", model.name);
                }
            }
            downloads.remove(model.id);
            drop(downloads);
            library.changes.tell();
        });
    }

    async fn fetch(&self, model: &ModelFile, cancelled: &Arc<AtomicBool>) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.directory)?;
        let partial = self.partial(model);
        let mut held = None;
        let mut resumed = false;
        match model.storage {
            Storage::File => resumed = std::fs::metadata(&partial).is_ok_and(|m| m.len() > 0),
            Storage::Folder => {
                // A folder starts over: the sizes of its files are not known.
                self.remove_partial(model);
                std::fs::create_dir_all(&partial)?;
                held = std::fs::File::open(&partial).ok();
                held.as_ref().map_or(Ok(()), claim)?;
            }
        }
        let mut intact = self.fetch_files(model, cancelled).await?;
        if !intact && resumed {
            // What it went on from may have been damaged, or of another
            // file: once more, from nothing.
            model.storage.remove(&partial)?;
            intact = self.fetch_files(model, cancelled).await?;
        }
        anyhow::ensure!(intact, "the download failed its checksum");
        // Under the downloads' lock, which a removal takes to cancel: a
        // removal either stops this install or finds the file to remove.
        let _downloads = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(!cancelled.load(Ordering::Relaxed), "download cancelled");
        // Another program may have removed the file, and begun its own there.
        if model.storage == Storage::File && std::fs::metadata(&partial)?.len() != model.bytes {
            return Err(anyhow::anyhow!("another program is downloading it").context(Interrupted));
        }
        // A loaded model's file is mapped: replace it by rename, never rewrite it.
        std::fs::rename(&partial, self.path(model))?;
        drop(held);
        if model.id == cohere::ID {
            self.context_changed.notify_one();
        }
        Ok(())
    }

    /// Downloads what the partial file or folder of `model` lacks. Whether
    /// it then has the right size and checksum.
    async fn fetch_files(
        &self,
        model: &ModelFile,
        cancelled: &Arc<AtomicBool>,
    ) -> anyhow::Result<bool> {
        use anyhow::Context;

        let partial = self.partial(model);
        // Each file: where it comes from, where it goes, and its size.
        let files: Vec<(String, PathBuf, Option<u64>)> = match model.storage {
            Storage::File => vec![(model.url.clone(), partial, Some(model.bytes))],
            Storage::Folder => coreml_files(&model.url)
                .into_iter()
                .map(|(url, inside)| (url, partial.join(inside), None))
                .collect(),
        };
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        for (url, path, bytes) in files {
            std::fs::create_dir_all(path.parent().context("a file has a folder")?)?;
            let file = std::fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            claim(&file)?;
            let part = Part {
                file,
                bytes,
                received: 0,
                hasher: hasher.clone(),
                before: (received, hasher),
            };
            let stop = Arc::clone(cancelled);
            let mut part = tokio::task::spawn_blocking(move || part.read_back(&stop)).await??;
            // A try that starts over brings nothing new until it is past this.
            let mut furthest = part.received;
            let mut fruitless = 0;
            while part.bytes != Some(part.received) {
                let Err(error) = self.receive(model, &url, &mut part).await else {
                    break;
                };
                if part.received > furthest {
                    furthest = part.received;
                    fruitless = 0;
                }
                let http = error.downcast_ref::<reqwest::Error>();
                let timed_out = http.is_some_and(reqwest::Error::is_timeout);
                fruitless += if timed_out { TIMED_OUT_TRIES } else { 1 };
                if !error.is::<Interrupted>() || fruitless >= FRUITLESS_TRIES {
                    return Err(error);
                }
                tokio::time::sleep(self.retry_wait * 2u32.pow(fruitless - 1)).await;
            }
            part.file.sync_all()?;
            received += part.received;
            hasher = part.hasher;
        }
        Ok(received == model.bytes && format!("{:x}", hasher.finalize()) == model.sha256)
    }

    /// Asks once for what `part` lacks, and adds what comes. When the server
    /// does not go on from there, the part starts over.
    async fn receive(&self, model: &ModelFile, url: &str, part: &mut Part) -> anyhow::Result<()> {
        use anyhow::Context;
        use reqwest::{header, StatusCode};
        use std::io::Write;

        let mut request = self.http.get(url);
        if part.received > 0 {
            request = request.header(header::RANGE, format!("bytes={}-", part.received));
        }
        let response = request.send().await.context(Interrupted)?;
        let status = response.status();
        if part.received > 0 {
            let range = response.headers().get(header::CONTENT_RANGE);
            let range = range.and_then(|range| range.to_str().ok()).unwrap_or("");
            let goes_on = range.starts_with(&format!("bytes {}-", part.received))
                && part
                    .bytes
                    .is_some_and(|bytes| range.ends_with(&format!("/{bytes}")));
            match status {
                StatusCode::PARTIAL_CONTENT if goes_on => {}
                StatusCode::OK => part.restart()?,
                StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {
                    part.restart()?;
                    return Err(anyhow::anyhow!("the server could not go on").context(Interrupted));
                }
                _ => {}
            }
        }
        let response = match response.error_for_status() {
            Err(error)
                if status.is_server_error()
                    || status == StatusCode::REQUEST_TIMEOUT
                    || status == StatusCode::TOO_MANY_REQUESTS =>
            {
                return Err(error).context(Interrupted);
            }
            response => response.with_context(|| format!("download {}", model.name))?,
        };
        if let Some(length) = response.content_length() {
            let bytes = *part.bytes.get_or_insert(length);
            anyhow::ensure!(part.received + length == bytes, "the file has another size");
        }
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context(Interrupted)?;
            let received = part.received + chunk.len() as u64;
            anyhow::ensure!(
                part.bytes.is_none_or(|bytes| received <= bytes),
                "the file is larger than it should be"
            );
            part.file.write_all(&chunk)?;
            part.hasher.update(&chunk);
            part.received = received;
            if let Some(download) = self
                .downloads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(model.id)
            {
                download.progress = progress(model, part.before.0 + received);
            }
            self.changes.tell();
        }
        if part.bytes.is_some_and(|bytes| part.received < bytes) {
            return Err(anyhow::anyhow!("the download was incomplete").context(Interrupted));
        }
        Ok(())
    }

    /// Removes a model's file or folder, and stops its download if one is
    /// running. The caller unloads the model first.
    pub fn remove(&self, id: &str) -> Result<(), ServerError> {
        let model = self.find(id)?;
        let downloads = self.downloads.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(download) = downloads.get(model.id) {
            download.cancelled.store(true, Ordering::Relaxed);
            download.cancel.notify_one();
        } else {
            self.remove_partial(&model);
        }
        if is_custom(id) {
            self.custom.remove(id)?;
            self.changes.tell();
            return Ok(());
        }
        if model.id == cohere::ID {
            let _ = std::fs::remove_file(self.note(&model, cohere::EXTENSION));
        }
        let _ = std::fs::remove_file(self.note(&model, "device"));
        self.changes.tell();
        let removed = model.storage.remove(&self.path(&model));
        if model.id == cohere::ID {
            self.context_changed.notify_one();
        }
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(
                ServerError::upstream(format!("{} could not be removed: {error}", model.name)),
            ),
            _ => Ok(()),
        }
    }
}

/// How far a download of `model` is that has `received` bytes.
fn progress(model: &ModelFile, received: u64) -> f64 {
    (received as f64 / model.bytes as f64).clamp(0.0, 0.99)
}

fn unknown(id: &str) -> ServerError {
    ServerError::new(Problem::UnknownModel, format!("no model is named {id:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_files_of_listed_models_stay() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(&Home::at(dir.path()));
        // Nothing to remove, not even a folder, is no error.
        library.remove_unlisted();
        let models = dir.path().join("models");
        std::fs::create_dir_all(models.join("fluid-speech-mini-coreml/Encoder.mlmodelc")).unwrap();
        let s1_mini = library.model("s1_mini", ModelKind::Text).unwrap();
        let kept = [s1_mini.file.clone(), format!("{}.device", s1_mini.file)];
        for file in kept.iter().map(String::as_str).chain([
            "fluid-speech-mini-q4k.gguf",
            "fluid-speech-mini-q4k.gguf.device",
            "s1-asr-cleanup-v1.0-Q4_K_M.gguf",
            "s1-asr-cleanup-v1.0-Q4_K_M.gguf.partial",
        ]) {
            std::fs::write(models.join(file), b"model").unwrap();
        }
        library.remove_unlisted();
        let mut left: Vec<String> = std::fs::read_dir(&models)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, kept);
    }

    /// What a [`Host`] does with one request.
    #[derive(Clone, Copy)]
    enum Reply {
        /// Sends what is asked for, and drops the connection after so many bytes.
        Drop(usize),
        /// Sends the whole file, whatever part was asked for.
        Whole,
        /// Sends the part asked for, and calls it another one.
        WrongRange,
        Status(u16),
        /// Sends so many bytes, then nothing more, and never hangs up.
        Stall(usize),
    }

    /// A file host on this computer that has `file`, and does with each
    /// request what `replies` says next; then it sends what is asked for.
    struct Host {
        url: String,
        /// The first byte each request asked for.
        asked: Arc<Mutex<Vec<usize>>>,
    }

    async fn host(file: Vec<u8>, replies: impl IntoIterator<Item = Reply>) -> Host {
        use axum::body::{Body, Bytes};
        use axum::http::{header, HeaderMap, Response};

        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let replies = Arc::new(Mutex::new(
            replies.into_iter().collect::<Vec<_>>().into_iter(),
        ));
        let answer = move |headers: HeaderMap| {
            let from = headers.get(header::RANGE).map_or(0, |range| {
                let range = range.to_str().unwrap().strip_prefix("bytes=").unwrap();
                range.strip_suffix('-').unwrap().parse().unwrap()
            });
            log.lock().unwrap().push(from);
            let reply = replies.lock().unwrap().next();
            let file = file.clone();
            async move {
                let part = |from: usize, named: usize| {
                    let response =
                        Response::builder().header(header::CONTENT_LENGTH, file.len() - from);
                    if named == 0 {
                        return response;
                    }
                    let range = format!("bytes {named}-{}/{}", file.len() - 1, file.len());
                    response.status(206).header(header::CONTENT_RANGE, range)
                };
                let rest = |from: usize| Body::from(file[from..].to_vec());
                match reply {
                    _ if from >= file.len() => Response::builder().status(416).body(Body::empty()),
                    None => part(from, from).body(rest(from)),
                    Some(Reply::Whole) => part(0, 0).body(rest(0)),
                    Some(Reply::WrongRange) => part(from, from + 1).body(rest(from)),
                    Some(Reply::Status(status)) => {
                        Response::builder().status(status).body(Body::empty())
                    }
                    Some(Reply::Stall(after)) => {
                        let sent = Bytes::from(file[from..from + after].to_vec());
                        let sent = futures_util::stream::once(async { std::io::Result::Ok(sent) });
                        let silence = futures_util::stream::pending();
                        part(from, from).body(Body::from_stream(sent.chain(silence)))
                    }
                    Some(Reply::Drop(after)) => {
                        let sent = Bytes::from(file[from..file.len().min(from + after)].to_vec());
                        let sent = futures_util::stream::once(async { Ok(sent) });
                        let dropped = futures_util::stream::once(async {
                            // Let what was sent arrive first.
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            Err(std::io::Error::other("dropped"))
                        });
                        part(from, from).body(Body::from_stream(sent.chain(dropped)))
                    }
                }
                .unwrap()
            }
        };
        let app = axum::Router::new().fallback(answer);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/model", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Host { url, asked }
    }

    impl Host {
        fn asked(&self) -> Vec<usize> {
            self.asked.lock().unwrap().clone()
        }
    }

    const FILE: &[u8] = b"0123456789abcdefghij";

    /// A library that retries at once, and a model whose file is [`FILE`].
    fn downloads(dir: &Path, host: &Host) -> (Arc<Library>, Arc<ModelFile>) {
        let mut library = Library::new(&Home::at(dir));
        library.retry_wait = Duration::from_millis(1);
        std::fs::create_dir_all(&library.directory).unwrap();
        let mut model = (*library.find("s1_mini").unwrap()).clone();
        model.url = host.url.clone();
        model.bytes = FILE.len() as u64;
        model.sha256 = format!("{:x}", Sha256::digest(FILE));
        (Arc::new(library), Arc::new(model))
    }

    /// Starts the download and waits for its end. Whether the model is there.
    async fn finish(library: &Arc<Library>, model: &Arc<ModelFile>) -> bool {
        library.start(Arc::clone(model));
        ended(library).await;
        let installed = std::fs::read(library.path(model)).ok();
        assert!(installed.as_deref().is_none_or(|file| file == FILE));
        installed.is_some()
    }

    async fn ended(library: &Library) {
        let end = async {
            while !library.downloads.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), end)
            .await
            .unwrap();
    }

    /// Downloads [`FILE`] from a host that has `file`, with `left` in the
    /// partial file. Whether it was installed, where each request started,
    /// and whether a partial file stays.
    async fn download(
        file: &[u8],
        left: &[u8],
        replies: impl IntoIterator<Item = Reply>,
    ) -> (bool, Vec<usize>, bool) {
        let dir = tempfile::tempdir().unwrap();
        let host = host(file.to_vec(), replies).await;
        let (library, model) = downloads(dir.path(), &host);
        if !left.is_empty() {
            std::fs::write(library.partial(&model), left).unwrap();
        }
        let installed = finish(&library, &model).await;
        (installed, host.asked(), library.partial(&model).exists())
    }

    #[tokio::test]
    async fn a_dropped_download_goes_on_from_where_it_was() {
        // More drops than fruitless tries: each one brought something.
        let drops = [Reply::Drop(2); 8];
        let asked = vec![0, 2, 4, 6, 8, 10, 12, 14, 16];
        assert_eq!(download(FILE, b"", drops).await, (true, asked, false));
        // As does one that an earlier server left, whole or not.
        assert_eq!(download(FILE, &FILE[..7], []).await, (true, vec![7], false));
        assert_eq!(download(FILE, FILE, []).await, (true, vec![], false));
    }

    #[tokio::test]
    async fn a_host_that_does_not_go_on_starts_the_file_over() {
        use Reply::*;
        let left = &FILE[..7];
        assert_eq!(download(FILE, left, [Whole]).await, (true, vec![7], false));
        for refusal in [WrongRange, Status(416)] {
            assert_eq!(
                download(FILE, left, [refusal]).await,
                (true, vec![7, 0], false)
            );
        }
        // The file there is now shorter than what was left, or another one.
        assert_eq!(
            download(b"short", left, []).await,
            (false, vec![7, 0], false)
        );
        assert_eq!(
            download(b"0123456789ABCDEFGHIJ", left, []).await,
            (false, vec![7, 0], false)
        );
    }

    #[tokio::test]
    async fn a_damaged_partial_file_starts_over_once() {
        let mut long = FILE.to_vec();
        long.push(b'!');
        assert_eq!(
            download(FILE, b"012X456", []).await,
            (true, vec![7, 0], false)
        );
        assert_eq!(
            download(FILE, &[b'X'; 20], []).await,
            (true, vec![0], false)
        );
        assert_eq!(download(FILE, &long, []).await, (true, vec![0], false));
        // A bad file that came in one piece is not asked for again.
        assert_eq!(
            download(&[b'X'; 20], b"", []).await,
            (false, vec![0], false)
        );
        assert_eq!(download(&long, b"", []).await, (false, vec![0], false));
    }

    #[tokio::test]
    async fn a_download_gives_up_when_nothing_new_comes() {
        use Reply::*;
        for status in [404, 403] {
            let gone = download(FILE, &FILE[..7], [Status(status)]).await;
            assert_eq!(gone, (false, vec![7], false));
        }
        // What came is kept for the next time.
        let busy = download(FILE, &FILE[..7], [Status(503); 5]).await;
        assert_eq!(busy, (false, vec![7; 5], true));
        let recovers = download(FILE, b"", [Status(503), Status(429), Drop(5), Status(500)]).await;
        assert_eq!(recovers, (true, vec![0, 0, 0, 5, 5], false));
        // Bytes that came before are nothing new.
        let mut replies = vec![Drop(5)];
        replies.extend([Status(416), Drop(5)].repeat(9));
        let (installed, asked, _) = download(FILE, b"", replies).await;
        assert!(!installed && asked.len() == 5, "{asked:?}");
    }

    #[tokio::test]
    async fn a_silent_host_is_given_up_on_sooner_and_a_pause_is_not() {
        // Every try is silent, or sends a little and then pauses, as a
        // connection from before the computer slept does.
        for (sends, tries, installs) in [(0, 2, false), (2, 7, true)] {
            let dir = tempfile::tempdir().unwrap();
            let host = host(FILE.to_vec(), [Reply::Stall(sends); 6]).await;
            let (library, model) = downloads(dir.path(), &host);
            let mut library = Arc::into_inner(library).unwrap();
            library.http = reqwest::Client::builder()
                .read_timeout(Duration::from_millis(200))
                .build()
                .unwrap();
            let library = Arc::new(library);
            std::fs::write(library.partial(&model), &FILE[..7]).unwrap();
            assert_eq!(finish(&library, &model).await, installs);
            assert_eq!(host.asked().len(), tries);
            assert_eq!(library.partial(&model).exists(), !installs);
        }
    }

    /// A full disk, here a file that cannot be written, is no reason to ask
    /// again: the download fails, and does not keep the space.
    #[tokio::test]
    async fn a_failed_write_ends_the_download() {
        let dir = tempfile::tempdir().unwrap();
        let host = host(FILE.to_vec(), []).await;
        let (library, model) = downloads(dir.path(), &host);
        let partial = library.partial(&model);
        std::fs::write(&partial, b"").unwrap();
        let mut part = Part {
            file: std::fs::File::open(&partial).unwrap(),
            bytes: Some(model.bytes),
            received: 0,
            hasher: Sha256::new(),
            before: (0, Sha256::new()),
        };
        let error = library.receive(&model, &host.url, &mut part).await;
        assert!(!error.unwrap_err().is::<Interrupted>());
    }

    #[test]
    fn a_standalone_start_removes_only_old_partial_files() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(&Home::at(dir.path()));
        std::fs::create_dir_all(&library.directory).unwrap();
        let [recent, old, busy] = ["s1_mini", "emberon_2", "minidictate_01"]
            .map(|id| library.partial(&library.model(id, ModelKind::Text).unwrap()));
        let model = library.path(&library.model("qwen3_asr", ModelKind::Speech).unwrap());
        let others = ["mine.gguf.partial", "mine.gguf"].map(|name| library.directory.join(name));
        let long_ago = std::time::SystemTime::now() - PARTIAL_KEPT_FOR * 2;
        for path in [&recent, &old, &busy, &model].into_iter().chain(&others) {
            let file = std::fs::File::create(path).unwrap();
            if path != &recent {
                file.set_modified(long_ago).unwrap();
            }
        }
        let download = std::fs::File::open(&busy).unwrap();
        download.lock().unwrap();
        library.remove_old_partials();
        assert!(!old.exists());
        for kept in [&recent, &busy, &model].into_iter().chain(&others) {
            assert!(kept.exists(), "{}", kept.display());
        }
    }

    #[tokio::test]
    async fn a_cancel_does_not_wait_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // While the host is silent, then during the wait for another try.
        let host = host(FILE.to_vec(), [Reply::Stall(0), Reply::Status(503)]).await;
        let (library, model) = downloads(dir.path(), &host);
        let mut library = Arc::into_inner(library).unwrap();
        library.retry_wait = Duration::from_secs(60);
        let library = Arc::new(library);
        for tries in 1..=2 {
            std::fs::write(library.partial(&model), &FILE[..10]).unwrap();
            library.start(Arc::clone(&model));
            // How far it was shows at once, and a second start changes nothing.
            library.start(Arc::clone(&model));
            let progress = library.downloads.lock().unwrap()[model.id].progress;
            assert_eq!(progress, 0.5);
            while host.asked().len() < tries {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            let asked = std::time::Instant::now();
            library.remove(model.id).unwrap();
            ended(&library).await;
            assert!(asked.elapsed() < Duration::from_secs(2));
            assert!(!library.partial(&model).exists() && !library.path(&model).exists());
        }
        assert_eq!(host.asked(), [10, 10]);
        // With no download running, a removal takes what one left.
        std::fs::write(library.partial(&model), b"left").unwrap();
        library.remove(model.id).unwrap();
        assert!(!library.partial(&model).exists());
    }

    #[tokio::test]
    async fn two_programs_do_not_share_a_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let host = host(FILE.to_vec(), []).await;
        let (library, model) = downloads(dir.path(), &host);
        let partial = library.partial(&model);
        std::fs::write(&partial, &FILE[..7]).unwrap();
        let other = std::fs::File::open(&partial).unwrap();
        other.lock().unwrap();
        assert!(!finish(&library, &model).await);
        assert!(host.asked().is_empty());
        // Nor does a removal here take it from the other.
        library.remove(model.id).unwrap();
        assert!(partial.exists());
        other.unlock().unwrap();
        assert_eq!(std::fs::read(&partial).unwrap(), &FILE[..7]);
        assert!(finish(&library, &model).await);
    }

    /// A folder is locked where folders can be opened: not on Windows, which
    /// has no folder models.
    #[cfg(unix)]
    #[tokio::test]
    async fn two_programs_do_not_share_a_partial_folder() {
        let dir = tempfile::tempdir().unwrap();
        let host = host(FILE.to_vec(), []).await;
        let (library, model) = downloads(dir.path(), &host);
        let mut folder = (*model).clone();
        folder.storage = Storage::Folder;
        let folder = Arc::new(folder);
        let partial = library.partial(&folder);
        std::fs::create_dir_all(partial.join("theirs")).unwrap();
        let other = std::fs::File::open(&partial).unwrap();
        other.lock().unwrap();
        library.start(Arc::clone(&folder));
        ended(&library).await;
        assert!(host.asked().is_empty() && partial.join("theirs").exists());
    }

    #[tokio::test]
    async fn a_folders_files_go_on_too() {
        let dir = tempfile::tempdir().unwrap();
        let host = host(FILE.to_vec(), [Reply::Drop(5), Reply::Drop(5)]).await;
        let (library, model) = downloads(dir.path(), &host);
        let mut folder = (*model).clone();
        folder.storage = Storage::Folder;
        folder.bytes = 24 * FILE.len() as u64;
        folder.sha256 = format!("{:x}", Sha256::digest(FILE.repeat(24)));
        let folder = Arc::new(folder);
        // Of a folder left by an earlier server, no file is known to be whole.
        std::fs::create_dir_all(library.partial(&folder).join("old")).unwrap();
        library.start(Arc::clone(&folder));
        ended(&library).await;
        assert!(library
            .path(&folder)
            .join("Encoder.mlmodelc/model.mil")
            .is_file());
        assert!(!library.path(&folder).join("old").exists());
        assert_eq!(host.asked()[..4], [0, 5, 10, 0]);
        assert_eq!(host.asked().len(), 26);
    }

    #[test]
    fn a_start_keeps_only_downloads_that_can_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(&Home::at(dir.path()));
        std::fs::create_dir_all(&library.directory).unwrap();
        let [recent, installed, old] = ["s1_mini", "emberon_2", "minidictate_01"]
            .map(|id| library.model(id, ModelKind::Text).unwrap());
        for model in [&recent, &installed, &old] {
            std::fs::write(library.partial(model), b"part").unwrap();
        }
        std::fs::write(library.path(&installed), b"model").unwrap();
        let long_ago = std::time::SystemTime::now() - PARTIAL_KEPT_FOR * 2;
        let file = std::fs::File::options()
            .write(true)
            .open(library.partial(&old));
        file.unwrap().set_modified(long_ago).unwrap();
        let unknown = library.directory.join("gone.gguf.partial");
        std::fs::write(&unknown, b"part").unwrap();
        library.remove_old_partials();
        library.remove_unlisted();
        assert!(library.partial(&recent).exists() && library.path(&installed).exists());
        for gone in [library.partial(&installed), library.partial(&old), unknown] {
            assert!(!gone.exists(), "{}", gone.display());
        }
    }

    #[test]
    fn a_model_is_found_only_as_the_kind_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(&Home::at(dir.path()));
        assert!(library.model("fluid_speech_pro", ModelKind::Speech).is_ok());
        let wrong_kind = library.model("fluid_speech_pro", ModelKind::Text);
        assert_eq!(wrong_kind.err().unwrap().problem, Problem::UnknownModel);
        // Nothing is downloaded in an empty home.
        let model = library.model("s1_mini", ModelKind::Text).unwrap();
        assert_eq!(
            library.installed(&model).unwrap_err().problem,
            Problem::NotInstalled
        );
        assert!(library.statuses().iter().all(|model| !model.installed));
        library.remove("s1_mini").unwrap();
    }

    #[test]
    fn what_sits_at_a_models_place_is_the_model_only_when_kept_as_the_model_is() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(&Home::at(dir.path()));
        let installed = |id: &str| {
            let statuses = library.statuses();
            let status = statuses.iter().find(|status| status.id == id);
            status.unwrap().installed
        };
        // A folder at a file's place is not the model, and stays.
        let model = library.model("s1_mini", ModelKind::Text).unwrap();
        assert_eq!(model.storage, Storage::File);
        let place = library.path(&model);
        std::fs::create_dir_all(place.join("kept")).unwrap();
        assert!(!installed("s1_mini") && library.installed(&model).is_err());
        library.remove("s1_mini").unwrap();
        assert!(place.join("kept").is_dir());
        // The file is the model, and goes.
        std::fs::remove_dir_all(&place).unwrap();
        std::fs::write(&place, b"model").unwrap();
        assert!(installed("s1_mini"));
        library.remove("s1_mini").unwrap();
        assert!(!place.exists());

        // On a Mac a Fluid Speech model is a CoreML folder; elsewhere a file.
        let model = library
            .model("fluid_speech_pro", ModelKind::Speech)
            .unwrap();
        let place = library.path(&model);
        if cfg!(target_os = "macos") {
            assert_eq!(model.storage, Storage::Folder);
            assert!(place.ends_with("fluid-speech-pro-coreml"));
            assert_eq!(coreml_files(&model.url).len(), 24);
            std::fs::write(&place, b"not a package").unwrap();
            assert!(!installed("fluid_speech_pro"));
            library.remove("fluid_speech_pro").unwrap();
            assert!(place.is_file());
            std::fs::remove_file(&place).unwrap();
            std::fs::create_dir_all(place.join("Encoder.mlmodelc")).unwrap();
            assert_eq!(library.installed(&model).unwrap(), place);
            library.remove("fluid_speech_pro").unwrap();
            assert!(!place.exists());
        } else {
            assert_eq!(model.storage, Storage::File);
        }
    }

    #[test]
    fn the_built_in_catalogue_is_valid_and_its_meters_have_five_dots() {
        let built_in = include_str!("catalogue.json");
        let raw: serde_json::Value = serde_json::from_str(built_in).unwrap();
        let models = &super::built_in().models;
        // Every model it lists runs here.
        assert_eq!(models.len(), raw["models"].as_array().unwrap().len());
        for model in models {
            let dots = model.meters.iter().filter_map(|meter| match meter.value {
                MeterValue::Dots(dots) => Some(dots),
                _ => None,
            });
            assert!(dots.max().unwrap_or(0) <= 5, "{}", model.id);
            let speech = model.kind == ModelKind::Speech;
            assert_eq!(speech, !model.languages.is_empty(), "{}", model.id);
        }
        // An app-managed server can use it too.
        assert!(Catalogue::read_for(built_in, true).is_ok());
        for model in raw["models"].as_array().unwrap() {
            if let Some(package) = model.get("coreml") {
                assert_eq!(package["sha256"].as_str().unwrap().len(), 64);
                assert!(package["folder"].as_str().unwrap().ends_with("-coreml"));
            }
        }
    }

    /// A newer catalogue may list models of families this server does not
    /// run: they are left out. One that lists a model twice, or recommends
    /// none, is not used at all.
    #[test]
    fn a_catalogue_keeps_the_models_this_server_runs() {
        let mut raw: serde_json::Value =
            serde_json::from_str(include_str!("catalogue.json")).unwrap();
        let models = raw["models"].as_array_mut().unwrap();
        let mut future = models[0].clone();
        future["id"] = "from_the_future".into();
        future["family"] = "a_new_family".into();
        models.push(future);
        let read = Catalogue::read(&raw.to_string()).unwrap();
        assert!(read
            .models
            .iter()
            .all(|model| model.id != "from_the_future"));
        assert!(read.speech_model("cohere_transcribe_2_nano").is_some());

        let mut twice = raw.clone();
        let first = twice["models"][0].clone();
        twice["models"].as_array_mut().unwrap().push(first);
        assert!(Catalogue::read(&twice.to_string()).is_err());

        let mut unpinned = raw.clone();
        unpinned["models"][0]["url"] = "http://example.com/model.gguf".into();
        assert!(Catalogue::read(&unpinned.to_string()).is_err());

        let mut escaping = raw.clone();
        escaping["models"][0]["file"] = "../config.json".into();
        assert!(Catalogue::read(&escaping.to_string()).is_err());

        let mut none_recommended = raw;
        for model in none_recommended["models"].as_array_mut().unwrap() {
            model["recommended"] = false.into();
        }
        assert!(Catalogue::read(&none_recommended.to_string()).is_err());
    }

    /// The built-in catalogue as JSON, and its entry for model `id`.
    fn raw_built_in() -> serde_json::Value {
        serde_json::from_str(include_str!("catalogue.json")).unwrap()
    }

    fn entry<'a>(raw: &'a mut serde_json::Value, id: &str) -> &'a mut serde_json::Value {
        let models = raw["models"].as_array_mut().unwrap();
        models.iter_mut().find(|model| model["id"] == id).unwrap()
    }

    #[test]
    fn days_are_dates_as_the_calendar_has_them() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(11_016), "2000-02-29");
        assert_eq!(date(-1), "1969-12-31");
        assert!(is_day(&day(0)) && day(0) > day(1));
        assert!(!is_day("2027-1-01") && !is_day("2027/01/01"));
    }

    #[test]
    fn a_retirement_date_does_not_disable_a_model() {
        let mut raw = raw_built_in();
        entry(&mut raw, "fluid_speech_pro")["retires"] = "2000-01-01".into();
        entry(&mut raw, "fluid_speech_pro")["successor"] = "rumble_2_flash".into();
        entry(&mut raw, "emberon_2")["retires"] = "2000-01-01".into();
        for managed in [false, true] {
            let read = Catalogue::read_for(&raw.to_string(), managed).unwrap();
            let chosen = read.speech_model("fluid_speech_pro").unwrap();
            assert_eq!(
                serde_json::to_value(chosen).unwrap()["successor"],
                "rumble_2_flash"
            );
            assert!(read.text_model("emberon_2").is_some());
        }

        // A default never retires, and a day is YYYY-MM-DD.
        let mut retiring_default = raw_built_in();
        entry(&mut retiring_default, "cohere_transcribe_2_nano")["retires"] = "2999-01-01".into();
        assert!(Catalogue::read_for(&retiring_default.to_string(), false).is_err());
        let mut retiring_cleanup = raw_built_in();
        entry(&mut retiring_cleanup, "minidictate_01")["retires"] = "2999-01-01".into();
        assert!(Catalogue::read_for(&retiring_cleanup.to_string(), false).is_err());
        let mut odd_day = raw_built_in();
        entry(&mut odd_day, "qwen3_asr")["retires"] = "next week".into();
        assert!(Catalogue::read_for(&odd_day.to_string(), false).is_err());
    }

    /// A catalogue an app's feed still writes in its older form is read: a
    /// `talkmate` mark on a model and a `move` of the default are ignored.
    #[test]
    fn an_older_catalogue_form_is_read() {
        let mut raw = raw_built_in();
        entry(&mut raw, "s1_mini")["talkmate"] = true.into();
        raw["speech_default"]["move"] = 3.into();
        let read = Catalogue::read_for(&raw.to_string(), false).unwrap();
        assert_eq!(read.text_default(), "minidictate_01");
    }

    /// Each model's status says which models it is newer than, as a list,
    /// so an app can show it beside them.
    #[test]
    fn a_models_status_names_the_models_it_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let library = Library::new(&Home::at(dir.path()));
        for status in library.statuses() {
            let json = serde_json::to_value(&status).unwrap();
            assert!(json["replaces"].is_array(), "{}", status.id);
            assert!(json.get("talkmate").is_none(), "{}", status.id);
        }
    }

    /// In an app-managed server, a newer catalogue online only adds speech models:
    /// none built in goes or changes, and no default moves. Its new default
    /// is newer than the built-in one.
    #[test]
    fn an_online_catalogue_only_adds_models_to_an_app_managed_server() {
        let mut online = raw_built_in();
        // The online default may be a cleanup model the app no longer ships.
        entry(&mut online, "minidictate_01")["id"] = "old_cleanup".into();
        let mut third = entry(&mut online, "cohere_transcribe_2").clone();
        third["id"] = "cohere_transcribe_3".into();
        third["file"] = "cohere-transcribe-3.gguf".into();
        third["recommended"] = true.into();
        third["replaces"] = serde_json::json!(["cohere_transcribe_2"]);
        // Newer than the default, and than another model.
        let qwen = entry(&mut online, "qwen3_asr").clone();
        let mut smaller = qwen.clone();
        smaller["id"] = "qwen3_asr_small".into();
        smaller["file"] = "qwen3-asr-small.gguf".into();
        smaller["replaces"] = serde_json::json!(["cohere_transcribe_2_nano"]);
        let mut other = qwen;
        other["id"] = "qwen3_asr_2".into();
        other["file"] = "qwen3-asr-2.gguf".into();
        other["replaces"] = serde_json::json!(["qwen3_asr"]);
        entry(&mut online, "cohere_transcribe_2_nano")["recommended"] = false.into();
        let models = online["models"].as_array_mut().unwrap();
        models.retain(|model| model["id"] != "qwen3_asr");
        models.push(third);
        models.push(smaller);
        models.push(other);
        online["speech_default"]["model"] = "cohere_transcribe_3".into();
        online["version"] = 1000.into();
        online["model_manifest"] = serde_json::json!({"updated": "2027-05-01"});
        online["chat_instructions"] = serde_json::json!({"updated": "2027-05-02"});

        let merged = with_online_models(&online.to_string()).unwrap();
        assert!(merged.app_managed && merged.version == 1000);
        assert_eq!(
            merged.chat_instructions.as_ref().unwrap()["updated"],
            "2027-05-02"
        );
        assert_eq!(
            merged.model_manifest.as_ref().unwrap()["updated"],
            "2027-05-01"
        );
        assert_eq!(merged.speech_default.model, "cohere_transcribe_2_nano");
        assert_eq!(merged.text_default(), "minidictate_01");
        assert!(merged.text_model("old_cleanup").is_none());
        assert!(merged.newer("minidictate_01", ModelKind::Text).is_none());
        assert!(merged.speech_model("qwen3_asr").is_some());
        assert!(merged.speech_model("cohere_transcribe_3").is_some());
        // What each added model replaces, for the app to decide where it
        // shows it.
        let replaces = |id| &merged.speech_model(id).unwrap().replaces;
        assert_eq!(replaces("qwen3_asr_small"), &["cohere_transcribe_2_nano"]);
        assert_eq!(replaces("qwen3_asr_2"), &["qwen3_asr"]);
        let newer = |id| merged.newer(id, ModelKind::Speech).map(|model| model.id);
        assert_eq!(newer("cohere_transcribe_2"), Some("cohere_transcribe_3"));
        assert_eq!(
            newer("cohere_transcribe_2_nano"),
            Some("cohere_transcribe_3")
        );
        assert_eq!(newer("fluid_speech_pro"), None);
        let cleanup = merged.newer("s1_mini", ModelKind::Text).map(|m| m.id);
        assert_eq!(cleanup, Some("minidictate_01"));
        assert_eq!(
            merged.newer("emberon_2", ModelKind::Text).map(|m| m.id),
            None
        );
    }

    /// MiniDictate 01 is the cleanup model a new user gets, and newer than
    /// S1-mini. S1-mini stays offered: its retirement is only a day that
    /// clients see, with the model to offer instead.
    #[test]
    fn minidictate_01_is_the_default_and_s1_mini_stays_until_it_retires() {
        for managed in [false, true] {
            let read = Catalogue::read_for(BUILT_IN, managed).unwrap();
            assert_eq!(read.text_default(), "minidictate_01");
            let newer = read.newer("s1_mini", ModelKind::Text).map(|model| model.id);
            assert_eq!(newer, Some("minidictate_01"));
            let s1_mini = read.text_model("s1_mini").unwrap();
            assert!(!s1_mini.recommended && s1_mini.writing_style);
            assert_eq!(s1_mini.retires.as_deref(), Some("2027-02-14"));
            assert_eq!(
                serde_json::to_value(s1_mini).unwrap()["successor"],
                "minidictate_01"
            );
            let minidictate = read.text_model("minidictate_01").unwrap();
            assert!(minidictate.writing_style && minidictate.retires.is_none());
            assert_eq!(minidictate.bytes, 396_705_216);
            assert!(minidictate
                .url
                .contains("/resolve/43edf75936d1d8ef6d87e77aa58031f670ae3ba4/"));
        }
    }
}
