//! The apps that use this server, each with its own section on the
//! settings page.
//!
//! An app says what its section holds with `PUT /v1/apps/{id}`: a name and
//! a list of controls. The list is data only: plain text and a few kinds of
//! control the page knows how to draw. An app sends no script and no HTML,
//! so whatever it sends, the page stays the server's own.
//!
//! Two sorts of control:
//!
//! - Bound controls (`speech`, `cleanup`, `dictation`) show settings the
//!   server already keeps for every app: the speech model, what cleans up,
//!   and the dictation settings (languages, writing style, instructions).
//!   They change what `PUT /v1/settings` changes, so an app that reads
//!   `/v1/status` sees them.
//! - Own controls (`toggle`, `text`, `select`, `model`) keep a value per
//!   app, by their `key`. A `model` control picks one of the models on this
//!   computer: every app shares one pool of models.
//!
//! See `docs/apps.md` for the interface, with examples.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::changes::Changes;
use crate::config::Home;
use crate::http::Caller;
use crate::models::ModelKind;
use crate::server::Server;

const APPS_FILE: &str = "apps.json";

/// The most apps the server keeps.
pub const MAX_APPS: usize = 16;
/// The most controls in one app's section.
pub const MAX_CONTROLS: usize = 24;
/// The most choices in a `select`.
pub const MAX_OPTIONS: usize = 32;
/// The longest id, key or option value.
const MAX_ID: usize = 40;
/// The longest name, label or option label, in characters.
const MAX_LABEL: usize = 60;
/// The longest placeholder.
const MAX_PLACEHOLDER: usize = 120;
/// The longest text a `text` control may hold, and the length it holds
/// when it does not say.
pub const MAX_TEXT: usize = 4000;
const DEFAULT_TEXT: usize = 500;
/// The largest request body of the apps' routes.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// One control of an app's section, as the app declares it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    /// The speech model the server transcribes with.
    Speech { label: String },
    /// What cleans up a dictation: a model on this computer or a plan.
    Cleanup { label: String },
    /// The dictation settings: languages, writing style and instructions.
    Dictation { label: String },
    /// On or off.
    Toggle {
        key: String,
        label: String,
        #[serde(default)]
        default: bool,
    },
    /// A line of text.
    Text {
        key: String,
        label: String,
        #[serde(default)]
        default: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        /// The most characters it holds; 500 when it does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
    },
    /// One of a few choices.
    Select {
        key: String,
        label: String,
        options: Vec<Choice>,
        /// The first choice when it does not say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
    /// One of the models on this computer, of one kind, or none.
    Model {
        key: String,
        label: String,
        models: ModelKind,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

impl Control {
    /// The key of a control that keeps its own value.
    fn key(&self) -> Option<&str> {
        match self {
            Self::Speech { .. } | Self::Cleanup { .. } | Self::Dictation { .. } => None,
            Self::Toggle { key, .. }
            | Self::Text { key, .. }
            | Self::Select { key, .. }
            | Self::Model { key, .. } => Some(key),
        }
    }

    /// The value a control has until one is chosen.
    fn default_value(&self) -> Value {
        match self {
            Self::Toggle { default, .. } => Value::Bool(*default),
            Self::Text { default, .. } => Value::String(default.clone()),
            Self::Select {
                default, options, ..
            } => default
                .clone()
                .or_else(|| options.first().map(|choice| choice.value.clone()))
                .map_or(Value::Null, Value::String),
            _ => Value::Null,
        }
    }

    /// Whether `value` fits the control. `known` says whether a model of a
    /// kind is one this server offers.
    fn accepts(&self, value: &Value, known: &dyn Fn(&str, ModelKind) -> bool) -> bool {
        match (self, value) {
            (Self::Toggle { .. }, Value::Bool(_)) => true,
            (Self::Text { max_length, .. }, Value::String(text)) => {
                valid_text_value(text, max_length.unwrap_or(DEFAULT_TEXT))
            }
            (Self::Select { options, .. }, Value::String(picked)) => {
                options.iter().any(|choice| &choice.value == picked)
            }
            (Self::Model { models, .. }, Value::String(id)) => known(id, *models),
            _ => false,
        }
    }
}

/// What an app sends to be added or updated.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub name: String,
    pub controls: Vec<Control>,
}

/// An app as the server keeps it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    id: String,
    name: String,
    controls: Vec<Control>,
    /// The values chosen for its own controls, by key. A control without
    /// one has its default.
    #[serde(default)]
    values: BTreeMap<String, Value>,
}

