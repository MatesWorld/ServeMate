//! Local cloud routes. A route is explicit: a failed API request must never
//! fall through to a subscription or a different provider.
use crate::config::{Effort, Settings};
use crate::problem::{Problem, ServerError};
use crate::text::{
    manifest, result, Action, GeneratedText, ModelInfo, ProviderKind, ProviderStatus, Reply,
    TextRequest, TokenUsage,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

pub const OPENAI: &str = "openai_api";
pub const CLAUDE: &str = "claude_api";
pub const GEMINI: &str = "gemini_api";
pub const APIS: [&str; 3] = [OPENAI, CLAUDE, GEMINI];
type Result<T> = std::result::Result<T, ServerError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Local,
    Codex,
    Antigravity,
    OpenaiApi,
    GeminiApi,
}

impl Route {
    /// The API provider this route spends credits with, if any.
    pub fn api(self) -> Option<&'static str> {
        match self {
            Route::OpenaiApi => Some(OPENAI),
            Route::GeminiApi => Some(GEMINI),
            Route::Local | Route::Codex | Route::Antigravity => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delay {
    Minimal,
    #[default]
    Low,
    Medium,
    High,
    Xhigh,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    // None lets an upgraded desktop keep its pre-existing speech preference.
    pub speech: Option<Route>,
    pub openai_batch: bool,
    pub openai_realtime: bool,
    pub gemini_batch: bool,
    pub smart: bool,
    pub delay: Delay,
    pub codex_model: Option<String>,
    pub api_models: BTreeMap<String, String>,
    pub efforts: BTreeMap<String, Effort>,
    // Fast is on wherever a model offers it. These are the models a person
    // set back to normal speed, by provider.
    normal_speed: BTreeMap<String, BTreeSet<String>>,
    // Only the presence of a key. The secret itself belongs to the OS.
    pub stored: Vec<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            speech: None,
            openai_batch: false,
            openai_realtime: false,
            gemini_batch: false,
            smart: true,
            delay: Delay::default(),
            codex_model: None,
            api_models: BTreeMap::new(),
            efforts: BTreeMap::new(),
            normal_speed: BTreeMap::new(),
            stored: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    speech: Option<Route>,
    migrate_speech: Option<Route>,
    openai_batch: Option<bool>,
    openai_realtime: Option<bool>,
    gemini_batch: Option<bool>,
    smart: Option<bool>,
    delay: Option<Delay>,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<Effort>,
    fast: Option<bool>,
}

impl Change {
    /// Whether the change only goes back to the computer's own speech models,
    /// which spends no API credits.
    pub fn only_local_speech(&self) -> bool {
        matches!(self.speech, None | Some(Route::Local))
            && self.migrate_speech.is_none()
            && self.openai_batch.is_none()
            && self.openai_realtime.is_none()
            && self.gemini_batch.is_none()
            && self.smart.is_none()
            && self.delay.is_none()
            && self.provider.is_none()
            && self.model.is_none()
            && self.effort.is_none()
            && self.fast.is_none()
    }
}

impl Preferences {
    /// Whether `model` answers in Fast where its provider offers that: it
    /// does, unless a person chose normal speed for it.
    pub fn fast_for(&self, provider: &str, model: &str) -> bool {
        !self
            .normal_speed
            .get(provider)
            .is_some_and(|normal| normal.contains(model))
    }

    pub fn set_fast(&mut self, provider: &str, model: &str, on: bool) {
        if !on {
            self.normal_speed
                .entry(provider.to_owned())
                .or_default()
                .insert(model.to_owned());
        } else if let Some(normal) = self.normal_speed.get_mut(provider) {
            normal.remove(model);
        }
    }

    pub fn effort_for(&self, id: &str, model: &ModelInfo) -> Effort {
        self.efforts
            .get(id)
            .copied()
            .filter(|e| model.efforts.contains(e))
            .or_else(|| Some(Effort::Low).filter(|e| model.efforts.contains(e)))
            .or_else(|| model.efforts.first().copied())
            .unwrap_or_default()
    }
    pub fn apply(&mut self, change: Change, providers: &[ProviderStatus]) -> Result<()> {
        // An existing subscription choice may be signed out at startup. Copy
        // it once, never overwriting a more recent choice on the server.
        if let Some(route @ (Route::Codex | Route::Antigravity)) = change.migrate_speech {
            self.speech.get_or_insert(route);
        }
        if let Some(route) = change.speech {
            let id = match route {
                Route::Local => None,
                Route::Codex => Some("codex"),
                Route::Antigravity => Some("antigravity"),
                Route::OpenaiApi => Some(OPENAI),
                Route::GeminiApi => Some(GEMINI),
            };
            if let Some(id) = id {
                let ready = if APIS.contains(&id) {
                    self.stored.iter().any(|key| key == id)
                } else {
                    providers
                        .iter()
                        .any(|p| p.id == id && p.ready && p.dictation_model.is_some())
                };
                if !ready {
                    return Err(ServerError::new(
                        Problem::NotSignedIn,
                        "Set up speech first",
                    ));
                }
            }
            self.speech = Some(route);
        }
        if let Some(v) = change.delay {
            self.delay = v;
        }
        if let Some(v) = change.smart {
            self.smart = v;
        }
        if change.openai_batch == Some(true) && change.openai_realtime == Some(true) {
            return Err(ServerError::new(
                Problem::BadRequest,
                "Choose either GPT-Transcribe or GPT-Realtime-2.1",
            ));
        }
        if let Some(v) = change.openai_batch {
            self.openai_batch = v;
            if v && change.openai_realtime.is_none() {
                self.openai_realtime = false;
            }
        }
        if let Some(v) = change.openai_realtime {
            self.openai_realtime = v;
            if v && change.openai_batch.is_none() {
                self.openai_batch = false;
            }
        }
        if let Some(v) = change.gemini_batch {
            self.gemini_batch = v;
        }
        if let Some(id) = change.provider {
            let provider = providers
                .iter()
                .find(|p| p.id == id && (id == "codex" || APIS.contains(&p.id)))
                .ok_or_else(|| ServerError::new(Problem::UnknownProvider, "Unknown provider"))?;
            let model = provider
                .models
                .iter()
                .find(|m| Some(&m.id) == change.model.as_ref().or(provider.default_model.as_ref()))
                .ok_or_else(|| ServerError::new(Problem::UnknownModel, "Unknown cleanup model"))?;
            if let Some(e) = change.effort {
                if !model.efforts.contains(&e) {
                    return Err(ServerError::new(Problem::BadRequest, "Unsupported effort"));
                }
                self.efforts.insert(id.clone(), e);
            }
            if let Some(v) = change.fast {
                if !model.fast {
                    return Err(ServerError::new(
                        Problem::BadRequest,
                        "Fast mode unavailable",
                    ));
                }
                self.set_fast(&id, &model.id, v);
            }
            if let Some(m) = change.model {
                if id == "codex" {
                    self.codex_model = Some(m);
                } else {
                    self.api_models.insert(id, m);
                }
            }
        }
        Ok(())
    }

    pub fn statuses(&self) -> Vec<ProviderStatus> {
        APIS.into_iter()
            .map(|id| {
                let (name, models, default) = catalog(id);
                let selected = self
                    .api_models
                    .get(id)
                    .and_then(|v| models.iter().find(|m| &m.id == v))
                    .or_else(|| models.iter().find(|m| m.id == default))
                    .unwrap_or(&models[0]);
                let ready = self.stored.iter().any(|s| s == id);
                ProviderStatus {
                    id,
                    name,
                    ready,
                    kind: ProviderKind::Chat,
                    writing_style: true,
                    result: true,
                    problem: (!ready).then_some(Problem::NotSignedIn),
                    action: ready.then_some(Action::Use),
                    link: None,
                    account: None,
                    default_model: Some(selected.id.clone()),
                    dictation_model: None,
                    fast: selected.fast && self.fast_for(id, &selected.id),
                    fast_allowed: matches!(id, CLAUDE | OPENAI),
                    fast_refused: false,
                    effort: Some(self.effort_for(id, selected)),
                    models,
                    version: None,
                    latest_version: None,
                    install: None,
                }
            })
            .collect()
    }
}

/// A provider's name, its models from the newest trusted list (see
/// `text/manifest.rs`), and the one a request without a choice runs.
fn catalog(id: &str) -> (&'static str, Vec<ModelInfo>, String) {
    let name = match id {
        OPENAI => "ChatGPT",
        CLAUDE => "Claude",
        GEMINI => "Gemini",
        _ => unreachable!(),
    };
    let listed = manifest::provider(id);
    let default = listed
        .model(listed.default_name())
        .map_or(&listed.models[0].id, |model| &model.id)
        .clone();
    let models = listed
        .models
        .into_iter()
        .map(|model| ModelInfo {
            id: model.id,
            name: model.name,
            fast: model.fast,
            efforts: model.efforts,
        })
        .collect();
    (name, models, default)
}

fn unavailable() -> ServerError {
    ServerError::upstream("Could not access the system key store")
}
fn failed() -> ServerError {
    ServerError::upstream("The API did not return a valid response")
}
fn missing() -> ServerError {
    ServerError::new(Problem::NotSignedIn, "Check the API key")
}
fn entry(settings: &Settings, id: &str) -> Result<keyring::Entry> {
    if !APIS.contains(&id) {
        return Err(ServerError::new(Problem::UnknownProvider, "Unknown API"));
    }
    keyring::Entry::new(&format!("com.servemate.api.{}", settings.get().id), id)
        .map_err(|_| unavailable())
}

fn update_key_choices(cfg: &mut crate::config::Config, id: &str, stored: bool) {
    cfg.cloud.stored.retain(|v| v != id);
    if stored {
        cfg.cloud.stored.push(id.into());
        return;
    }
    if cfg.cloud.speech.and_then(Route::api) == Some(id) {
        cfg.cloud.speech = Some(Route::Local);
    }
    cfg.cleanup.take_if(|choice| choice.provider == id);
}

pub async fn save(settings: &Settings, id: String, key: Option<String>) -> Result<()> {
    let entry = entry(settings, &id)?;
    let stored = key.is_some();
    tokio::task::spawn_blocking(move || match key {
        Some(key)
            if (8..=2048).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            entry.set_password(&key).map_err(|_| unavailable())
        }
        Some(_) => Err(ServerError::new(
            Problem::BadRequest,
            "Enter a valid API key",
        )),
        None => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(unavailable()),
        },
    })
    .await
    .map_err(|_| unavailable())??;
    settings.update(|cfg| {
        update_key_choices(cfg, &id, stored);
    })?;
    Ok(())
}

