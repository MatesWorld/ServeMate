//! The ChatGPT text provider: the user's ChatGPT plan through OpenAI's
//! "Sign in with ChatGPT" for open-source apps.
//!
//! Sign-in is OAuth with PKCE and a loopback callback, so it happens in a
//! browser on this computer. The first sign-in registers this install and
//! OpenAI issues it a client id; later sign-ins reuse that id. Requests go
//! straight to the Responses API with the access token, which is refreshed
//! before it runs out.
//!
//! The models are the ones OpenAI lists for the signed-in account, asked
//! again once a minute, so a new ChatGPT model shows up without a new
//! ServeMate. A new model is only listed: it never becomes the default while
//! the one in use is still offered.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use base64::Engine;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, Mutex};

use super::{Action, ModelInfo, Problem, ProviderKind, ProviderStatus, TextError, TextRequest};
use crate::config::{random_token, Effort, Settings};

pub const ID: &str = "chatgpt";
const NAME: &str = "ChatGPT";

const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const DISCOVERY_URL: &str = "https://auth.openai.com/.well-known/openid-configuration";
const RESOURCE: &str = "https://api.openai.com/v1";
/// The client id of an install OpenAI has not registered yet.
const UNREGISTERED_CLIENT: &str = "dynamic_agent_client";
/// What the user sees this install called on OpenAI's consent page.
const AGENT_NAME: &str = "ServeMate";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// OpenAI matches the callback's host and path exactly; only the port may
/// differ between sign-ins.
const CALLBACK_PORT: u16 = 1455;
const CALLBACK_PATH: &str = "/auth/callback";

const SIGN_IN_FILE: &str = "chatgpt.json";
const HOST_FILE: &str = "chatgpt-host.json";

/// How long the browser has to come back from a sign-in.
const SIGN_IN_WINDOW: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// An access token this close to its end is refreshed first.
const REFRESH_MARGIN_SECONDS: u64 = 300;
/// Allow for the fetch timeout before the next one-minute refresh.
const MODEL_LIST_LIFETIME: Duration = Duration::from_secs(60 - MODEL_LIST_TIMEOUT.as_secs());
/// A model list that could not be fetched is not asked for again sooner.
const MODEL_LIST_RETRY: Duration = Duration::from_secs(60);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// The models a request without one prefers, best first. The small models
/// clean a dictation as well as the large ones and answer more steadily
/// (measured November 2026); the first one the account offers is used.
const PREFERRED_MODELS: [&str; 2] = ["gpt-5.6-luna", "gpt-6-luna"];

// Regular ChatGPT uses the Responses API. Codex has its own model list.
// These models answer with reasoning turned off; the rest use the default list.
fn model_efforts(model: &str) -> &'static [Effort] {
    use Effort::*;
    match model {
        "gpt-5.6-luna" | "gpt-6-luna" | "gpt-6.1-terra" => &[Off, Low, Medium, High, Xhigh, Max],
        _ => &[],
    }
}

/// The saved effort, or Low where the model cannot use it.
fn cleanup_effort(model: &str, saved: Effort) -> Effort {
    match saved {
        Effort::Off if model_efforts(model).contains(&Effort::Off) => Effort::Off,
        Effort::Off | Effort::Minimal => Effort::Low,
        effort => effort,
    }
}

/// What is saved of a sign-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignIn {
    /// The id OpenAI issued this install. Kept when the tokens are lost, so
    /// the next sign-in does not register a second install.
    client_id: String,
    #[serde(default)]
    tokens: Option<Tokens>,
    /// Lets OpenAI skip the account picker at the next sign-in.
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    account: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    /// Seconds since 1970.
    expires_at: u64,
}

/// This computer's name to OpenAI: opaque, stable, and not a secret.
#[derive(Debug, Serialize, Deserialize)]
struct Host {
    id: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    #[serde(default)]
    id_token: Option<String>,
    expires_in: u64,
    #[serde(default)]
    scope: String,
}

pub struct ChatGpt {
    settings: Arc<Settings>,
    http: reqwest::Client,
    models_url: String,
    /// Held across a token refresh, so two requests never spend the same
    /// refresh token: OpenAI replaces it on every use.
    refreshing: Mutex<()>,
    models: Mutex<Listed>,
    /// The default a request without a model last ran. It stays the default
    /// while the account offers it, whatever models are added.
    last_default: std::sync::Mutex<Option<String>>,
    pending_sign_in: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Counts sign-ins started and sign-outs. A sign-in saves itself only
    /// while this still holds its own number.
    sign_in_turn: AtomicU64,
}

/// A sign-in that waits for the browser.
pub struct StartedSignIn {
    /// The page to open in a browser on this computer.
    pub url: String,
    /// The signed-in account's email, or why sign-in failed.
    pub finished: oneshot::Receiver<Result<Option<String>, String>>,
}