/// An app as a client sees it: its section, and every own control's value,
/// chosen or default.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub controls: Vec<Control>,
    pub values: BTreeMap<String, Value>,
}

impl Saved {
    fn shown(&self) -> App {
        let values = self
            .controls
            .iter()
            .filter_map(|control| {
                let key = control.key()?;
                let value = self
                    .values
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| control.default_value());
                Some((key.to_string(), value))
            })
            .collect();
        App {
            id: self.id.clone(),
            name: self.name.clone(),
            controls: self.controls.clone(),
            values,
        }
    }

    fn control(&self, key: &str) -> Option<&Control> {
        self.controls
            .iter()
            .find(|control| control.key() == Some(key))
    }
}

/// Why the server refused a change to the apps.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The request is not one the server takes; the text says why.
    Invalid(String),
    /// No app has that id.
    Unknown,
    /// The server keeps as many apps as it can.
    Full,
    /// The apps could not be saved.
    NotSaved(String),
}

fn invalid(why: impl Into<String>) -> Refused {
    Refused::Invalid(why.into())
}

pub struct Apps {
    home: Home,
    changes: Changes,
    saved: Mutex<Vec<Saved>>,
}

impl Apps {
    /// The saved apps. A file that cannot be read starts with none.
    pub fn open(home: &Home, changes: Changes) -> Self {
        let saved = home.read(APPS_FILE).unwrap_or_else(|error| {
            log::warn!("the apps could not be read: {error:#}");
            None
        });
        Self {
            home: home.clone(),
            changes,
            saved: Mutex::new(saved.unwrap_or_default()),
        }
    }

    fn saved(&self) -> MutexGuard<'_, Vec<Saved>> {
        self.saved.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes the apps, and puts them back as they were when that fails.
    fn save(&self, saved: &mut Vec<Saved>, before: Vec<Saved>) -> Result<(), Refused> {
        if let Err(error) = self.home.write(APPS_FILE, &*saved) {
            *saved = before;
            return Err(Refused::NotSaved(format!("{error:#}")));
        }
        self.changes.tell();
        Ok(())
    }

    /// Every app, in the order they were added.
    pub fn list(&self) -> Vec<App> {
        self.saved().iter().map(Saved::shown).collect()
    }

    pub fn get(&self, id: &str) -> Option<App> {
        self.saved()
            .iter()
            .find(|app| app.id == id)
            .map(Saved::shown)
    }

    /// Adds an app, or updates its section. Sending the same again changes
    /// nothing. Values chosen before stay where their control still takes
    /// them.
    pub fn declare(
        &self,
        id: &str,
        declaration: Declaration,
        known: &dyn Fn(&str, ModelKind) -> bool,
    ) -> Result<App, Refused> {
        check_declaration(id, &declaration)?;
        let mut saved = self.saved();
        let before = saved.clone();
        let index = match saved.iter().position(|app| app.id == id) {
            Some(index) => index,
            None if saved.len() >= MAX_APPS => return Err(Refused::Full),
            None => {
                saved.push(Saved {
                    id: id.to_string(),
                    name: String::new(),
                    controls: Vec::new(),
                    values: BTreeMap::new(),
                });
                saved.len() - 1
            }
        };
        let app = &mut saved[index];
        let mut values = std::mem::take(&mut app.values);
        app.name = declaration.name;
        app.controls = declaration.controls;
        values.retain(|key, value| {
            app.control(key)
                .is_some_and(|control| control.accepts(value, known))
        });
        app.values = values;
        let shown = app.shown();
        let changed = before.get(index).is_none_or(|old| {
            old.name != app.name || old.controls != app.controls || old.values != app.values
        });
        if changed {
            self.save(&mut saved, before)?;
        }
        Ok(shown)
    }