pub async fn key(settings: &Settings, id: &str) -> Result<String> {
    if !settings.get().cloud.stored.iter().any(|s| s == id) {
        return Err(missing());
    }
    let entry = entry(settings, id)?;
    tokio::task::spawn_blocking(move || entry.get_password().map_err(|_| missing()))
        .await
        .map_err(|_| unavailable())?
}

fn client() -> Result<reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(http) = CLIENT.get() {
        return Ok(http.clone());
    }
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .pool_idle_timeout(Duration::from_secs(600))
        .tcp_keepalive(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| failed())?;
    Ok(CLIENT.get_or_init(|| http).clone())
}

/// Open the same connection the result will use. HEAD can return an error
/// and still leave a usable connection. Never read a key or send model input.
pub async fn warm(settings: &Settings, id: &str) {
    use std::sync::Mutex;
    use std::time::Instant;
    static LAST: Mutex<Option<(&'static str, Instant)>> = Mutex::new(None);
    let config = settings.get();
    let Some(url) = warm_url(&config, id) else {
        return;
    };
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|(site, at)| site == url && at.elapsed() < Duration::from_secs(30)) {
            return;
        }
        *last = Some((url, Instant::now()));
    }
    if let Ok(http) = client() {
        preconnect(&http, url).await;
    }
}