impl ChatGpt {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self {
            settings,
            models_url: format!("{RESOURCE}/models"),
            http: reqwest::Client::builder()
                .pool_idle_timeout(Duration::from_secs(600))
                .tcp_keepalive(Duration::from_secs(30))
                .build()
                .expect("ChatGPT HTTP client"),
            refreshing: Mutex::new(()),
            models: Mutex::new(Listed::default()),
            last_default: std::sync::Mutex::new(None),
            pending_sign_in: Mutex::new(None),
            sign_in_turn: AtomicU64::new(0),
        }
    }

    fn saved(&self) -> Option<SignIn> {
        match self.settings.home().read(SIGN_IN_FILE) {
            Ok(saved) => saved,
            Err(error) => {
                log::warn!("ChatGPT sign-in could not be read: {error:#}");
                None
            }
        }
    }

    pub async fn status(&self) -> ProviderStatus {
        let account = || self.saved().filter(|saved| saved.tokens.is_some());
        let mut saved = account();
        let models = if saved.is_some() {
            match self.models().await {
                Ok(models) => models,
                Err(error) => {
                    // A rejected token may have been cleared or replaced during the request.
                    if error.problem == Problem::NotSignedIn {
                        saved = account();
                    }
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let signed_in = saved.is_some();
        let default_model = self.default_model(&models);
        let effort = cleanup_effort(
            default_model.as_deref().unwrap_or_default(),
            self.settings.get().chatgpt_effort,
        );
        ProviderStatus {
            id: ID,
            name: NAME,
            kind: ProviderKind::Chat,
            ready: signed_in,
            problem: (!signed_in).then_some(Problem::NotSignedIn),
            action: Some(if signed_in {
                Action::Use
            } else {
                Action::SignIn
            }),
            link: None,
            writing_style: true,
            result: true,
            account: saved.and_then(|saved| saved.account),
            dictation_model: None,
            default_model,
            models,
            fast: false,
            fast_allowed: false,
            fast_refused: false,
            effort: Some(effort),
            version: None,
            latest_version: None,
            install: None,
        }
    }

    /// The chosen model, else the default in use while the account still
    /// offers it, else the first preferred model it offers, else its first.
    fn default_model(&self, models: &[ModelInfo]) -> Option<String> {
        if let Some(chosen) = self.settings.get().chatgpt_model {
            return Some(chosen);
        }
        let offered = |id: &str| models.iter().any(|model| model.id == id);
        let mut last = self
            .last_default
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let default = last
            .clone()
            .filter(|last| offered(last))
            .or_else(|| {
                PREFERRED_MODELS
                    .iter()
                    .find(|preferred| offered(preferred))
                    .map(|preferred| preferred.to_string())
            })
            .or_else(|| models.first().map(|model| model.id.clone()));
        if default.is_some() {
            last.clone_from(&default);
        }
        default
    }

    /// Starts a sign-in: listens for the browser's callback and returns the
    /// page to open. A sign-in already waiting is dropped.
    pub async fn begin_sign_in(self: &Arc<Self>) -> Result<StartedSignIn, TextError> {
        let mut pending = self.pending_sign_in.lock().await;
        if let Some(previous) = pending.take() {
            previous.abort();
            // Wait for it to let go of the callback port.
            let _ = previous.await;
        }
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", CALLBACK_PORT))
            .await
            .map_err(|error| {
                TextError::upstream(format!(
                    "port {CALLBACK_PORT} is needed for sign-in and is in use: {error}"
                ))
            })?;
        let redirect_uri = format!("http://127.0.0.1:{CALLBACK_PORT}{CALLBACK_PATH}");
        let attempt = Attempt {
            verifier: random_token(48),
            state: random_token(24),
            redirect_uri,
            saved_client: self.saved().map(|saved| saved.client_id),
            turn: self.sign_in_turn.fetch_add(1, Ordering::SeqCst) + 1,
        };
        let url = self.authorize_url(&attempt).map_err(TextError::upstream)?;

        let (finished_sender, finished) = oneshot::channel();
        let (done_sender, done) = oneshot::channel::<()>();
        let callback = Arc::new(Callback {
            provider: Arc::clone(self),
            attempt,
            outcome: std::sync::Mutex::new(Some((finished_sender, done_sender))),
        });
        let app = axum::Router::new()
            .route(CALLBACK_PATH, get(receive_callback))
            .with_state(callback);
        *pending = Some(tokio::spawn(async move {
            let serve = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = done.await;
            });
            if tokio::time::timeout(SIGN_IN_WINDOW, serve).await.is_err() {
                log::info!("ChatGPT sign-in was not completed in time");
            }
        }));
        Ok(StartedSignIn { url, finished })
    }

    fn authorize_url(&self, attempt: &Attempt) -> anyhow::Result<String> {
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(attempt.verifier.as_bytes()));
        let mut url = url::Url::parse(AUTHORIZE_URL)?;
        {
            let mut query = url.query_pairs_mut();
            match &attempt.saved_client {
                Some(client_id) => {
                    query.append_pair("client_id", client_id);
                    if let Some(id_token) = self.saved().and_then(|saved| saved.id_token) {
                        query.append_pair("id_token_hint", &id_token);
                    }
                }
                None => {
                    query.append_pair("client_id", UNREGISTERED_CLIENT);
                    query.append_pair("agent_name_hint", AGENT_NAME);
                }
            }
            query
                .append_pair("ext_agent_host_id", &self.host_id()?)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", &attempt.redirect_uri)
                .append_pair("scope", SCOPE)
                .append_pair("resource", RESOURCE)
                .append_pair("state", &attempt.state)
                .append_pair("nonce", &random_token(24))
                .append_pair("code_challenge_method", "S256")
                .append_pair("code_challenge", &challenge);
        }
        Ok(url.into())
    }

    /// This computer's id, made once and kept.
    fn host_id(&self) -> anyhow::Result<String> {
        let home = self.settings.home();
        if let Some(host) = home.read::<Host>(HOST_FILE)? {
            return Ok(host.id);
        }
        let host = Host {
            id: format!("urn:uuid:{}", uuid::Uuid::new_v4()),
        };
        home.write(HOST_FILE, &host)?;
        Ok(host.id)
    }

    /// Finishes a sign-in from the browser's callback.
    async fn complete_sign_in(
        &self,
        attempt: &Attempt,
        callback: CallbackQuery,
    ) -> Result<Option<String>, String> {
        if callback.state.as_deref() != Some(attempt.state.as_str()) {
            return Err("the sign-in reply does not belong to this sign-in".into());
        }
        if let Some(error) = callback.error {
            return Err(match error.as_str() {
                "access_denied" => "access was not allowed".into(),
                other => format!("OpenAI refused the sign-in ({other})"),
            });
        }
        let code = callback.code.ok_or("the sign-in reply has no code")?;
        // A first sign-in learns its client id here; a later one may get none
        // back and must never get a different one.
        let client_id = match (&attempt.saved_client, callback.client_id) {
            (Some(saved), Some(issued)) if *saved != issued => {
                return Err("OpenAI answered for a different install".into());
            }
            (Some(saved), _) => saved.clone(),
            (None, Some(issued)) => issued,
            (None, None) => return Err("OpenAI did not register this install".into()),
        };
        let tokens = self
            .request_tokens(&[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", &code),
                ("code_verifier", &attempt.verifier),
                ("redirect_uri", &attempt.redirect_uri),
                ("resource", RESOURCE),
            ])
            .await
            .map_err(|error| error.message)?;
        if !tokens
            .scope
            .split(' ')
            .any(|scope| scope == "chatgpt.tokens.use.direct")
        {
            return Err("this ChatGPT account cannot share its plan with apps".into());
        }
        // The token came straight from OpenAI over TLS, so its claims are
        // read without checking its signature; the email is only shown.
        let account = tokens.id_token.as_deref().and_then(email_claim);
        let sign_in = SignIn {
            client_id,
            account: account.clone(),
            id_token: tokens.id_token.clone(),
            tokens: Some(tokens.into_tokens()),
        };
        {
            // A refresh in flight must not write the old sign-in over this one.
            let _refreshing = self.refreshing.lock().await;
            // A sign-out, or a newer sign-in, since this one started wins.
            if self.sign_in_turn.load(Ordering::SeqCst) != attempt.turn {
                return Err("the sign-in was cancelled".into());
            }
            self.settings
                .home()
                .write(SIGN_IN_FILE, &sign_in)
                .map_err(|error| format!("{error:#}"))?;
        }
        *self.models.lock().await = Listed::default();
        Ok(account)
    }

    async fn request_tokens(&self, form: &[(&str, &str)]) -> Result<TokenResponse, TextError> {
        let response = self
            .http
            .post(TOKEN_URL)
            .timeout(REQUEST_TIMEOUT)
            .form(form)
            .send()
            .await
            .map_err(|error| {
                TextError::upstream(format!("OpenAI sign-in is unreachable: {error}"))
            })?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let code = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|body| body.get("error")?.as_str().map(str::to_string))
                .unwrap_or_else(|| status.to_string());
            // OpenAI's codes for a refresh token that can no longer be used.
            let problem = if code.contains("invalid_grant") || code.contains("token") {
                Problem::NotSignedIn
            } else {
                Problem::Upstream
            };
            return Err(TextError::new(
                problem,
                format!("OpenAI did not issue a token ({code})"),
            ));
        }
        serde_json::from_str(&body).map_err(|error| {
            TextError::upstream(format!("OpenAI's token reply is not valid: {error}"))
        })
    }

    /// An access token good for at least a few minutes.
    async fn access_token(&self) -> Result<String, TextError> {
        let _refreshing = self.refreshing.lock().await;
        let not_signed_in = || TextError::new(Problem::NotSignedIn, "ChatGPT is not signed in");
        let mut saved = self.saved().ok_or_else(not_signed_in)?;
        let tokens = saved.tokens.clone().ok_or_else(not_signed_in)?;
        if tokens.expires_at > now() + REFRESH_MARGIN_SECONDS {
            return Ok(tokens.access_token);
        }
        let refreshed = self
            .request_tokens(&[
                ("grant_type", "refresh_token"),
                ("client_id", &saved.client_id),
                ("refresh_token", &tokens.refresh_token),
                ("resource", RESOURCE),
            ])
            .await;
        let refreshed = match refreshed {
            Ok(refreshed) => refreshed,
            Err(error) => {
                if error.problem == Problem::NotSignedIn {
                    // The sign-in is over; keep the install's id for the next.
                    saved.tokens = None;
                    if let Err(error) = self.settings.home().write(SIGN_IN_FILE, &saved) {
                        log::warn!("ChatGPT sign-in could not be cleared: {error:#}");
                    }
                }
                return Err(error);
            }
        };
        if refreshed.id_token.is_some() {
            saved.id_token = refreshed.id_token.clone();
        }
        let tokens = refreshed.into_tokens();
        saved.tokens = Some(tokens.clone());
        self.settings
            .home()
            .write(SIGN_IN_FILE, &saved)
            .map_err(|error| TextError::upstream(format!("{error:#}")))?;
        Ok(tokens.access_token)
    }

    /// The models the signed-in account may use, in OpenAI's order. The list
    /// is refreshed after a minute. When OpenAI cannot be
    /// reached, the last list stays in use.
    async fn models(&self) -> Result<Vec<ModelInfo>, TextError> {
        {
            let listed = self.models.lock().await;
            let resting = listed
                .failed
                .is_some_and(|at| at.elapsed() < MODEL_LIST_RETRY);
            if let Some((at, models)) = &listed.models {
                if resting || at.elapsed() < MODEL_LIST_LIFETIME {
                    return Ok(models.clone());
                }
            } else if resting {
                return Err(TextError::upstream(
                    "OpenAI's model list could not be fetched; it is asked for again soon",
                ));
            }
        }
        // A sign-in or sign-out while the list is fetched makes it another
        // account's: it is not kept.
        let turn = self.sign_in_turn.load(Ordering::SeqCst);
        let fetched = self.fetch_models().await;
        let mut listed = self.models.lock().await;
        if self.sign_in_turn.load(Ordering::SeqCst) != turn {
            return Ok(listed
                .models
                .as_ref()
                .map(|(_, models)| models.clone())
                .unwrap_or_default());
        }
        match fetched {
            Ok(models) => {
                *listed = Listed {
                    models: Some((Instant::now(), models.clone())),
                    failed: None,
                };
                Ok(models)
            }
            // `refused` already forgot the list.
            Err(error) if error.problem == Problem::NotSignedIn => Err(error),
            Err(error) => {
                listed.failed = Some(Instant::now());
                match &listed.models {
                    Some((_, models)) => {
                        log::warn!("ChatGPT's model list was kept: {error}");
                        Ok(models.clone())
                    }
                    None => Err(error),
                }
            }
        }
    }

    /// Asks OpenAI which models the signed-in account may use.
    async fn fetch_models(&self) -> Result<Vec<ModelInfo>, TextError> {
        // The list's lock is not held while the token is fetched: a refresh
        // takes its own lock, and sign-out takes both.
        let token = self.access_token().await?;
        let response = self
            .http
            .get(&self.models_url)
            .timeout(MODEL_LIST_TIMEOUT)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|error| TextError::upstream(format!("OpenAI is unreachable: {error}")))?;
        if !response.status().is_success() {
            return Err(self.refused(&token, refusal(response).await).await);
        }
        let list: ModelList = response.json().await.map_err(|error| {
            TextError::upstream(format!("OpenAI's model list is not valid: {error}"))
        })?;
        Ok(listed_models(list))
    }

    /// Retry immediately without losing the fallback if the account is offline.
    pub async fn check_again(&self) {
        let mut listed = self.models.lock().await;
        listed.failed = None;
        if let Some((at, _)) = &mut listed.models {
            *at = Instant::now()
                .checked_sub(MODEL_LIST_LIFETIME)
                .unwrap_or(*at);
        }
    }

    /// Gets ready for a request that is about to come: a token that is not
    /// about to expire and an open connection to OpenAI, so the request
    /// itself waits for neither.
    pub async fn warm(&self, needs_default: bool) {
        if needs_default && self.settings.get().chatgpt_model.is_none() {
            // Resolve a stale model list before the transcript arrives.
            let _ = self.models().await;
        }
        let Ok(token) = self.access_token().await else {
            return;
        };
        // Any answer will do; the connection it came over stays open.
        let _ = self
            .http
            .head(format!("{RESOURCE}/models"))
            .timeout(REQUEST_TIMEOUT)
            .bearer_auth(token)
            .send()
            .await;
    }

    pub async fn generate(&self, request: TextRequest) -> Result<super::GeneratedText, TextError> {
        let model = match request.model.or_else(|| self.settings.get().chatgpt_model) {
            Some(model) => model,
            None => {
                let models = self.models().await?;
                self.default_model(&models)
                    .ok_or_else(|| TextError::upstream("this ChatGPT account offers no models"))?
            }
        };
        let token = self.access_token().await?;
        let effort = cleanup_effort(&model, self.settings.get().chatgpt_effort);
        let mut body = serde_json::json!({
            "model": model,
            "instructions": request.instructions,
            "input": [{ "role": "user", "content": request.input }],
            "reasoning": { "effort": effort.for_request(request.result).name() },
            // The plan route keeps no history and only streams.
            "store": false,
            "stream": true,
        });
        if request.result {
            super::result::ask_openai(&mut body);
        }
        let reply = async {
            let response = self
                .http
                .post(format!("{RESOURCE}/responses"))
                .bearer_auth(&token)
                .json(&body)
                .send()
                .await
                .map_err(|error| TextError::upstream(format!("OpenAI is unreachable: {error}")))?;
            if !response.status().is_success() {
                return Err(refusal(response).await);
            }
            read_reply(response, request.result).await
        };
        let reply = tokio::time::timeout(REQUEST_TIMEOUT, reply)
            .await
            .map_err(|_| TextError::new(Problem::Timeout, "ChatGPT did not answer in time"))?;
        match reply {
            Ok(reply) => Ok(reply),
            Err(error) => Err(self.refused(&token, error).await),
        }
    }

    /// Takes note of why OpenAI refused a request sent with `token`. When the
    /// account no longer accepts the token, the sign-in is over: its tokens
    /// are forgotten, so the status says at once that nobody is signed in.
    /// The install's id is kept for the next sign-in.
    async fn refused(&self, token: &str, error: TextError) -> TextError {
        if error.problem != Problem::NotSignedIn {
            return error;
        }
        {
            let _refreshing = self.refreshing.lock().await;
            // A newer sign-in or a renewed token is not the one refused.
            let refused = |tokens: &Tokens| tokens.access_token == token;
            if let Some(mut saved) = self.saved() {
                if saved.tokens.take_if(|tokens| refused(tokens)).is_some() {
                    if let Err(error) = self.settings.home().write(SIGN_IN_FILE, &saved) {
                        log::warn!("ChatGPT sign-in could not be cleared: {error:#}");
                    }
                }
            }
        }
        *self.models.lock().await = Listed::default();
        error
    }

    /// Forgets the sign-in and tells OpenAI the refresh token is done.
    pub async fn sign_out(&self) -> Result<(), TextError> {
        // A sign-in still waiting for its browser must not sign back in.
        if let Some(pending) = self.pending_sign_in.lock().await.take() {
            pending.abort();
        }
        *self.models.lock().await = Listed::default();
        let _refreshing = self.refreshing.lock().await;
        // Its callback may already be exchanging its code.
        self.sign_in_turn.fetch_add(1, Ordering::SeqCst);
        if let Some(SignIn {
            client_id,
            tokens: Some(tokens),
            ..
        }) = self.saved()
        {
            // Best effort: the sign-in is removed here either way.
            if let Err(error) = self.revoke(&client_id, &tokens.refresh_token).await {
                log::warn!("ChatGPT sign-in could not be revoked at OpenAI: {error}");
            }
        }
        self.settings
            .home()
            .remove(SIGN_IN_FILE)
            .map_err(|error| TextError::upstream(format!("{error:#}")))
    }
}