    /// Changes an app's own values: each key to its new value, or back to
    /// its default with `null`. All of them change, or none.
    pub fn change(
        &self,
        id: &str,
        changes: BTreeMap<String, Value>,
        known: &dyn Fn(&str, ModelKind) -> bool,
    ) -> Result<App, Refused> {
        let mut saved = self.saved();
        let before = saved.clone();
        let app = saved
            .iter_mut()
            .find(|app| app.id == id)
            .ok_or(Refused::Unknown)?;
        for (key, value) in &changes {
            let control = app
                .control(key)
                .ok_or_else(|| invalid(format!("{key} is not a control of {id}")))?;
            if !value.is_null() && !control.accepts(value, known) {
                return Err(invalid(format!("{key} does not take that value")));
            }
        }
        for (key, value) in changes {
            if value.is_null() {
                app.values.remove(&key);
            } else {
                app.values.insert(key, value);
            }
        }
        let shown = app.shown();
        self.save(&mut saved, before)?;
        Ok(shown)
    }

    /// Removes an app and its values. Says whether there was one.
    pub fn remove(&self, id: &str) -> Result<bool, Refused> {
        let mut saved = self.saved();
        let before = saved.clone();
        saved.retain(|app| app.id != id);
        if saved.len() == before.len() {
            return Ok(false);
        }
        self.save(&mut saved, before).map(|()| true)
    }

    /// Whether an app's `model` control holds the model `id`: it is then in
    /// use, and an unused-model delete keeps it.
    pub fn uses_model(&self, id: &str) -> bool {
        self.with_model_usage(id, |used| used)
    }

    /// Keep app selections stable until the caller finishes removing a file.
    pub fn with_model_usage<T>(&self, id: &str, then: impl FnOnce(bool) -> T) -> T {
        let saved = self.saved();
        let used = saved.iter().any(|app| {
            app.controls.iter().any(|control| {
                matches!(control, Control::Model { key, .. }
                    if app.values.get(key).and_then(Value::as_str) == Some(id))
            })
        });
        then(used)
    }
}

// The HTTP routes -------------------------------------------------------------

/// The apps' routes, behind the key (see `http.rs`):
///
/// - `GET /v1/apps`: every app.
/// - `GET /v1/apps/{id}`: one app, with its values.
/// - `PUT /v1/apps/{id}`: adds the app or updates its section.
/// - `PUT /v1/apps/{id}/values`: changes its own values.
/// - `DELETE /v1/apps/{id}`: removes it; the owner only.
pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/v1/apps", get(list_apps))
        .route(
            "/v1/apps/{id}",
            get(get_app).put(declare_app).delete(remove_app),
        )
        .route("/v1/apps/{id}/values", put(change_values))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// Whether the server offers a model of the kind, downloaded or not.
fn offered(server: &Server) -> impl Fn(&str, ModelKind) -> bool + '_ {
    |id, kind| server.library.model(id, kind).is_ok()
}

fn failure(status: StatusCode, problem: &str, message: &str) -> Response {
    let body = serde_json::json!({ "error": { "problem": problem, "message": message } });
    (status, Json(body)).into_response()
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::Invalid(why) => failure(StatusCode::BAD_REQUEST, "bad_request", &why),
            Self::Unknown => failure(StatusCode::NOT_FOUND, "unknown_app", "no app has that id"),
            Self::Full => failure(
                StatusCode::CONFLICT,
                "too_many_apps",
                &format!("the server keeps at most {MAX_APPS} apps"),
            ),
            Self::NotSaved(why) => {
                log::error!("the apps could not be saved: {why}");
                failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "not_saved",
                    "the apps could not be saved",
                )
            }
        }
    }
}

/// A JSON body, read here so a wrong one is answered as every other
/// refusal is.
fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refused> {
    serde_json::from_slice(body).map_err(|error| invalid(error.to_string()))
}