async fn preconnect(http: &reqwest::Client, url: &str) {
    let _ = http.head(url).timeout(Duration::from_secs(4)).send().await;
}

fn warm_url(config: &crate::config::Config, id: &str) -> Option<&'static str> {
    if config.cleanup.as_ref()?.provider != id || !config.cloud.stored.iter().any(|key| key == id) {
        return None;
    }
    match id {
        OPENAI => Some("https://api.openai.com/v1/models"),
        CLAUDE => Some("https://api.anthropic.com/v1/models"),
        GEMINI => Some("https://generativelanguage.googleapis.com/v1beta/models"),
        _ => None,
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            ServerError::new(Problem::Timeout, "API timed out")
        } else {
            failed()
        }
    })?;
    match response.status().as_u16() {
        200..=299 => response.json().await.map_err(|_| failed()),
        401 => Err(missing()),
        402 | 429 => Err(ServerError::new(
            Problem::UsageLimit,
            "Check API credits or rate limits",
        )),
        status @ (400 | 403 | 404 | 503) => {
            let body = response.json::<Value>().await.unwrap_or_default();
            if crate::problem::model_refused(status, &body["error"]) {
                Err(ServerError::new(Problem::UnknownModel, "Model unavailable"))
            } else if status == 403 {
                Err(missing())
            } else {
                Err(failed())
            }
        }
        _ => Err(failed()),
    }
}

fn parts(items: &Value, kind: Option<&str>) -> Result<String> {
    let text: String = items
        .as_array()
        .ok_or_else(failed)?
        .iter()
        .filter(|p| kind.is_none_or(|k| p["type"] == k) && p["thought"] != true)
        .filter_map(|p| p["text"].as_str())
        .collect();
    if text.trim().is_empty() {
        Err(failed())
    } else {
        Ok(text)
    }
}

fn openai_body(model: &ModelInfo, r: &TextRequest, effort: &str, fast: bool) -> Value {
    let mut body = json!({"model":model.id,"instructions":r.instructions,"input":r.input,
        "store":false,"service_tier":if fast {"fast"}else{"default"},"reasoning":{"effort":effort}});
    if r.result {
        result::ask_openai(&mut body);
    }
    body
}

/// What OpenAI replied: the message's text, or with `form` the one call of
/// the `result` function.
fn openai_reply(v: &Value, form: bool) -> Result<Reply> {
    if v["status"] != "completed" {
        return Err(failed());
    }
    let output = v["output"].as_array().ok_or_else(failed)?;
    if form {
        let calls = output.iter().filter_map(result::openai_call).collect();
        return result::only(calls).map(Reply::Result);
    }
    let message = output
        .iter()
        .find(|o| o["type"] == "message")
        .ok_or_else(failed)?;
    Ok(Reply::Text(parts(
        &message["content"],
        Some("output_text"),
    )?))
}

fn claude_message(model: &ModelInfo, r: &TextRequest, effort: &str, fast: bool) -> Value {
    // Thinking is a separate switch from output effort. Haiku can turn it
    // off; Sonnet can only skip up-front thinking. Both answer at low effort.
    let thinking = match effort {
        "none" => Some("disabled"),
        "minimal" => Some("between_tools"),
        _ => None,
    };
    let mut body = json!({
        "model": model.id,
        "max_tokens": 16384,
        "system": r.instructions,
        "messages": [{"role":"user","content":r.input}],
        "output_config": {"effort":if thinking.is_some() { "low" } else { effort }},
    });
    if let Some(kind) = thinking {
        body["thinking"] = json!({"type":kind});
    }
    if model.fast && fast {
        body["speed"] = "fast".into();
    }
    if r.result {
        // Newer models refuse a forced tool choice: the instructions ask for
        // the call, which may come once at most.
        body["tools"] = json!([{
            "name": result::NAME,
            "description": result::DESCRIPTION,
            "input_schema": result::schema(false),
            "strict": true,
        }]);
        body["tool_choice"] = json!({"type": "auto", "disable_parallel_tool_use": true});
    }
    body
}

/// What Claude replied: its text, or with `form` the one call of the
/// `result` tool. A reply that ends without the call is no form.
fn claude_reply(v: &Value, form: bool) -> Result<Reply> {
    if !form {
        if v["stop_reason"] != "end_turn" {
            return Err(failed());
        }
        return Ok(Reply::Text(parts(&v["content"], Some("text"))?));
    }
    if v["stop_reason"] != "tool_use" {
        return Err(ServerError::upstream(
            "the model replied without the result form",
        ));
    }
    let calls = v["content"]
        .as_array()
        .ok_or_else(failed)?
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .map(|block| result::call(block["name"].as_str(), block["input"].clone()))
        .collect();
    result::only(calls).map(Reply::Result)
}

fn gemini_body(r: &TextRequest, effort: &str) -> Value {
    let mut body = json!({"systemInstruction":{"parts":[{"text":r.instructions}]},
        "contents":[{"role":"user","parts":[{"text":r.input}]}],
        "generationConfig":{"thinkingConfig":{"thinkingLevel":effort.to_uppercase()}}});
    if r.result {
        body["tools"] = json!([{"functionDeclarations": [{
            "name": result::NAME,
            "description": result::DESCRIPTION,
            "parameters": result::gemini_schema(),
        }]}]);
        body["toolConfig"] = json!({"functionCallingConfig": {
            "mode": "ANY",
            "allowedFunctionNames": [result::NAME],
        }});
    }
    body
}