impl ChatGpt {
    /// Ends the refresh token at OpenAI, at the address OpenAI publishes.
    async fn revoke(&self, client_id: &str, refresh_token: &str) -> Result<(), reqwest::Error> {
        let discovery: serde_json::Value = self
            .http
            .get(DISCOVERY_URL)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let Some(endpoint) = discovery
            .get("revocation_endpoint")
            .and_then(|endpoint| endpoint.as_str())
        else {
            return Ok(());
        };
        self.http
            .post(endpoint)
            .timeout(REQUEST_TIMEOUT)
            .form(&[
                ("token", refresh_token),
                ("token_type_hint", "refresh_token"),
                ("client_id", client_id),
            ])
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

impl TokenResponse {
    fn into_tokens(self) -> Tokens {
        Tokens {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_at: now() + self.expires_in,
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The `email` claim of an ID token, unverified.
fn email_claim(id_token: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims.get("email")?.as_str().map(str::to_string)
}

/// What is known of the account's model list.
#[derive(Default)]
struct Listed {
    /// The last list OpenAI gave, and when.
    models: Option<(Instant, Vec<ModelInfo>)>,
    /// When fetching it last failed.
    failed: Option<Instant>,
}

/// The models of OpenAI's list that it shows in model pickers.
fn listed_models(list: ModelList) -> Vec<ModelInfo> {
    list.models
        .into_iter()
        .filter(|model| model.visibility.as_deref().unwrap_or("list") == "list")
        .map(|model| ModelInfo {
            efforts: model_efforts(&model.slug).to_vec(),
            name: model.display_name.unwrap_or_else(|| model.slug.clone()),
            id: model.slug,
            fast: false,
        })
        .collect()
}

#[derive(Deserialize)]
struct ModelList {
    #[serde(default)]
    models: Vec<ListedModel>,
}

#[derive(Deserialize)]
struct ListedModel {
    slug: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
}

/// One sign-in attempt's secrets.
struct Attempt {
    verifier: String,
    state: String,
    redirect_uri: String,
    /// The install's client id, when an earlier sign-in registered it.
    saved_client: Option<String>,
    /// This sign-in's number in [`ChatGpt::sign_in_turn`].
    turn: u64,
}

type Outcome = (
    oneshot::Sender<Result<Option<String>, String>>,
    oneshot::Sender<()>,
);

struct Callback {
    provider: Arc<ChatGpt>,
    attempt: Attempt,
    /// Taken by the first callback: an attempt completes once.
    outcome: std::sync::Mutex<Option<Outcome>>,
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

async fn receive_callback(
    State(callback): State<Arc<Callback>>,
    Query(query): Query<CallbackQuery>,
) -> Html<String> {
    let Some((finished, done)) = callback
        .outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    else {
        return page("This sign-in is already complete.");
    };
    let result = callback
        .provider
        .complete_sign_in(&callback.attempt, query)
        .await;
    let message = match &result {
        Ok(_) => "ChatGPT is signed in. You can close this tab.".to_string(),
        Err(error) => format!("Sign-in failed: {error}."),
    };
    let _ = finished.send(result);
    let _ = done.send(());
    page(&message)
}

fn page(message: &str) -> Html<String> {
    let message = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Html(format!(
        "<!doctype html><meta charset=utf-8><title>ServeMate</title>\
         <body style=\"font:16px system-ui;margin:4rem auto;max-width:28rem\">{message}</body>"
    ))
}

/// Why OpenAI answered a request with an error status.
async fn refusal(response: reqwest::Response) -> TextError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let parsed = serde_json::from_str::<serde_json::Value>(&body).ok();
    let error = parsed.as_ref().and_then(|body| body.get("error"));
    if error.is_some_and(|error| crate::problem::model_refused(status.as_u16(), error)) {
        return TextError::new(Problem::UnknownModel, "Model unavailable");
    }
    let code = error.and_then(|e| e["code"].as_str()).unwrap_or_default();
    let detail = error
        .and_then(|error| error.get("message"))
        .or_else(|| parsed.as_ref().and_then(|body| body.get("detail")))
        .and_then(|message| message.as_str())
        .unwrap_or(&body);
    TextError::new(
        problem_for(status.as_u16(), code),
        format!("OpenAI answered {status}: {}", detail.trim()),
    )
}

fn problem_for(status: u16, code: &str) -> Problem {
    match (status, code) {
        (_, "subscription_sharing_usage_limit_exceeded") | (429, _) => Problem::UsageLimit,
        (401, _) | (_, "subscription_sharing_invalid_user") => Problem::NotSignedIn,
        (400, _) => Problem::BadRequest,
        _ => Problem::Upstream,
    }
}

/// Reads a streamed reply to its end: its text, or with `form` its `result`
/// form.
async fn read_reply(
    response: reqwest::Response,
    form: bool,
) -> Result<super::GeneratedText, TextError> {
    let mut events = ServerEvents::default();
    let mut reply = Reply {
        form,
        ..Reply::default()
    };
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| TextError::upstream(format!("OpenAI's reply broke off: {error}")))?;
        for event in events.push(&chunk) {
            if let Some(result) = reply.take(&event) {
                return result.map(|reply| super::GeneratedText {
                    reply,
                    usage: super::TokenUsage::openai(&event["response"]),
                });
            }
        }
    }
    Err(TextError::upstream("OpenAI's reply ended early"))
}

/// Splits a server-sent event stream into the JSON of its `data:` lines.
#[derive(Default)]
struct ServerEvents {
    buffer: Vec<u8>,
}

impl ServerEvents {
    fn push(&mut self, bytes: &[u8]) -> Vec<serde_json::Value> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            if let Some(data) = line.trim().strip_prefix("data:") {
                if let Ok(event) = serde_json::from_str(data.trim()) {
                    events.push(event);
                }
            }
        }
        events
    }
}

/// A reply being assembled from its events.
#[derive(Default)]
struct Reply {
    text: String,
    /// Whether the reply is the `result` form, as the one call of its tool.
    form: bool,
    calls: Vec<Result<super::result::Form, TextError>>,
}

impl Reply {
    /// Takes one event; returns the reply once the event ends it.
    fn take(&mut self, event: &serde_json::Value) -> Option<Result<super::Reply, TextError>> {
        match event.get("type")?.as_str()? {
            "response.output_text.delta" => {
                self.text.push_str(event.get("delta")?.as_str()?);
                None
            }
            "response.output_item.done" => {
                self.calls
                    .extend(super::result::openai_call(event.get("item")?));
                None
            }
            "response.completed" if self.form => {
                let mut calls = std::mem::take(&mut self.calls);
                // A route may give its items only with the finished reply.
                if calls.is_empty() {
                    let output = event["response"]["output"].as_array();
                    let items = output.into_iter().flatten();
                    calls = items.filter_map(super::result::openai_call).collect();
                }
                Some(super::result::only(calls).map(super::Reply::Result))
            }
            "response.completed" => Some(Ok(super::Reply::Text(std::mem::take(&mut self.text)))),
            "response.failed" | "response.incomplete" => {
                let error = event
                    .get("response")
                    .and_then(|response| response.get("error"));
                if self.text.is_empty()
                    && self.calls.is_empty()
                    && error.is_some_and(|error| crate::problem::model_refused(0, error))
                {
                    return Some(Err(TextError::new(
                        Problem::UnknownModel,
                        "Model unavailable",
                    )));
                }
                let code = error
                    .and_then(|error| error.get("code"))
                    .and_then(|code| code.as_str())
                    .unwrap_or_default();
                let message = error
                    .and_then(|error| error.get("message"))
                    .and_then(|message| message.as_str())
                    .unwrap_or("the reply was not completed");
                Some(Err(TextError::new(
                    problem_for(0, code),
                    format!("OpenAI could not answer: {message}"),
                )))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Home;

    #[test]
    fn a_rejected_model_is_retryable_only_before_any_output() {
        let event = serde_json::json!({"type":"response.failed","response":{"error":{"code":"model_not_found"}}});
        let mut reply = Reply::default();
        assert_eq!(
            reply.take(&event).unwrap().unwrap_err().problem,
            Problem::UnknownModel
        );
        reply.text.push_str("partial");
        assert_eq!(
            reply.take(&event).unwrap().unwrap_err().problem,
            Problem::Upstream
        );
    }

    fn provider(dir: &std::path::Path) -> Arc<ChatGpt> {
        Arc::new(ChatGpt::new(Arc::new(
            Settings::open(Home::at(dir)).unwrap(),
        )))
    }

    fn attempt(saved_client: Option<&str>) -> Attempt {
        Attempt {
            verifier: "verifier".into(),
            state: "state".into(),
            redirect_uri: "http://127.0.0.1:1455/auth/callback".into(),
            saved_client: saved_client.map(str::to_string),
            turn: 0,
        }
    }

    fn query(url: &str) -> std::collections::HashMap<String, String> {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn a_first_sign_in_registers_and_a_later_one_reuses_the_issued_id() {
        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path());
        let first = query(&provider.authorize_url(&attempt(None)).unwrap());
        assert_eq!(first["client_id"], UNREGISTERED_CLIENT);
        assert_eq!(first["agent_name_hint"], AGENT_NAME);
        assert_eq!(first["code_challenge_method"], "S256");
        assert_eq!(first["redirect_uri"], "http://127.0.0.1:1455/auth/callback");
        assert!(first["ext_agent_host_id"].starts_with("urn:uuid:"));

        let later = query(&provider.authorize_url(&attempt(Some("oaiapp_1"))).unwrap());
        assert_eq!(later["client_id"], "oaiapp_1");
        assert!(!later.contains_key("agent_name_hint"));
        // The same computer keeps the same id.
        assert_eq!(later["ext_agent_host_id"], first["ext_agent_host_id"]);
    }

    #[tokio::test]
    async fn a_callback_that_is_not_this_sign_ins_is_refused_before_any_exchange() {
        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path());
        let callback = |state: &str, client_id: Option<&str>, error: Option<&str>| CallbackQuery {
            code: Some("code".into()),
            state: Some(state.into()),
            client_id: client_id.map(str::to_string),
            error: error.map(str::to_string),
        };
        let refused = |attempt: Attempt, query: CallbackQuery| {
            let provider = Arc::clone(&provider);
            async move {
                provider
                    .complete_sign_in(&attempt, query)
                    .await
                    .unwrap_err()
            }
        };
        assert!(
            refused(attempt(None), callback("other", Some("oaiapp_1"), None))
                .await
                .contains("does not belong")
        );
        assert!(refused(
            attempt(None),
            callback("state", None, Some("access_denied"))
        )
        .await
        .contains("not allowed"));
        assert!(refused(attempt(None), callback("state", None, None))
            .await
            .contains("did not register"));
        assert!(refused(
            attempt(Some("oaiapp_1")),
            callback("state", Some("oaiapp_2"), None)
        )
        .await
        .contains("different install"));
    }

    #[tokio::test]
    async fn status_reflects_a_rejected_model_list_token_but_keeps_a_temporary_failure_signed_in() {
        use axum::http::StatusCode;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let routes = axum::Router::new()
            .route(
                "/offline",
                get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
            )
            .route("/rejected", get(|| async { StatusCode::UNAUTHORIZED }));
        let serving = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let mut provider = ChatGpt::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        provider
            .settings
            .home()
            .write(
                SIGN_IN_FILE,
                &SignIn {
                    client_id: "test".into(),
                    tokens: Some(Tokens {
                        access_token: "test".into(),
                        refresh_token: "test".into(),
                        expires_at: now() + 3600,
                    }),
                    id_token: None,
                    account: Some("owner@example.com".into()),
                },
            )
            .unwrap();
        provider.models_url = format!("http://{address}/offline");
        let status = provider.status().await;
        assert!(status.ready);
        assert_eq!(status.account.as_deref(), Some("owner@example.com"));
        assert!(provider.models.lock().await.failed.is_some());

        provider.check_again().await;
        provider.models_url = format!("http://{address}/rejected");
        let status = provider.status().await;
        assert!(!status.ready);
        assert_eq!(status.problem, Some(Problem::NotSignedIn));
        assert_eq!(status.action, Some(Action::SignIn));
        assert!(status.account.is_none());
        assert!(provider.saved().unwrap().tokens.is_none());
        serving.abort();
    }

    #[tokio::test]
    async fn a_token_the_account_refuses_ends_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path());
        let sign_in = |access_token: &str| SignIn {
            client_id: "oaiapp_1".into(),
            tokens: Some(Tokens {
                access_token: access_token.into(),
                refresh_token: "refresh".into(),
                expires_at: now() + 3600,
            }),
            id_token: None,
            account: None,
        };
        let home = provider.settings.home();
        let not_signed_in = || TextError::new(Problem::NotSignedIn, "OpenAI answered 401");

        // A token renewed since the refused request was sent stays.
        home.write(SIGN_IN_FILE, &sign_in("renewed")).unwrap();
        provider.refused("old", not_signed_in()).await;
        // So does one whose request failed for another reason.
        provider
            .refused("renewed", TextError::upstream("OpenAI answered 503"))
            .await;
        assert!(provider.saved().unwrap().tokens.is_some());

        provider.refused("renewed", not_signed_in()).await;
        let status = provider.status().await;
        assert!(!status.ready);
        assert_eq!(status.problem, Some(Problem::NotSignedIn));
        // The install keeps its id for the next sign-in.
        assert_eq!(provider.saved().unwrap().client_id, "oaiapp_1");
    }