async fn list_apps(State(server): State<Arc<Server>>) -> Json<Vec<App>> {
    Json(server.apps.list())
}

async fn get_app(
    State(server): State<Arc<Server>>,
    Path(id): Path<String>,
) -> Result<Json<App>, Refused> {
    server.apps.get(&id).map(Json).ok_or(Refused::Unknown)
}

async fn declare_app(
    State(server): State<Arc<Server>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<App>, Refused> {
    let declaration = parse(&body)?;
    server
        .apps
        .declare(&id, declaration, &offered(&server))
        .map(Json)
}

async fn change_values(
    State(server): State<Arc<Server>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<App>, Refused> {
    let changes = parse(&body)?;
    server
        .apps
        .change(&id, changes, &offered(&server))
        .map(Json)
}

/// Removes an app. Only the owner may: a device cannot take another
/// device's app away.
async fn remove_app(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    if caller != Caller::Owner {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "owner_only",
            "only the server's owner can do this",
        ));
    }
    match server.apps.remove(&id) {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(Refused::Unknown.into_response()),
        Err(refused) => Err(refused.into_response()),
    }
}

/// Whether `id` is an app id: lower-case letters, digits, `-` and `_`,
/// starting with a letter or digit.
pub fn is_app_id(id: &str) -> bool {
    is_name(id, |c| c == '-' || c == '_')
}

/// Whether `key` is a control key: lower-case letters, digits and `_`.
fn is_key(key: &str) -> bool {
    is_name(key, |c| c == '_')
}

fn is_name(text: &str, also: impl Fn(char) -> bool) -> bool {
    let mut chars = text.chars();
    (1..=MAX_ID).contains(&text.len())
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || also(c))
}