/// What Gemini replied: its text, or with `form` the one call of the
/// `result` function.
fn gemini_reply(v: &Value, form: bool) -> Result<Reply> {
    let candidate = &v["candidates"][0];
    if candidate["finishReason"] != "STOP" {
        return Err(failed());
    }
    let reply = &candidate["content"]["parts"];
    if !form {
        return Ok(Reply::Text(parts(reply, None)?));
    }
    let calls = reply
        .as_array()
        .ok_or_else(failed)?
        .iter()
        .filter_map(|part| part.get("functionCall"))
        .map(|call| result::call(call["name"].as_str(), call["args"].clone()))
        .collect();
    result::only(calls).map(Reply::Result)
}

pub async fn generate(settings: &Settings, id: &str, r: TextRequest) -> Result<GeneratedText> {
    let prefs = settings.get().cloud;
    let provider = prefs
        .statuses()
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(failed)?;
    let model = provider
        .models
        .iter()
        .find(|m| Some(&m.id) == r.model.as_ref().or(provider.default_model.as_ref()))
        .ok_or_else(|| ServerError::new(Problem::UnknownModel, "Unknown API model"))?;
    let effort = prefs.effort_for(id, model).for_request(r.result).name();
    let fast = model.fast && prefs.fast_for(id, &model.id);
    let key = key(settings, id).await?;
    let http = client()?;
    match id {
        OPENAI => {
            let v = send(
                http.post("https://api.openai.com/v1/responses")
                    .timeout(Duration::from_secs(55))
                    .bearer_auth(key)
                    .json(&openai_body(model, &r, effort, fast)),
            )
            .await?;
            Ok(GeneratedText {
                reply: openai_reply(&v, r.result)?,
                usage: TokenUsage::openai(&v),
            })
        }
        CLAUDE => {
            let body = claude_message(model, &r, effort, fast);
            let v = send(
                http.post("https://api.anthropic.com/v1/messages")
                    .timeout(Duration::from_secs(55))
                    .header("x-api-key", key)
                    .header("anthropic-version", "2026-10-21")
                    .json(&body),
            )
            .await?;
            Ok(GeneratedText {
                reply: claude_reply(&v, r.result)?,
                usage: TokenUsage::claude(&v),
            })
        }
        GEMINI => {
            let v = send(
                http.post(format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
                    model.id
                ))
                .timeout(Duration::from_secs(55))
                .header("x-goog-api-key", key)
                .json(&gemini_body(&r, effort)),
            )
            .await?;
            Ok(GeneratedText {
                reply: gemini_reply(&v, r.result)?,
                usage: TokenUsage::gemini(&v),
            })
        }
        _ => Err(failed()),
    }
}

#[derive(Deserialize)]
pub struct Audio {
    audio: String,
    #[serde(default)]
    smart: bool,
    #[serde(default)]
    realtime: Option<bool>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    image: Option<String>,
}

impl Audio {
    pub(crate) fn requested_realtime(&self) -> Option<bool> {
        self.realtime
    }

    pub(crate) fn drop_image(&mut self) {
        self.image = None;
    }
}

fn openai_transcribe_form(
    data: Vec<u8>,
    keywords: &[String],
    languages: &[String],
) -> Result<reqwest::multipart::Form> {
    use reqwest::multipart::{Form, Part};
    let file = Part::bytes(data)
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|_| failed())?;
    let mut form = Form::new()
        .text("model", "gpt-transcribe")
        .part("file", file);
    for keyword in crate::live_api::clean_keywords(keywords) {
        form = form.text("keywords[]", keyword);
    }
    for language in crate::live_api::clean_languages(languages) {
        form = form.text("languages[]", language);
    }
    Ok(form)
}