    #[test]
    fn a_streamed_reply_is_joined_across_chunks_and_ends_on_completion() {
        let mut events = ServerEvents::default();
        let mut reply = Reply::default();
        let stream = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello, \"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"world.\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
        );
        // Chunks may split a line anywhere.
        let (head, tail) = stream.as_bytes().split_at(70);
        let mut ended = None;
        for chunk in [head, tail] {
            for event in events.push(chunk) {
                ended = ended.or(reply.take(&event));
            }
        }
        let text = crate::text::Reply::Text("Hello, world.".into());
        assert_eq!(ended.unwrap().unwrap(), text);
    }

    #[test]
    fn a_result_reply_is_the_one_call_of_its_function() {
        use serde_json::json;
        let call = |name: &str, arguments: &str| {
            json!({
                "type": "response.output_item.done",
                "item": {"type": "function_call", "name": name, "arguments": arguments},
            })
        };
        let completed = json!({"type": "response.completed", "response": {"output": []}});
        let read = |events: &[serde_json::Value]| {
            let mut reply = Reply {
                form: true,
                ..Reply::default()
            };
            events.iter().find_map(|event| reply.take(event)).unwrap()
        };
        let form = r#"{"status":"cannot_apply","text":"","reason":"Didn’t catch that"}"#;
        // Text beside the call is never the reply.
        let text = json!({"type": "response.output_text.delta", "delta": "Sure!"});
        match read(&[text.clone(), call("result", form), completed.clone()]).unwrap() {
            crate::text::Reply::Result(form) => assert_eq!(form.reason, "Didn’t catch that"),
            other => panic!("{other:?}"),
        }
        // A route that gives the call only with the finished reply.
        let finished = json!({"type": "response.completed", "response": {"output": [
            {"type": "message", "content": []},
            {"type": "function_call", "name": "result", "arguments": form},
        ]}});
        assert!(read(&[finished]).is_ok());
        for events in [
            vec![completed.clone()],
            vec![text, completed.clone()],
            vec![
                call("result", form),
                call("result", form),
                completed.clone(),
            ],
            vec![
                call("result", form),
                call("search", "{}"),
                completed.clone(),
            ],
            vec![call("search", form), completed.clone()],
            vec![call("result", r#"{"status":"write""#), completed.clone()],
            vec![
                call("result", form),
                json!({"type": "response.incomplete", "response": {}}),
            ],
        ] {
            assert!(read(&events).is_err(), "{events:?}");
        }
    }

    #[test]
    fn a_used_up_plan_is_told_apart_from_other_failures() {
        let failed = serde_json::json!({
            "type": "response.failed",
            "response": { "error": {
                "code": "subscription_sharing_usage_limit_exceeded",
                "message": "limit reached"
            }}
        });
        let error = Reply::default().take(&failed).unwrap().unwrap_err();
        assert_eq!(error.problem, Problem::UsageLimit);
        assert_eq!(problem_for(401, ""), Problem::NotSignedIn);
        assert_eq!(problem_for(503, ""), Problem::Upstream);
    }

    fn info(id: &str) -> ModelInfo {
        ModelInfo {
            efforts: Vec::new(),
            id: id.into(),
            name: id.into(),
            fast: false,
        }
    }

    #[test]
    fn off_is_kept_only_where_offered() {
        for model in ["gpt-5.6-luna", "gpt-6-luna", "gpt-6.1-terra"] {
            assert_eq!(cleanup_effort(model, Effort::Low), Effort::Low);
            assert_eq!(cleanup_effort(model, Effort::Off), Effort::Off);
            assert_eq!(cleanup_effort(model, Effort::High), Effort::High);
            let list =
                serde_json::from_value(serde_json::json!({"models":[{"slug":model}]})).unwrap();
            assert!(listed_models(list)[0].efforts.contains(&Effort::Off));
        }
        assert_eq!(cleanup_effort("gpt-6.3-astra", Effort::Off), Effort::Low);
        assert_eq!(
            cleanup_effort("gpt-6.3-astra", Effort::Minimal),
            Effort::Low
        );
        let list = serde_json::from_value(serde_json::json!({"models":[{"slug":"gpt-6.3-astra"}]}))
            .unwrap();
        assert!(listed_models(list)[0].efforts.is_empty());
    }

    #[test]
    fn a_new_model_is_listed_without_taking_the_default() {
        let list: ModelList = serde_json::from_value(serde_json::json!({ "models": [
            { "slug": "gpt-7", "display_name": "GPT-7" },
            { "slug": "gpt-internal", "visibility": "hide" },
            { "slug": "gpt-5.6-luna" },
        ]}))
        .unwrap();
        let ids: Vec<_> = listed_models(list).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["gpt-7", "gpt-5.6-luna"]);

        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path());
        // Without a preferred model, the first one listed is the default.
        let before = [info("gpt-5.5"), info("gpt-5")];
        assert_eq!(provider.default_model(&before).as_deref(), Some("gpt-5.5"));
        // A newer model listed first, even a preferred one, does not take
        // its place while it is still offered.
        let after = [info("gpt-6-luna"), info("gpt-5.5"), info("gpt-5")];
        assert_eq!(provider.default_model(&after).as_deref(), Some("gpt-5.5"));
        // Once it is gone, the preferred model is the default.
        let gone = [info("gpt-6-luna"), info("gpt-5")];
        assert_eq!(provider.default_model(&gone).as_deref(), Some("gpt-6-luna"));
        // A chosen model always is.
        provider
            .settings
            .update(|config| config.chatgpt_model = Some("gpt-5".into()))
            .unwrap();
        assert_eq!(provider.default_model(&after).as_deref(), Some("gpt-5"));
    }

    #[tokio::test]
    async fn a_list_that_cannot_be_fetched_leaves_the_last_one_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let provider = provider(dir.path());
        let kept = vec![info("gpt-5.6-luna")];
        // An old list, and a fetch that just failed: no one waits on OpenAI.
        *provider.models.lock().await = Listed {
            models: Some((
                Instant::now()
                    .checked_sub(MODEL_LIST_LIFETIME * 2)
                    .unwrap_or_else(Instant::now),
                kept.clone(),
            )),
            failed: Some(Instant::now()),
        };
        assert_eq!(provider.models().await.unwrap(), kept);
        provider.check_again().await;
        let listed = provider.models.lock().await;
        assert!(listed.failed.is_none());
        assert_eq!(listed.models.as_ref().unwrap().1, kept);
    }

    #[test]
    fn the_account_email_is_read_from_the_id_token() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"email":"someone@example.com"}"#);
        assert_eq!(
            email_claim(&format!("header.{payload}.signature")).as_deref(),
            Some("someone@example.com")
        );
        assert_eq!(email_claim("not a token"), None);
    }
}