/// Checks a piece of text a person reads: not empty when it must not be,
/// not too long, and without control characters.
fn check_text(what: &str, text: &str, longest: usize, may_be_empty: bool) -> Result<(), Refused> {
    if !may_be_empty && text.trim().is_empty() {
        return Err(invalid(format!("{what} is empty")));
    }
    if text.chars().count() > longest {
        return Err(invalid(format!(
            "{what} is longer than {longest} characters"
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(invalid(format!("{what} holds a control character")));
    }
    Ok(())
}

fn valid_text_value(text: &str, longest: usize) -> bool {
    text.chars().count() <= longest
        && !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
}

fn check_declaration(id: &str, declaration: &Declaration) -> Result<(), Refused> {
    if !is_app_id(id) {
        return Err(invalid(
            "an app id is 1 to 40 lower-case letters, digits, - and _",
        ));
    }
    check_text("name", &declaration.name, MAX_LABEL, false)?;
    if declaration.controls.len() > MAX_CONTROLS {
        return Err(invalid(format!(
            "an app has at most {MAX_CONTROLS} controls"
        )));
    }
    let mut keys = HashSet::new();
    let mut bound = HashSet::new();
    for control in &declaration.controls {
        let label = match control {
            Control::Speech { label }
            | Control::Cleanup { label }
            | Control::Dictation { label } => {
                if !bound.insert(std::mem::discriminant(control)) {
                    return Err(invalid("an app shows each bound control once"));
                }
                label
            }
            Control::Toggle { label, .. } | Control::Model { label, .. } => label,
            Control::Text {
                label,
                default,
                placeholder,
                max_length,
                ..
            } => {
                let longest = max_length.unwrap_or(DEFAULT_TEXT);
                if !(1..=MAX_TEXT).contains(&longest) {
                    return Err(invalid(format!("max_length is 1 to {MAX_TEXT}")));
                }
                if !valid_text_value(default, longest) {
                    return Err(invalid(
                        "a text's default exceeds max_length or has a control character",
                    ));
                }
                if let Some(placeholder) = placeholder {
                    check_text("placeholder", placeholder, MAX_PLACEHOLDER, true)?;
                }
                label
            }
            Control::Select {
                label,
                options,
                default,
                ..
            } => {
                if !(1..=MAX_OPTIONS).contains(&options.len()) {
                    return Err(invalid(format!("a select has 1 to {MAX_OPTIONS} options")));
                }
                let mut values = HashSet::new();
                for option in options {
                    check_text("an option's value", &option.value, MAX_ID, false)?;
                    check_text("an option's label", &option.label, MAX_LABEL, false)?;
                    if !values.insert(&option.value) {
                        return Err(invalid("a select's option values differ"));
                    }
                }
                if default
                    .as_ref()
                    .is_some_and(|default| !values.contains(default))
                {
                    return Err(invalid("a select's default is one of its options"));
                }
                label
            }
        };
        check_text("label", label, MAX_LABEL, false)?;
        if let Some(key) = control.key() {
            if !is_key(key) {
                return Err(invalid("a key is 1 to 40 lower-case letters, digits and _"));
            }
            if !keys.insert(key) {
                return Err(invalid(format!("the key {key} is used twice")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn apps(dir: &std::path::Path) -> Apps {
        Apps::open(&Home::at(dir), Changes::default())
    }

    /// The models of these tests: `small` speaks, `writer` writes.
    fn known(id: &str, kind: ModelKind) -> bool {
        matches!(
            (id, kind),
            ("small", ModelKind::Speech) | ("writer", ModelKind::Text)
        )
    }

    fn declaration(value: Value) -> Declaration {
        serde_json::from_value(value).unwrap()
    }

    fn talkmate() -> Declaration {
        declaration(json!({
            "name": "TalkMate",
            "controls": [
                {"kind": "speech", "label": "Speech model"},
                {"kind": "cleanup", "label": "Cleanup model"},
                {"kind": "dictation", "label": "Dictation settings"}
            ]
        }))
    }

    fn notes() -> Declaration {
        declaration(json!({
            "name": "Notes",
            "controls": [
                {"kind": "toggle", "key": "summaries", "label": "Summaries", "default": true},
                {"kind": "text", "key": "signature", "label": "Signature", "max_length": 20},
                {"kind": "select", "key": "tone", "label": "Tone", "options": [
                    {"value": "plain", "label": "Plain"},
                    {"value": "warm", "label": "Warm"}
                ]},
                {"kind": "model", "key": "writer", "label": "Writer", "models": "text"}
            ]
        }))
    }

    #[test]
    fn two_apps_keep_their_own_values_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let first = apps(dir.path());
        first.declare("talkmate", talkmate(), &known).unwrap();
        first.declare("notes", notes(), &known).unwrap();
        first.declare("journal", notes(), &known).unwrap();
        first
            .change(
                "notes",
                BTreeMap::from([
                    ("tone".into(), json!("warm")),
                    ("writer".into(), json!("writer")),
                ]),
                &known,
            )
            .unwrap();
        let again = apps(dir.path());
        let listed = again.list();
        assert_eq!(
            listed.iter().map(|app| app.id.as_str()).collect::<Vec<_>>(),
            ["talkmate", "notes", "journal"]
        );
        // Bound controls keep nothing of their own.
        assert!(listed[0].values.is_empty());
        let notes = again.get("notes").unwrap();
        assert_eq!(notes.values["tone"], json!("warm"));
        assert_eq!(notes.values["summaries"], json!(true));
        assert_eq!(notes.values["signature"], json!(""));
        assert_eq!(notes.values["writer"], json!("writer"));
        // The same controls in another app have their own values.
        let journal = again.get("journal").unwrap();
        assert_eq!(journal.values["tone"], json!("plain"));
        assert_eq!(journal.values["writer"], Value::Null);
        assert!(again.uses_model("writer"));
        assert!(!again.uses_model("small"));
    }

    #[test]
    fn declaring_again_changes_nothing_and_keeps_values_that_still_fit() {
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(dir.path());
        apps.declare("notes", notes(), &known).unwrap();
        apps.change(
            "notes",
            BTreeMap::from([
                ("tone".into(), json!("warm")),
                ("summaries".into(), json!(false)),
            ]),
            &known,
        )
        .unwrap();
        let file = std::fs::read(dir.path().join(APPS_FILE)).unwrap();
        let mut changes = apps.changes.follow();
        changes.mark_unchanged();
        apps.declare("notes", notes(), &known).unwrap();
        assert!(
            !changes.has_changed().unwrap(),
            "the same declaration tells no one"
        );
        assert_eq!(std::fs::read(dir.path().join(APPS_FILE)).unwrap(), file);

        // Tone loses "warm"; summaries stays a toggle.
        let fewer = declaration(json!({
            "name": "Notes 2",
            "controls": [
                {"kind": "toggle", "key": "summaries", "label": "Summaries"},
                {"kind": "select", "key": "tone", "label": "Tone", "options": [
                    {"value": "plain", "label": "Plain"}
                ]}
            ]
        }));
        let app = apps.declare("notes", fewer, &known).unwrap();
        assert_eq!(app.name, "Notes 2");
        assert_eq!(app.values["summaries"], json!(false));
        assert_eq!(app.values["tone"], json!("plain"));
        assert!(!app.values.contains_key("signature"));
    }

    #[test]
    fn a_value_must_fit_its_control_and_null_resets_it() {
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(dir.path());
        apps.declare("notes", notes(), &known).unwrap();
        let wrong = [
            ("summaries", json!("yes")),
            ("signature", json!("x".repeat(21))),
            ("signature", json!("bell\u{7}")),
            ("tone", json!("loud")),
            ("writer", json!("small")),
            ("writer", json!("nowhere")),
            ("missing", json!(true)),
        ];
        for (key, value) in wrong {
            let refused = apps.change(
                "notes",
                BTreeMap::from([(key.into(), value.clone())]),
                &known,
            );
            assert!(
                matches!(refused, Err(Refused::Invalid(_))),
                "{key} took {value}"
            );
        }
        // One wrong value leaves the others unchanged.
        let refused = apps.change(
            "notes",
            BTreeMap::from([
                ("signature".into(), json!("New")),
                ("summaries".into(), json!(1)),
            ]),
            &known,
        );
        assert!(refused.is_err());
        assert_eq!(apps.get("notes").unwrap().values["signature"], json!(""));

        apps.change(
            "notes",
            BTreeMap::from([("tone".into(), json!("warm"))]),
            &known,
        )
        .unwrap();
        let app = apps
            .change(
                "notes",
                BTreeMap::from([("tone".into(), Value::Null)]),
                &known,
            )
            .unwrap();
        assert_eq!(app.values["tone"], json!("plain"));
        assert_eq!(
            apps.change("other", BTreeMap::new(), &known),
            Err(Refused::Unknown)
        );
    }

    #[test]
    fn text_defaults_and_edits_accept_the_same_characters_and_length() {
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(dir.path());
        let text = |default: &str| {
            declaration(json!({
                "name": "Notes",
                "controls": [{"kind":"text", "key":"signature", "label":"Signature",
                              "max_length":3, "default":default}]
            }))
        };
        let allowed = "é\t\n";
        let app = apps.declare("notes", text(allowed), &known).unwrap();
        assert_eq!(app.values["signature"], allowed);
        for value in [allowed, "", "a\0", "b\u{7}", "abcd"] {
            let valid = value == allowed || value.is_empty();
            let change = BTreeMap::from([("signature".into(), json!(value))]);
            assert_eq!(apps.change("notes", change, &known).is_ok(), valid);
            assert_eq!(apps.declare("notes", text(value), &known).is_ok(), valid);
        }
    }

    #[test]
    fn a_declaration_is_data_within_limits() {
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(dir.path());
        let refused = |id: &str, value: Value| {
            let declaration: Result<Declaration, _> = serde_json::from_value(value);
            match declaration {
                Ok(declaration) => apps.declare(id, declaration, &known).is_err(),
                Err(_) => true,
            }
        };
        let control = |control: Value| json!({"name": "App", "controls": [control]});
        assert!(refused("Bad Id", json!({"name": "App", "controls": []})));
        assert!(refused("app", json!({"name": " ", "controls": []})));
        assert!(refused("app", json!({"name": "A\u{0}", "controls": []})));
        assert!(refused(
            "app",
            json!({"name": "App", "controls": [], "script": "x"})
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "html", "label": "x"}))
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "toggle", "key": "a", "label": "x", "onclick": "x"}))
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "toggle", "key": "A", "label": "x"}))
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "toggle", "key": "a", "label": "x".repeat(61)}))
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "text", "key": "a", "label": "x", "max_length": 0}))
        ));
        assert!(refused(
            "app",
            control(
                json!({"kind": "text", "key": "a", "label": "x", "max_length": 2, "default": "abc"})
            )
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "select", "key": "a", "label": "x", "options": []}))
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "select", "key": "a", "label": "x",
            "options": [{"value": "a", "label": "A"}], "default": "b"}))
        ));
        assert!(refused(
            "app",
            control(json!({"kind": "model", "key": "a", "label": "x", "models": "video"}))
        ));
        assert!(refused(
            "app",
            json!({"name": "App", "controls": [
                {"kind": "toggle", "key": "a", "label": "x"},
                {"kind": "text", "key": "a", "label": "y"}
            ]})
        ));
        assert!(refused(
            "app",
            json!({"name": "App", "controls": [
                {"kind": "speech", "label": "x"},
                {"kind": "speech", "label": "y"}
            ]})
        ));
        let many: Vec<Value> = (0..=MAX_CONTROLS)
            .map(|n| json!({"kind": "toggle", "key": format!("k{n}"), "label": "x"}))
            .collect();
        assert!(refused("app", json!({"name": "App", "controls": many})));
        assert!(apps.list().is_empty());

        for n in 0..MAX_APPS {
            apps.declare(&format!("app{n}"), talkmate(), &known)
                .unwrap();
        }
        assert_eq!(
            apps.declare("one-more", talkmate(), &known),
            Err(Refused::Full)
        );
        // An app already kept can still update.
        apps.declare("app0", notes(), &known).unwrap();
    }

    #[test]
    fn a_removed_app_is_gone_with_its_values() {
        let dir = tempfile::tempdir().unwrap();
        let apps = apps(dir.path());
        apps.declare("notes", notes(), &known).unwrap();
        apps.change(
            "notes",
            BTreeMap::from([("writer".into(), json!("writer"))]),
            &known,
        )
        .unwrap();
        apps.declare("talkmate", talkmate(), &known).unwrap();
        assert_eq!(apps.remove("notes"), Ok(true));
        assert_eq!(apps.remove("notes"), Ok(false));
        assert!(!apps.uses_model("writer"));
        let ids: Vec<_> = self::apps(dir.path())
            .list()
            .into_iter()
            .map(|app| app.id)
            .collect();
        assert_eq!(ids, ["talkmate"]);
        // Declared again, it starts from its defaults.
        let app = apps.declare("notes", notes(), &known).unwrap();
        assert_eq!(app.values["writer"], Value::Null);
    }
}