/// The transcript, and for Gemini or OpenAI Realtime the tokens counted.
/// OpenAI transcription-only models price a recording by its length.
pub async fn transcribe(settings: &Settings, id: &str, audio: Audio) -> Result<GeneratedText> {
    use base64::Engine;
    if id == OPENAI
        && audio
            .realtime
            .unwrap_or(settings.get().cloud.openai_realtime)
    {
        let pcm = crate::recording::pcm16_bytes(&audio.audio)?;
        let key = key(settings, id).await?;
        return crate::live_api::dictate_realtime(
            &key,
            &pcm,
            audio.instructions.as_deref(),
            &audio.languages,
            audio.image.as_deref(),
            None,
        )
        .await;
    }
    let wav = crate::recording::wav_base64(&audio.audio)?;
    let key = key(settings, id).await?;
    let http = client()?;
    match id {
        OPENAI => {
            let data = base64::engine::general_purpose::STANDARD
                .decode(wav)
                .map_err(|_| failed())?;
            if data.len() > 25_000_000 {
                return Err(ServerError::new(
                    Problem::BadRequest,
                    "GPT-Transcribe accepts up to 25 MB. Use Live for longer recordings.",
                ));
            }
            let form = openai_transcribe_form(data, &audio.keywords, &audio.languages)?;
            let v = send(
                http.post("https://api.openai.com/v1/audio/transcriptions")
                    .bearer_auth(key)
                    .multipart(form),
            )
            .await?;
            let text = v["text"].as_str().ok_or_else(failed)?;
            Ok(text.to_string().into())
        }
        GEMINI => {
            let mode = if audio.smart { "smart" } else { "verbatim" };
            let request = json!({
                "model":"gemini-transcribe-1",
                "store":false,
                "input":[{"type":"audio","mime_type":"audio/wav","data":wav}],
                "generation_config":{"transcription_config":{"mode":{"type":mode}}}
            });
            let v = send(
                http.post("https://generativelanguage.googleapis.com/v1beta/interactions")
                    .header("x-goog-api-key", key)
                    .json(&request),
            )
            .await?;
            let steps = v["steps"]
                .as_array()
                .and_then(|a| a.iter().rev().find(|step| step["type"] == "model_output"))
                .ok_or_else(failed)?;
            Ok(GeneratedText::text(
                parts(&steps["content"], None)?,
                TokenUsage::gemini_speech(&v),
            ))
        }
        _ => Err(failed()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_refusals_are_distinct_from_other_api_errors() {
        use crate::problem::model_refused;
        let missing = json!({"code":"model_not_found"});
        assert!(model_refused(404, &missing));
        assert!(model_refused(403, &missing));
        assert!(!model_refused(
            403,
            &json!({"code":"insufficient_permissions"})
        ));
        assert!(model_refused(400, &json!({"param":"model"})));
        assert!(model_refused(
            404,
            &json!({"type":"not_found_error","message":"model: a"})
        ));
        assert!(model_refused(
            404,
            &json!({"status":"NOT_FOUND","message":"models/a is not found"})
        ));
        assert!(!model_refused(
            404,
            &json!({"status":"NOT_FOUND","message":"file missing"})
        ));
        assert!(!model_refused(400, &json!({"param":"input"})));
        assert!(!model_refused(429, &missing));
        assert!(!model_refused(503, &json!({"code":"overloaded"})));
    }

    #[tokio::test]
    #[ignore = "uses the signed-in user's system credential store with a random server id"]
    async fn keyring_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Settings::open(crate::config::Home::at(dir.path())).unwrap();
        let settings = open();
        let secret = "synthetic-key-for-servemate-test";
        save(&settings, CLAUDE.into(), Some(secret.into()))
            .await
            .unwrap();
        let reopened = open();
        let retrieved = key(&reopened, CLAUDE).await;
        save(&reopened, CLAUDE.into(), None).await.unwrap();
        assert_eq!(retrieved.unwrap(), secret);
        assert!(matches!(
            entry(&settings, CLAUDE).unwrap().get_password(),
            Err(keyring::Error::NoEntry)
        ));
        assert!(!serde_json::to_string(&settings.get())
            .unwrap()
            .contains(secret));
        assert!(!serde_json::to_string(&settings.get().cloud.statuses())
            .unwrap()
            .contains(secret));
        assert!(key(&open(), CLAUDE).await.is_err());
    }

    #[test]
    fn gemini_defaults_to_smart_and_keeps_a_saved_verbatim_choice() {
        let mut prefs: Preferences = serde_json::from_value(json!({"stored":[GEMINI]})).unwrap();
        assert!(Preferences::default().smart);
        let change = |value| serde_json::from_value(value).unwrap();
        prefs.apply(change(json!({"speech":GEMINI})), &[]).unwrap();
        assert!(prefs.smart);
        prefs.apply(change(json!({"smart": false})), &[]).unwrap();
        prefs.apply(change(json!({"speech":"local"})), &[]).unwrap();
        let mut saved: Preferences =
            serde_json::from_value(serde_json::to_value(prefs).unwrap()).unwrap();
        saved
            .apply(change(json!({"speech":GEMINI, "gemini_batch":true})), &[])
            .unwrap();
        assert!(!saved.smart);
    }

    #[test]
    fn provider_defaults_and_speed_are_independent() {
        let mut prefs = Preferences::default();
        let status = |prefs: &Preferences, id: &str| {
            prefs.statuses().into_iter().find(|p| p.id == id).unwrap()
        };
        assert_eq!(
            status(&prefs, CLAUDE).default_model.as_deref(),
            Some("claude-haiku-5-5")
        );
        let apply =
            |p: &mut Preferences, v| p.apply(serde_json::from_value(v).unwrap(), &p.statuses());
        assert!(apply(&mut prefs, json!({"provider":CLAUDE,"fast":false})).is_err());
        // Fast is on where a model offers it, until normal speed is chosen.
        assert!(!status(&prefs, CLAUDE).fast);
        assert!(status(&prefs, OPENAI).fast);
        apply(
            &mut prefs,
            json!({"provider":CLAUDE,"model":"claude-opus-5-5","effort":"high"}),
        )
        .unwrap();
        assert!(status(&prefs, CLAUDE).fast);
        apply(&mut prefs, json!({"provider":CLAUDE,"fast":false})).unwrap();
        assert!(!status(&prefs, CLAUDE).fast);
        assert!(status(&prefs, OPENAI).fast);
        assert!(apply(&mut prefs, json!({"provider":GEMINI,"effort":"ultra"})).is_err());
        assert!(apply(
            &mut prefs,
            json!({"provider":CLAUDE,"model":"claude-fable-5-5"})
        )
        .is_err());
        assert!(apply(&mut prefs, json!({"speech":OPENAI})).is_err());
        prefs.stored.push(OPENAI.into());
        apply(&mut prefs, json!({"speech":OPENAI,"delay":"xhigh"})).unwrap();
        assert_eq!(prefs.delay, Delay::Xhigh);
        assert_eq!(status(&prefs, CLAUDE).effort, Some(Effort::High));
        assert_eq!(status(&prefs, OPENAI).effort, Some(Effort::Low));
    }
    #[test]
    fn normal_speed_does_not_follow_a_switch_to_another_model() {
        let mut prefs = Preferences::default();
        for (id, a, b) in [
            (CLAUDE, "claude-opus-5-5", "claude-fable-5-2"),
            (OPENAI, "gpt-6.3-astra", "gpt-6.2-sol"),
        ] {
            for (model, enable, expected) in [
                (a, Some(false), false),
                (b, None, true),
                (a, None, false),
                (a, Some(true), true),
            ] {
                let change = json!({"provider":id,"model":model,"fast":enable});
                prefs
                    .apply(serde_json::from_value(change).unwrap(), &prefs.statuses())
                    .unwrap();
                assert_eq!(
                    prefs.statuses().iter().find(|p| p.id == id).unwrap().fast,
                    expected
                );
            }
            for e in ["xhigh", "max"] {
                let change = json!({"provider":id,"effort":e});
                assert!(prefs
                    .apply(serde_json::from_value(change).unwrap(), &prefs.statuses())
                    .is_err());
            }
        }
    }

    #[tokio::test]
    async fn preconnection_uses_no_credentials_and_reuses_the_socket_even_after_a_405() {
        use axum::{
            extract::ConnectInfo,
            http::{HeaderMap, Method, StatusCode},
            routing::any,
            Router,
        };
        use std::net::SocketAddr;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/models", listener.local_addr().unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let router = Router::new().route(
            "/models",
            any(
                move |ConnectInfo(addr): ConnectInfo<SocketAddr>,
                      method: Method,
                      headers: HeaderMap,
                      body: String| async move {
                    tx.send((addr, method, headers, body)).unwrap();
                    StatusCode::METHOD_NOT_ALLOWED
                },
            ),
        );
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        preconnect(&http, &url).await;
        http.post(&url).send().await.unwrap();
        let (first, method, headers, body) = rx.try_recv().unwrap();
        let (second, ..) = rx.try_recv().unwrap();
        task.abort();
        assert_eq!(first, second);
        assert_eq!(method, Method::HEAD);
        assert!(body.is_empty());
        for name in ["authorization", "x-api-key", "x-goog-api-key", "cookie"] {
            assert!(!headers.contains_key(name));
        }
    }

    #[test]
    fn preconnect_only_visits_a_selected_configured_provider() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Settings::open(crate::config::Home::at(dir.path()))
            .unwrap()
            .get();
        for (id, expected) in [
            (OPENAI, "api.openai.com"),
            (CLAUDE, "api.anthropic.com"),
            (GEMINI, "generativelanguage.googleapis.com"),
        ] {
            cfg.cloud.stored.clear();
            cfg.cleanup = Some(crate::config::CleanupChoice {
                provider: id.into(),
                model: None,
            });
            assert_eq!(warm_url(&cfg, id), None);
            cfg.cloud.stored = APIS.iter().map(|id| (*id).to_string()).collect();
            let url = reqwest::Url::parse(warm_url(&cfg, id).unwrap()).unwrap();
            assert_eq!(url.scheme(), "https");
            assert_eq!(url.host_str(), Some(expected));
            assert!(url.query().is_none());
            for other in APIS.into_iter().filter(|other| *other != id) {
                assert_eq!(warm_url(&cfg, other), None);
            }
        }
        assert_eq!(warm_url(&cfg, "https://example.com"), None);
    }

    #[test]
    fn removing_a_key_only_resets_the_routes_using_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Settings::open(crate::config::Home::at(dir.path()))
            .unwrap()
            .get();
        cfg.cloud.speech = Some(Route::GeminiApi);
        cfg.cleanup = Some(crate::config::CleanupChoice {
            provider: GEMINI.into(),
            model: None,
        });
        update_key_choices(&mut cfg, GEMINI, true);
        update_key_choices(&mut cfg, OPENAI, false);
        assert_eq!(cfg.cloud.speech, Some(Route::GeminiApi));
        assert!(cfg.cleanup.is_some());
        update_key_choices(&mut cfg, GEMINI, false);
        assert_eq!(cfg.cloud.speech, Some(Route::Local));
        assert!(cfg.cleanup.is_none());
        assert!(cfg.cloud.stored.is_empty());
    }

    #[test]
    fn subscription_migration_is_idempotent_and_cannot_opt_into_an_api() {
        let mut prefs = Preferences::default();
        for (value, expected) in [
            (OPENAI, None),
            ("codex", Some(Route::Codex)),
            ("antigravity", Some(Route::Codex)),
        ] {
            prefs
                .apply(
                    serde_json::from_value(json!({"migrate_speech":value})).unwrap(),
                    &[],
                )
                .unwrap();
            assert_eq!(prefs.speech, expected);
        }
    }

    #[test]
    fn cleanup_starts_at_low_and_offers_off_only_where_supported() {
        use Effort::*;
        let mut prefs = Preferences::default();
        for id in APIS {
            for model in catalog(id).1 {
                let lowest = match model.id.as_str() {
                    "gpt-6.1-terra" | "claude-haiku-5-5" => Some(Off),
                    "claude-sonnet-5-5" => Some(Minimal),
                    _ => None,
                };
                let change = |prefs: &mut Preferences, effort: Option<Effort>| {
                    let value = json!({"provider":id, "model":model.id, "effort":effort});
                    prefs.apply(serde_json::from_value(value).unwrap(), &prefs.statuses())
                };
                prefs.efforts.clear();
                change(&mut prefs, None).unwrap();
                let status = prefs.statuses().into_iter().find(|p| p.id == id).unwrap();
                assert_eq!(status.effort, Some(Low));
                assert_eq!(prefs.effort_for(id, &model), Low);
                for choice in [Off, Minimal, Low, Medium, High] {
                    assert_eq!(
                        change(&mut prefs, Some(choice)).is_ok(),
                        Some(choice) == lowest || matches!(choice, Low | Medium | High)
                    );
                }
                assert_eq!(prefs.effort_for(id, &model), High);
            }
        }
        // A choice one model lacks is not used for another, and is kept.
        let models = catalog(CLAUDE).1;
        let model = |id: &str| models.iter().find(|m| m.id == id).unwrap();
        prefs.efforts.insert(CLAUDE.into(), Off);
        assert_eq!(prefs.effort_for(CLAUDE, model("claude-haiku-5-5")), Off);
        assert_eq!(prefs.effort_for(CLAUDE, model("claude-sonnet-5-5")), Low);
        assert_eq!(prefs.effort_for(CLAUDE, model("claude-haiku-5-5")), Off);
    }

    #[test]
    fn cleanup_sends_the_provider_specific_thinking_controls() {
        let request = TextRequest {
            result: false,
            ..form_request()
        };
        let prefs = Preferences::default();
        for model in catalog(OPENAI).1 {
            let effort = prefs.effort_for(OPENAI, &model);
            let body = openai_body(&model, &request, effort.name(), false);
            assert_eq!(body["reasoning"]["effort"], "low");
            if model.efforts.contains(&Effort::Off) {
                let off = openai_body(&model, &request, Effort::Off.name(), false);
                assert_eq!(off["reasoning"]["effort"], "none");
            }
        }
        for model in catalog(CLAUDE).1 {
            let effort = prefs.effort_for(CLAUDE, &model);
            let body = claude_message(&model, &request, effort.name(), false);
            assert_eq!(body["output_config"]["effort"], "low");
            assert!(body.get("thinking").is_none());
        }
        let models = catalog(CLAUDE).1;
        let model = |id: &str| models.iter().find(|m| m.id == id).unwrap();
        let off = claude_message(
            model("claude-haiku-5-5"),
            &request,
            Effort::Off.name(),
            false,
        );
        assert_eq!(off["output_config"]["effort"], "low");
        assert_eq!(off["thinking"]["type"], "disabled");
        let minimal = claude_message(
            model("claude-sonnet-5-5"),
            &request,
            Effort::Minimal.name(),
            false,
        );
        assert_eq!(minimal["output_config"]["effort"], "low");
        assert_eq!(minimal["thinking"]["type"], "between_tools");
        // Structured results have only been checked with thinking on.
        assert_eq!(Effort::Off.for_request(true), Effort::Low);
        assert_eq!(Effort::Minimal.for_request(true), Effort::Low);
        assert_eq!(Effort::Off.for_request(false), Effort::Off);
    }

    #[test]
    fn claude_fast_is_sent_only_where_offered_and_keeps_the_model_id() {
        let request = TextRequest {
            instructions: "Clean".into(),
            input: "Test".into(),
            model: None,
            result: false,
        };
        for model in catalog(CLAUDE).1 {
            let standard = claude_message(&model, &request, "low", false);
            assert!(standard.get("speed").is_none());
            let fast = claude_message(&model, &request, "low", true);
            assert_eq!(fast["model"], model.id);
            assert_eq!(fast["output_config"]["effort"], "low");
            let supports_fast = matches!(model.id.as_str(), "claude-opus-5-5" | "claude-fable-5-2");
            assert_eq!(fast["speed"] == "fast", supports_fast);
        }
    }

    #[test]
    fn only_reply_text_is_returned() {
        let content = json!([{"type":"thinking","text":"internal"},{"type":"text","text":"one"},{"type":"text","text":" two"}]);
        assert_eq!(parts(&content, Some("text")).unwrap(), "one two");
        assert!(parts(&json!([{"thought":true,"text":"private"}]), None).is_err());
    }

    fn form_request() -> TextRequest {
        TextRequest {
            instructions: "Write.".into(),
            input: "Say hi".into(),
            model: None,
            result: true,
        }
    }

    #[test]
    fn a_text_request_offers_no_tool() {
        let request = TextRequest {
            result: false,
            ..form_request()
        };
        let model = &catalog(CLAUDE).1[0];
        for body in [
            openai_body(model, &request, "low", false),
            claude_message(model, &request, "low", false),
            gemini_body(&request, "low"),
        ] {
            assert!(body.get("tools").is_none(), "{body}");
            assert!(body.get("tool_choice").is_none(), "{body}");
            assert!(body.get("toolConfig").is_none(), "{body}");
        }
    }

    #[test]
    fn openai_returns_the_one_call_of_the_result_function() {
        let model = &catalog(OPENAI).1[0];
        let body = openai_body(model, &form_request(), "low", false);
        assert_eq!(body["tools"][0]["name"], "result");
        assert_eq!(body["tool_choice"]["name"], "result");
        assert_eq!(body["store"], false);
        let call = |name: &str, arguments: &str| json!({"type":"function_call","name":name,"arguments":arguments});
        let reply = |output: Vec<Value>, status: &str| {
            openai_reply(&json!({"status":status,"output":output}), true)
        };
        let form = r#"{"status":"answer","text":"Yes.","reason":""}"#;
        let message = json!({"type":"message","content":[{"type":"output_text","text":"Yes."}]});
        match reply(vec![message.clone(), call("result", form)], "completed").unwrap() {
            Reply::Result(form) => assert_eq!(form.text, "Yes."),
            other => panic!("{other:?}"),
        }
        for (output, status) in [
            (vec![message.clone()], "completed"),
            (
                vec![call("result", form), call("result", form)],
                "completed",
            ),
            (vec![call("web_search", form)], "completed"),
            (vec![call("result", "{\"status\":")], "completed"),
            (vec![call("result", form)], "incomplete"),
        ] {
            assert!(reply(output, status).is_err());
        }
        // Text is read as before.
        let text = openai_reply(&json!({"status":"completed","output":[message]}), false);
        assert_eq!(text.unwrap(), Reply::Text("Yes.".into()));
    }

    #[test]
    fn claude_is_asked_for_at_most_one_call_without_forcing_it() {
        for model in catalog(CLAUDE).1 {
            let body = claude_message(&model, &form_request(), "low", false);
            assert_eq!(body["tools"][0]["name"], "result");
            assert_eq!(body["tools"][0]["strict"], true);
            assert_eq!(
                body["tools"][0]["input_schema"]["additionalProperties"],
                false
            );
            // Opus 5.5, Sonnet 5.5 and Fable 5.2 refuse a forced choice.
            assert_eq!(
                body["tool_choice"],
                json!({"type":"auto","disable_parallel_tool_use":true})
            );
        }
        let tool = |name: &str, input: Value| json!({"type":"tool_use","id":"t","name":name,"input":input});
        let reply = |content: Vec<Value>, stop: &str| {
            claude_reply(&json!({"stop_reason":stop,"content":content}), true)
        };
        let form = json!({"status":"write","text":"Hi."});
        let thinking = json!({"type":"thinking","thinking":""});
        match reply(vec![thinking, tool("result", form.clone())], "tool_use").unwrap() {
            Reply::Result(form) => assert_eq!(form.text, "Hi."),
            other => panic!("{other:?}"),
        }
        let text = json!({"type":"text","text":"Hi."});
        for (content, stop) in [
            (vec![text.clone()], "end_turn"),
            (vec![tool("result", form.clone())], "max_tokens"),
            (vec![tool("result", form.clone())], "refusal"),
            (
                vec![tool("result", form.clone()), tool("result", form.clone())],
                "tool_use",
            ),
            (vec![tool("other", form.clone())], "tool_use"),
            (vec![tool("result", json!({"status":"insert"}))], "tool_use"),
            (vec![text.clone()], "tool_use"),
        ] {
            assert!(reply(content, stop).is_err());
        }
        let plain = claude_reply(&json!({"stop_reason":"end_turn","content":[text]}), false);
        assert_eq!(plain.unwrap(), Reply::Text("Hi.".into()));
    }

    #[test]
    fn gemini_must_call_the_result_function_once() {
        let body = gemini_body(&form_request(), "low");
        let declaration = &body["tools"][0]["functionDeclarations"][0];
        assert_eq!(declaration["name"], "result");
        assert_eq!(declaration["parameters"]["required"], json!(["status"]));
        assert_eq!(body["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
        assert_eq!(
            body["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
            json!(["result"])
        );
        let call = |name: &str, args: Value| json!({"functionCall":{"name":name,"args":args}});
        let reply = |parts: Vec<Value>, finish: &str| {
            gemini_reply(
                &json!({"candidates":[{"finishReason":finish,"content":{"parts":parts}}]}),
                true,
            )
        };
        let form = json!({"status":"cannot_apply","reason":"Select the text to change first"});
        match reply(vec![call("result", form.clone())], "STOP").unwrap() {
            Reply::Result(form) => assert_eq!(form.reason, "Select the text to change first"),
            other => panic!("{other:?}"),
        }
        let text = json!({"text":"Hello"});
        for (parts, finish) in [
            (vec![text.clone()], "STOP"),
            (
                vec![call("result", form.clone())],
                "MALFORMED_FUNCTION_CALL",
            ),
            (
                vec![call("result", form.clone()), call("result", form.clone())],
                "STOP",
            ),
            (vec![call("search", form.clone())], "STOP"),
            (
                vec![call("result", json!({"status":"write","text":["Hi"]}))],
                "STOP",
            ),
            (vec![call("result", Value::Null)], "STOP"),
        ] {
            assert!(reply(parts, finish).is_err());
        }
        let plain = gemini_reply(
            &json!({"candidates":[{"finishReason":"STOP","content":{"parts":[text]}}]}),
            false,
        );
        assert_eq!(plain.unwrap(), Reply::Text("Hello".into()));
    }

    #[test]
    fn openai_realtime_and_batch_are_mutually_exclusive() {
        let mut prefs: Preferences = serde_json::from_value(json!({"stored":[OPENAI]})).unwrap();
        let change = |value| serde_json::from_value::<Change>(value).unwrap();
        assert!(!change(json!({"openai_realtime": true})).only_local_speech());
        assert!(prefs
            .apply(
                change(json!({"openai_batch": true, "openai_realtime": true})),
                &[]
            )
            .is_err());
        prefs
            .apply(change(json!({"openai_realtime": true})), &[])
            .unwrap();
        assert!(prefs.openai_realtime && !prefs.openai_batch);
        prefs
            .apply(change(json!({"openai_batch": true})), &[])
            .unwrap();
        assert!(prefs.openai_batch && !prefs.openai_realtime);
        prefs
            .apply(change(json!({"openai_batch": false})), &[])
            .unwrap();
        assert!(!prefs.openai_batch && !prefs.openai_realtime);
    }

    #[tokio::test]
    async fn gpt_transcribe_multipart_sends_sanitized_keywords_and_languages() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut expected: Option<usize> = None;
            loop {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if expected.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        let len = headers
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected = Some(pos + 4 + len);
                    }
                }
                if expected.is_some_and(|total| buf.len() >= total) {
                    break;
                }
            }
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 17\r\n\r\n{\"text\":\"hello\"}")
                .await;
            String::from_utf8_lossy(&buf).into_owned()
        });
        let form = openai_transcribe_form(
            vec![1, 2, 3, 4],
            &["TalkMate".into(), "Siobhan\n<x>".into(), "talkmate".into()],
            &["EN".into(), "zh-CN".into(), "bad".into()],
        )
        .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let _ = http
            .post(format!("http://{addr}/v1/audio/transcriptions"))
            .multipart(form)
            .send()
            .await
            .unwrap();
        let raw = server.await.unwrap();
        assert!(
            raw.contains("name=\"keywords[]\"\r\n\r\nTalkMate\r\n"),
            "{raw}"
        );
        assert!(
            raw.contains("name=\"keywords[]\"\r\n\r\nSiobhan x\r\n"),
            "{raw}"
        );
        assert_eq!(raw.matches("name=\"keywords[]\"").count(), 2);
        assert!(raw.contains("name=\"languages[]\"\r\n\r\nen\r\n"), "{raw}");
        assert!(
            raw.contains("name=\"languages[]\"\r\n\r\nzh-cn\r\n"),
            "{raw}"
        );
        assert_eq!(raw.matches("name=\"languages[]\"").count(), 2);
    }
}