#[cfg(test)]
mod http_tests {
    use std::net::SocketAddr;

    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::header;
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;
    use crate::config::Settings;

    const HERE: &str = "127.0.0.1:5000";
    const ELSEWHERE: &str = "192.168.1.20:5000";

    async fn call(
        server: &Arc<Server>,
        method: &str,
        path: &str,
        key: Option<&str>,
        peer: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        call_raw(server, method, path, key, peer, body).await
    }

    async fn call_raw(
        server: &Arc<Server>,
        method: &str,
        path: &str,
        key: Option<&str>,
        peer: &str,
        body: String,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:47800")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = key {
            request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
        }
        let mut request = request.body(Body::from(body)).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let response = crate::http::router(Arc::clone(server))
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Adds a phone with the pairing link's secret; returns its key.
    async fn add_device(server: &Arc<Server>) -> String {
        let (_, made) = call(server, "POST", "/v1/pairing-code", None, HERE, Value::Null).await;
        let link = url::Url::parse(made["link"].as_str().unwrap()).unwrap();
        let secret = link
            .query_pairs()
            .find(|(name, _)| name == "code")
            .unwrap()
            .1
            .into_owned();
        let asked = json!({ "code": secret, "name": "Phone", "kind": "phone" });
        let (status, added) = call(server, "POST", "/v1/devices", None, ELSEWHERE, asked).await;
        assert_eq!(status, StatusCode::OK, "{added}");
        added["key"].as_str().unwrap().to_string()
    }

    fn talkmate() -> Value {
        json!({"name": "TalkMate", "controls": [
            {"kind": "speech", "label": "Speech model"},
            {"kind": "cleanup", "label": "Cleanup model"},
            {"kind": "dictation", "label": "Dictation settings"}
        ]})
    }

    #[tokio::test]
    async fn two_apps_declare_read_change_and_go() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let device = add_device(&server).await;
        let device = Some(device.as_str());

        // Nobody without a key.
        let (status, _) = call(
            &server,
            "PUT",
            "/v1/apps/talkmate",
            None,
            ELSEWHERE,
            talkmate(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // TalkMate on a paired computer declares itself, twice: the same.
        for _ in 0..2 {
            let (status, app) = call(
                &server,
                "PUT",
                "/v1/apps/talkmate",
                device,
                ELSEWHERE,
                talkmate(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{app}");
            assert_eq!(app["name"], "TalkMate");
            assert_eq!(app["controls"][0]["kind"], "speech");
        }
        let model = crate::models::catalogue().text_default().to_string();
        let notes = json!({"name": "Notes", "controls": [
            {"kind": "toggle", "key": "summaries", "label": "Summaries"},
            {"kind": "model", "key": "writer", "label": "Writer", "models": "text"}
        ]});
        let (status, _) = call(&server, "PUT", "/v1/apps/notes", None, HERE, notes).await;
        assert_eq!(status, StatusCode::OK);

        let change = json!({"summaries": true, "writer": model});
        let (status, app) = call(
            &server,
            "PUT",
            "/v1/apps/notes/values",
            device,
            ELSEWHERE,
            change,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{app}");
        assert_eq!(app["values"], json!({"summaries": true, "writer": model}));
        let wrong = json!({"writer": "no-such-model"});
        let (status, refused) =
            call(&server, "PUT", "/v1/apps/notes/values", None, HERE, wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(refused["error"]["problem"], "bad_request");

        // Both show in the list and in the status, in the order added.
        let (_, listed) = call(&server, "GET", "/v1/apps", device, ELSEWHERE, Value::Null).await;
        let ids: Vec<_> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|app| app["id"].clone())
            .collect();
        assert_eq!(ids, [json!("talkmate"), json!("notes")]);
        let (_, status_now) = call(&server, "GET", "/v1/status", None, HERE, Value::Null).await;
        assert_eq!(status_now["apps"][1]["values"]["summaries"], true);

        // Data only: a script is refused.
        let script = json!({"name": "X", "controls": [], "script": "alert(1)"});
        let (status, _) = call(&server, "PUT", "/v1/apps/x", None, HERE, script).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(
            &server,
            "PUT",
            "/v1/apps/x",
            None,
            HERE,
            json!("wrong shape"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call_raw(&server, "PUT", "/v1/apps/x", None, HERE, "{".into()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let big = json!({"name": "x".repeat(MAX_BODY_BYTES), "controls": []});
        let (status, _) = call(&server, "PUT", "/v1/apps/x", None, HERE, big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        // Only the owner removes an app.
        let (status, _) = call(
            &server,
            "DELETE",
            "/v1/apps/notes",
            device,
            ELSEWHERE,
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(&server, "DELETE", "/v1/apps/notes", None, HERE, Value::Null).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call(&server, "GET", "/v1/apps/notes", None, HERE, Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, kept) = call(
            &server,
            "GET",
            "/v1/apps/talkmate",
            device,
            ELSEWHERE,
            Value::Null,
        )
        .await;
        assert_eq!(kept["name"], "TalkMate");
    }
}
