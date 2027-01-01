//! ServeMate's HTTP interface.
//!
//! `GET /` is the settings page. Every request but that, `GET /v1/info` and
//! the trade of a pairing code (`POST /v1/devices`, `/v1/pairing/…`) must
//! show who sends it (see [`Caller`]):
//!
//! - The owner: a request from the server's own computer (see
//!   [`is_this_computer`]), or one that carries the Server Key.
//! - A device the owner added, which carries its device key. It may do all
//!   the owner may with models and settings. It may not add or disconnect
//!   other devices, and it never learns the Server Key.
//!
//! Requests that change a sign-in are answered only for this computer: a
//! sign-in ends in a browser here, so another device cannot complete one.
//! `POST /mcp` is the same server for agents (see `mcp.rs`).

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use futures_util::Stream;
use serde::{Deserialize, Serialize};

use crate::cloud;
use crate::config::{is_language_code, same, CleanupChoice, Effort};
use crate::devices::{DeviceKind, Refused};
use crate::models::{is_custom, ModelKind};
use crate::network;
use crate::problem::{Problem, ServerError};
use crate::server::{PairingCode, Server, Status};
use crate::speech::SpeechRequest;
use crate::styling::{self, CategoryStyles, Choice, Place};
use crate::text::instructions::Instructions;
use crate::text::local::{Completion, CompletionRequest};
use crate::text::{antigravity, chatgpt, claude_code, codex, local};
use crate::text::{GeneratedText, TextRequest, WarmRequest};

/// The interface's version: raised when a change would break an older client.
pub const API_VERSION: u32 = 2;
/// The name `GET /v1/info` and the status give: ServeMate's first name,
/// which the apps already paired look for. Part of the protocol, as the
/// pairing names are (see `network.rs` and `devices.rs`): it stays.
pub const PROTOCOL_NAME: &str = "TalkMate Server";
/// Room for about half an hour of audio in one request.
const MAX_BODY_BYTES: usize = 96 * 1024 * 1024;
/// What `POST /v1/warm` names as its provider to get a speech model ready.
const SPEECH: &str = "speech";
/// The least time between two events of a status stream, so that a download
/// moves a progress bar a few times a second and no more.
const EVENT_PACE: Duration = Duration::from_millis(250);
/// How often a status stream looks for what changes without telling: a
/// model file another program put in the folder or took away.
const LOOK_EVERY: Duration = Duration::from_secs(2);

pub fn router(server: Arc<Server>) -> Router {
    // What only the owner may do: add devices, and see the Server Key.
    let owners = Router::new()
        .route(
            "/v1/pairing-code",
            post(start_pairing).delete(cancel_pairing),
        )
        .route("/v1/connection", get(connection))
        .route("/v1/import", post(import_model))
        .route(
            "/v1/import/file",
            post(import_file).layer(DefaultBodyLimit::disable()),
        )
        .route("/v1/qr", post(qr))
        .route("/v1/stop", post(stop))
        .route("/v1/unload", post(unload))
        .route("/v1/api/{id}/key", put(api_key))
        .route("/v1/api/{id}/live", get(live_api))
        .route("/v1/devices/{id}", put(change_device))
        .route("/mcp", post(crate::mcp::handle))
        .layer(middleware::from_fn(owner_only));
    let private = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/events", get(events))
        .route("/v1/text", post(generate_text))
        .route("/v1/text/result", post(generate_result))
        .route(
            "/v1/codex/account",
            get(codex_account).post(codex_account).delete(codex_account),
        )
        .route("/v1/codex/dictate", post(codex_dictate))
        .route("/v1/antigravity/dictate", post(antigravity_dictate))
        .route("/v1/warm", post(warm))
        .route("/v1/settings", put(change_settings))
        .route("/v1/places", post(note_place))
        .route("/v1/speech", post(transcribe))
        .route("/v1/api/{id}/dictate", post(api_dictate))
        .route("/v1/completions", post(complete_text))
        .route("/v1/models/{id}", post(download_model).delete(remove_model))
        .route("/v1/models/{id}/unused", delete(remove_unused_model))
        // A long recording's audio is far past the default body limit.
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .route("/v1/text/check", post(check_providers))
        .route(
            "/v1/text/chatgpt/sign-in",
            post(sign_in_chatgpt).delete(sign_out_chatgpt),
        )
        .route("/v1/text/{provider}/install", post(install_provider))
        .route(
            "/v1/text/{provider}/sign-in",
            post(begin_sign_in).put(finish_sign_in).delete(sign_out),
        )
        .route("/v1/devices/{id}", delete(remove_device))
        // Each app's section of the settings page (see `apps.rs`).
        .merge(crate::apps::routes())
        .merge(owners)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&server),
            require_key,
        ));
    Router::new()
        .route("/", get(page))
        .route("/fonts/{name}", get(font))
        .route("/v1/info", get(info))
        .route("/v1/devices", post(add_device))
        .route("/v1/pairing/start", post(start_exchange))
        .route("/v1/pairing/finish", post(finish_exchange))
        .merge(private)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&server),
            note_trusted,
        ))
        .with_state(server)
}

/// What anyone who can reach the server may know: that it is one, and which.
#[derive(Serialize)]
struct Info {
    name: &'static str,
    version: &'static str,
    api: u32,
    /// Stays the same for this server, whatever address it is reached at.
    id: String,
    /// The computer's name, as its owner knows it.
    computer: &'static str,
    system: &'static str,
}

async fn info(State(server): State<Arc<Server>>) -> Json<Info> {
    Json(Info {
        name: PROTOCOL_NAME,
        version: env!("CARGO_PKG_VERSION"),
        api: API_VERSION,
        id: server.settings.get().id,
        computer: network::computer_name(),
        system: network::system(),
    })
}

/// The settings page: one file, with everything it needs inside it but its
/// fonts ([`font`]). It
/// opens only on the server's own computer. Elsewhere a browser cannot check
/// the server's key, so a page that asked for the Server Key there could be
/// anyone's.
async fn page(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Response {
    if !is_this_computer(peer, &headers) {
        return Failure::new(
            StatusCode::FORBIDDEN,
            "this_computer_only",
            "the settings page opens on the server's own computer only",
        )
        .into_response();
    }
    (
        // No other site may frame the page and steer its owner's clicks.
        [(header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'")],
        axum::response::Html(include_str!("page.html")),
    )
        .into_response()
}

/// The settings page's fonts: Inter, the app's own copy, so the page reads
/// as the app does on a computer without it.
async fn font(Path(name): Path<String>) -> Response {
    let font: &'static [u8] = match name.as_str() {
        "inter-400.woff2" => include_bytes!("../resources/fonts/Inter-Regular.woff2"),
        "inter-500.woff2" => include_bytes!("../resources/fonts/Inter-Medium.woff2"),
        "inter-600.woff2" => include_bytes!("../resources/fonts/Inter-SemiBold.woff2"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, "font/woff2"),
            (header::CACHE_CONTROL, "max-age=604800"),
        ],
        font,
    )
        .into_response()
}

/// Whether a request comes from the server's own computer, as its owner's
/// browser or programs send it. Such a request needs no key.
///
/// The peer must be this computer, and the request must have been addressed
/// to this computer by name and not passed on: a proxy on this computer
/// (Tailscale Serve) hands over other devices' requests, which carry its own
/// public name or a forwarding header. A browser page is trusted only when it
/// is the server's own page, by its `Origin`, so no other site or local page
/// can use the server behind its owner's back.
pub fn is_this_computer(peer: SocketAddr, headers: &axum::http::HeaderMap) -> bool {
    const FORWARDED: [&str; 4] = [
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "tailscale-user-login",
    ];
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let Some(host) = header("host") else {
        return false;
    };
    // Without its port, and without an IPv6 address's brackets.
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => host.split(':').next().unwrap_or(host),
    };
    let named_here = name.eq_ignore_ascii_case("localhost")
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    peer.ip().is_loopback()
        && named_here
        && FORWARDED.iter().all(|name| !headers.contains_key(*name))
        && header("origin").is_none_or(|origin| origin == format!("http://{host}"))
}

/// Who sent a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    /// The server's own computer, or a program with the Server Key.
    Owner,
    /// A device the owner added, by its id.
    Device(String),
}

/// Who sent a request, by the key it carries; `None` without one that works.
fn keyed_caller(server: &Server, headers: &axum::http::HeaderMap) -> Option<Caller> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|key| {
            // The Server Key is the owner's.
            if same(key.as_bytes(), server.settings.get().key.as_bytes()) {
                Some(Caller::Owner)
            } else {
                server.devices.with_key(key).map(Caller::Device)
            }
        })
}

/// Marks another device's connection as trusted, by whose key, once a
/// request on it carries a key that works, on any route: it is then held to
/// no time and no limit while that key works (see `network.rs`). A
/// connection that never shows one, such as one that only tries to pair, is
/// closed after a few seconds.
async fn note_trusted(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let trust = request.extensions().get::<Arc<network::Trust>>();
    if let Some(trust) = trust.filter(|_| !peer.ip().is_loopback()) {
        if let Some(caller) = keyed_caller(&server, request.headers()) {
            trust.grant(caller);
        }
    }
    next.run(request).await
}

async fn require_key(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut request: Request,
    next: Next,
) -> Response {
    let caller = if is_this_computer(peer, request.headers()) {
        Some(Caller::Owner)
    } else {
        keyed_caller(&server, request.headers())
    };
    let Some(caller) = caller else {
        return Failure::new(
            StatusCode::UNAUTHORIZED,
            "wrong_key",
            "the key is missing or wrong",
        )
        .into_response();
    };
    // What a model did for another device, without a word of the dictation:
    // it is the one record of whose models a dictation ran on.
    let work = match (&caller, request.uri().path()) {
        (Caller::Device(id), "/v1/speech") => Some(("speech", id.clone())),
        (Caller::Device(id), path)
            if path.starts_with("/v1/api/") && path.ends_with("/dictate") =>
        {
            Some(("API speech", id.clone()))
        }
        (Caller::Device(id), "/v1/completions" | "/v1/text" | "/v1/text/result") => {
            Some(("cleanup", id.clone()))
        }
        _ => None,
    };
    request.extensions_mut().insert(caller);
    let Some((work, id)) = work else {
        return next.run(request).await;
    };
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    let devices = server.devices.list();
    let name = devices
        .iter()
        .find(|device| device.id == id)
        .map_or("a device", |device| device.name.as_str());
    log::info!(
        "{work} for {name}: {} in {:?}",
        response.status().as_u16(),
        started.elapsed()
    );
    response
}

async fn owner_only(
    Extension(caller): Extension<Caller>,
    request: Request,
    next: Next,
) -> Response {
    if caller == Caller::Owner {
        next.run(request).await
    } else {
        not_the_owner().into_response()
    }
}

fn not_the_owner() -> Failure {
    Failure::new(
        StatusCode::FORBIDDEN,
        "owner_only",
        "only the server's owner can do this",
    )
}

async fn status(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
) -> Json<Status> {
    Json(
        server
            .status(server.ask_providers().await)
            .for_caller(&caller),
    )
}

/// The status as a stream of server-sent events named `status`: the whole
/// status at once, and again whenever it changes. A client keeps the last one
/// and never has to ask.
async fn events(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let follower = Follower {
        changes: server.changes.follow(),
        server,
        caller,
        seen: None,
    };
    let stream = futures_util::stream::unfold(Some(follower), |follower| async move {
        let mut follower = follower?;
        match follower.next().await {
            Some(event) => Some((Ok(event), Some(follower))),
            // A disconnected device is told so, once, as its stream ends: it
            // learns its pairing is over even when the server then stops
            // answering the network, as it does once no device is left.
            None if !follower.connected() => {
                let goodbye = Event::default().event("disconnected").data("{}");
                Some((Ok(goodbye), None))
            }
            None => None,
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// One client's status stream.
struct Follower {
    server: Arc<Server>,
    caller: Caller,
    changes: tokio::sync::watch::Receiver<()>,
    /// The status last looked at, and when.
    seen: Option<(tokio::time::Instant, String)>,
}

impl Follower {
    /// Whether the client may still be told. A disconnected device's stream
    /// ends with its key.
    fn connected(&self) -> bool {
        !matches!(&self.caller, Caller::Device(id) if !self.server.devices.has(id))
    }

    /// What `wait` gives, or nothing when the device is disconnected first.
    async fn unless_disconnected<T>(&mut self, wait: impl Future<Output = T>) -> Option<T> {
        let mut wait = std::pin::pin!(wait);
        while self.connected() {
            tokio::select! {
                waited = &mut wait => return Some(waited),
                // Something changed: perhaps the device was disconnected.
                changed = self.changes.changed() => changed.ok()?,
            }
        }
        None
    }

    /// The next event, or nothing when the stream is over.
    async fn next(&mut self) -> Option<Event> {
        loop {
            // After the first status: wait out the pace, then for a change,
            // and look in any case after a while.
            if let Some((at, _)) = &self.seen {
                tokio::time::sleep_until(*at + EVENT_PACE).await;
                let _ = tokio::time::timeout(LOOK_EVERY, self.changes.changed()).await;
            }
            // The providers can take a while to say what they are.
            let server = Arc::clone(&self.server);
            let providers = self
                .unless_disconnected(async move { server.streamed_providers().await })
                .await?;
            let status =
                serde_json::to_string(&self.server.status(providers).for_caller(&self.caller))
                    .expect("a status is valid JSON");
            let seen = self
                .seen
                .replace((tokio::time::Instant::now(), status.clone()));
            if seen.is_none_or(|(_, seen)| seen != status) {
                // A device that was disconnected meanwhile is told nothing.
                return self
                    .connected()
                    .then(|| Event::default().event("status").data(status));
            }
        }
    }
}

/// How the owner's own programs connect, for the settings page to show.
#[derive(Serialize)]
struct Connection {
    key: String,
    /// Whether other devices can reach the server now.
    on_network: bool,
    /// The address another device reaches it at.
    address: Option<String>,
    /// The server's key fingerprint, which another device pins.
    fingerprint: String,
    /// Whether the asker is the server's own computer, where sign-ins happen.
    local: bool,
}

async fn connection(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<Json<Connection>, Failure> {
    Ok(Json(Connection {
        key: server.settings.get().key,
        on_network: server.on_network(),
        address: if !cfg!(windows) || server.shares() {
            network::network_address().map(|ip| format!("https://{ip}:{}", server.port()))
        } else {
            None
        },
        fingerprint: crate::tls::hex(&fingerprint(&server)?),
        local: is_this_computer(peer, &headers),
    }))
}

#[derive(Deserialize)]
struct QrText {
    text: String,
}

/// `text` as a QR code, an SVG picture: how the settings page shows a
/// pairing link to a phone's camera. A mark may cover its middle.
async fn qr(Json(asked): Json<QrText>) -> Result<Response, Failure> {
    use qrcode::render::svg::Color;
    let code = qrcode::QrCode::with_error_correction_level(&asked.text, qrcode::EcLevel::Q)
        .map_err(|_| {
            Failure::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "the text is too long for a QR code",
            )
        })?;
    let picture = code
        .render::<Color>()
        .dark_color(Color("#111111"))
        .light_color(Color("#ffffff"))
        .quiet_zone(false)
        .build();
    Ok(([(header::CONTENT_TYPE, "image/svg+xml")], picture).into_response())
}

/// The fingerprint of the server's key.
fn fingerprint(server: &Server) -> Result<[u8; 32], Failure> {
    server
        .tls()
        .map(|tls| tls.fingerprint)
        .map_err(|error| ServerError::upstream(format!("{error:#}")).into())
}

async fn start_pairing(State(server): State<Arc<Server>>) -> Result<Json<PairingCode>, Failure> {
    Ok(Json(server.start_pairing(&fingerprint(&server)?)))
}

async fn cancel_pairing(State(server): State<Arc<Server>>) -> StatusCode {
    server.devices.cancel_pairing();
    StatusCode::NO_CONTENT
}

/// A device that asks to be added, with the pairing code it was shown.
#[derive(Deserialize)]
struct NewDevice {
    code: String,
    name: String,
    kind: DeviceKind,
    #[serde(default)]
    system: Option<String>,
}

#[derive(Serialize)]
struct AddedDevice {
    /// The device's id on this server: what it disconnects itself by.
    id: String,
    /// The device key: the bearer token of every later request. It is given
    /// this once.
    key: String,
    /// The server's id, to know it again at another address.
    server: String,
    computer: &'static str,
}

/// Trades a pairing code for a device key. Anyone who can reach the server
/// may try, so the tries are limited (see `devices.rs`).
async fn add_device(
    State(server): State<Arc<Server>>,
    Json(new): Json<NewDevice>,
) -> Result<Json<AddedDevice>, Failure> {
    let added = server
        .devices
        .pair(&new.code, &new.name, new.kind, new.system.as_deref());
    let (device, key) = added.map_err(refused)?;
    Ok(Json(AddedDevice {
        id: device.id,
        key,
        server: server.settings.get().id,
        computer: network::computer_name(),
    }))
}

fn refused(refused: Refused) -> Failure {
    match refused {
        Refused::WrongCode => Failure::new(
            StatusCode::FORBIDDEN,
            "wrong_code",
            "the code is wrong or no longer works",
        ),
        Refused::Busy => Failure::new(
            StatusCode::CONFLICT,
            "busy",
            "another device is pairing; try again in a moment",
        ),
        Refused::UnknownSession => Failure::new(
            StatusCode::CONFLICT,
            "unknown_session",
            "no pairing exchange has that session",
        ),
        Refused::BadExchange => Failure::new(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "the pairing message cannot be read",
        ),
        Refused::NoName => Failure::new(StatusCode::BAD_REQUEST, "bad_request", "name is empty"),
        Refused::NotSaved(error) => ServerError::upstream(error).into(),
    }
}

/// Bytes in a request or reply of the pairing exchange: standard base64.
fn decoded(text: &str) -> Result<Vec<u8>, Failure> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| refused(Refused::BadExchange))
}

fn encoded(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A computer's SPAKE2 message, made with the code a person typed.
#[derive(Deserialize)]
struct ExchangeStart {
    spake: String,
}

#[derive(Serialize)]
struct ExchangeStarted {
    session: String,
    spake: String,
}

/// The first step of a computer's pairing (see `devices.rs`).
async fn start_exchange(
    State(server): State<Arc<Server>>,
    Json(start): Json<ExchangeStart>,
) -> Result<Json<ExchangeStarted>, Failure> {
    let spake = decoded(&start.spake)?;
    let (session, spake) = server.devices.start_exchange(&spake).map_err(refused)?;
    Ok(Json(ExchangeStarted {
        session,
        spake: encoded(&spake),
    }))
}

/// A computer's proof that it knows the code and sees this server's key.
#[derive(Deserialize)]
struct ExchangeFinish {
    session: String,
    confirm: String,
    name: String,
    kind: DeviceKind,
    #[serde(default)]
    system: Option<String>,
}

#[derive(Serialize)]
struct ExchangeFinished {
    #[serde(flatten)]
    added: AddedDevice,
    /// The server's own proof, which the computer checks before it keeps
    /// the key.
    confirm: String,
}

/// The last step of a computer's pairing: it is added, as `POST
/// /v1/devices` adds a device.
async fn finish_exchange(
    State(server): State<Arc<Server>>,
    Json(finish): Json<ExchangeFinish>,
) -> Result<Json<ExchangeFinished>, Failure> {
    // One that cannot be read still ends the exchange: it was the code's try.
    let confirm = decoded(&finish.confirm).ok();
    let fingerprint = fingerprint(&server)?;
    let (device, key, confirm) = server
        .devices
        .finish_exchange(
            &finish.session,
            confirm.as_deref(),
            &fingerprint,
            &finish.name,
            finish.kind,
            finish.system.as_deref(),
        )
        .map_err(refused)?;
    Ok(Json(ExchangeFinished {
        added: AddedDevice {
            id: device.id,
            key,
            server: server.settings.get().id,
            computer: network::computer_name(),
        },
        confirm: encoded(&confirm),
    }))
}

/// Disconnects a device: the owner any device, a device only itself.
async fn remove_device(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<StatusCode, Failure> {
    if caller != Caller::Owner && caller != Caller::Device(id.clone()) {
        return Err(not_the_owner());
    }
    match server.devices.remove(&id) {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(Failure::new(
            StatusCode::NOT_FOUND,
            "unknown_device",
            "no device has that id",
        )),
        Err(error) => Err(ServerError::upstream(format!("{error:#}")).into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceChange {
    api_credits: bool,
}

/// Older apps switched a device's use of the API credits here. Every paired
/// device uses the owner's API choices now, so there is nothing to turn on,
/// and turning it off is refused rather than ignored.
async fn change_device(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(change): Json<DeviceChange>,
) -> Result<StatusCode, Failure> {
    this_computer_only(peer, &headers)?;
    if !server.devices.has(&id) {
        return Err(Failure::new(
            StatusCode::NOT_FOUND,
            "unknown_device",
            "no device has that id",
        ));
    }
    if !change.api_credits {
        return Err(ServerError::new(
            Problem::BadRequest,
            "every paired device can use the API choices; remove the device to stop it",
        )
        .into());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct GenerateText {
    provider: String,
    #[serde(flatten)]
    request: TextRequest,
}

async fn generate_text(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Json(mut body): Json<GenerateText>,
) -> Result<Json<GeneratedText>, Failure> {
    if cloud::APIS.contains(&body.provider.as_str()) {
        if !server.may_clean_with(&caller, &body.provider) {
            return Err(not_the_owner());
        }
        // The API model is the owner's choice, whatever a device asks for.
        if caller != Caller::Owner {
            body.request.model = server.settings.get().cleanup.and_then(|c| c.model);
        }
    }
    let text = server.generate_text(&body.provider, body.request).await?;
    Ok(Json(text))
}

/// The same request, answered with the `result` form instead of text.
async fn generate_result(
    server: State<Arc<Server>>,
    caller: Extension<Caller>,
    Json(mut body): Json<GenerateText>,
) -> Result<Json<GeneratedText>, Failure> {
    body.request.result = true;
    generate_text(server, caller, Json(body)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiKey {
    // Removal requires explicit null. An omitted field must not erase a key.
    #[serde(deserialize_with = "Option::deserialize")]
    key: Option<String>,
}

async fn api_key(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<ApiKey>,
) -> Result<Json<Status>, Failure> {
    this_computer_only(peer, &headers)?;
    cloud::save(&server.settings, id, body.key).await?;
    Ok(Json(server.status(server.ask_providers().await)))
}

/// Transcribes a recording with one of the owner's API keys: for TalkMate on
/// this computer, and for a paired device while the owner's speech choice is
/// that provider. The key stays here; the device sends only audio.
async fn api_dictate(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(mut audio): Json<cloud::Audio>,
) -> Result<Json<GeneratedText>, Failure> {
    match &caller {
        Caller::Owner => this_computer_only(peer, &headers)?,
        Caller::Device(_) if server.may_transcribe_with(&caller, &id) => {
            if id == cloud::OPENAI
                && audio
                    .requested_realtime()
                    .is_some_and(|want| want != server.settings.get().cloud.openai_realtime)
            {
                return Err(not_the_owner());
            }
            audio.drop_image();
        }
        Caller::Device(_) => return Err(not_the_owner()),
    }
    Ok(Json(cloud::transcribe(&server.settings, &id, audio).await?))
}

async fn live_api(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    axum::extract::Query(options): axum::extract::Query<crate::live_api::Options>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> Result<Response, Failure> {
    this_computer_only(peer, &headers)?;
    // Only the desktop client streams audio. Reject browser-originated sockets.
    if headers.contains_key(header::ORIGIN) || !matches!(id.as_str(), cloud::OPENAI | cloud::GEMINI)
    {
        return Err(not_the_owner());
    }
    let key = cloud::key(&server.settings, &id).await?;
    Ok(ws
        .max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| crate::live_api::run(socket, id, key, options)))
}

async fn codex_account(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    method: axum::http::Method,
) -> Result<Json<crate::codex::Status>, Failure> {
    this_computer_only(peer, &headers)?;
    let action = match method {
        axum::http::Method::POST => Some(true),
        axum::http::Method::DELETE => Some(false),
        _ => None,
    };
    if action.is_some() {
        server.text.codex.stop_warm();
    }
    match crate::codex::probe_account(server.settings.home(), action).await {
        Ok(probe) => {
            server.text.codex.note_probe(&probe).await;
            server.ask_providers().await;
            Ok(Json(probe.audio))
        }
        Err(error) => {
            server.text.codex.check_again().await;
            let server = Arc::clone(&server);
            tokio::spawn(async move {
                server.ask_providers().await;
            });
            Err(error.into())
        }
    }
}

async fn codex_dictate(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(recording): Json<crate::recording::Recording>,
) -> Result<Json<GeneratedText>, Failure> {
    this_computer_only(peer, &headers)?;
    let text = crate::codex::dictate(server.settings.home(), recording).await?;
    Ok(Json(text))
}

async fn antigravity_dictate(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(recording): Json<crate::recording::Recording>,
) -> Result<Json<GeneratedText>, Failure> {
    this_computer_only(peer, &headers)?;
    let text = server.text.antigravity.dictate(recording).await?;
    Ok(Json(text.into()))
}

/// Answers at once; the provider gets ready in the background. The provider
/// `speech` gets a speech model ready: `model`, or the one in use. With
/// `keep_warm` it only keeps a loaded one quick to answer.
async fn warm(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Json(mut request): Json<WarmRequest>,
) -> StatusCode {
    if request.model.as_deref().is_some_and(is_custom) && caller != Caller::Owner {
        return StatusCode::FORBIDDEN;
    }
    if request.provider == SPEECH {
        let model = request.model.or_else(|| server.settings.get().speech_model);
        match model {
            Some(model) if request.keep_warm => {
                let speech = Arc::clone(&server.speech);
                tokio::task::spawn_blocking(move || speech.keep_warm(&model));
            }
            Some(model) => server.prepare_speech(&model),
            None => {}
        }
    } else if cloud::APIS.contains(&request.provider.as_str()) {
        if request.preconnect && server.may_clean_with(&caller, &request.provider) {
            tokio::spawn(async move {
                cloud::warm(&server.settings, &request.provider).await;
            });
        }
    } else {
        // Apply the owner's overrides exactly as for the final text request.
        request.instructions = request
            .instructions
            .map(|text| server.settings.get().instructions.apply(text));
        tokio::spawn(async move { server.text.warm(request).await });
    }
    StatusCode::ACCEPTED
}

/// Lets go of every loaded model, to give its memory back: the owner's app
/// asks while it uses another computer's models. Answers at once; the next
/// request that needs a model loads it again.
async fn unload(State(server): State<Arc<Server>>) -> StatusCode {
    server.text.local.unload();
    let speech = Arc::clone(&server.speech);
    tokio::task::spawn_blocking(move || speech.unload_any());
    StatusCode::ACCEPTED
}

async fn import_model(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(request): Json<crate::models::ImportLocation>,
) -> Result<Json<crate::models::Imported>, Failure> {
    import(
        &server,
        peer,
        &headers,
        crate::models::Import::Location(request),
    )
    .await
}

async fn import_file(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    form: axum::extract::Multipart,
) -> Result<Json<crate::models::Imported>, Failure> {
    import(&server, peer, &headers, crate::models::Import::Upload(form)).await
}

async fn import(
    server: &Server,
    peer: SocketAddr,
    headers: &axum::http::HeaderMap,
    source: crate::models::Import,
) -> Result<Json<crate::models::Imported>, Failure> {
    this_computer_only(peer, headers)?;
    if keyed_caller(server, headers) != Some(Caller::Owner) {
        return Err(not_the_owner());
    }
    let _working = server.changes.work();
    server
        .library
        .import(source, &server.text.local)
        .await
        .map(Json)
        .map_err(|e| Failure::new(StatusCode::BAD_REQUEST, "import_failed", &e.to_string()))
}

async fn transcribe(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<SpeechRequest>,
) -> Result<Json<transcribe_cpp::Transcript>, Failure> {
    if is_custom(&request.model) && caller != Caller::Owner {
        return Err(not_the_owner());
    }
    /// Stops the decode when the request is dropped: its sender went away,
    /// as an app does when a dictation is cancelled.
    struct StopWhenDropped(transcribe_cpp::CancelToken);
    impl Drop for StopWhenDropped {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let stop = StopWhenDropped(transcribe_cpp::CancelToken::new());
    let stopped = stop.0.clone();
    // Loading and decoding block; keep them off the request threads.
    let speech = Arc::clone(&server.speech);
    let transcript = tokio::task::spawn_blocking(move || speech.transcribe(&request, &stopped))
        .await
        .map_err(|error| ServerError::upstream(format!("transcription stopped: {error}")))
        .and_then(|transcript| transcript)
        // The reason holds no word of the dictation.
        .inspect_err(|error| log::warn!("speech failed: {}", error.message))?;
    Ok(Json(transcript))
}

async fn complete_text(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<CompletionRequest>,
) -> Result<Json<Completion>, Failure> {
    if is_custom(&request.model) && caller != Caller::Owner {
        return Err(not_the_owner());
    }
    Ok(Json(server.text.local.complete(request).await?))
}

async fn download_model(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<StatusCode, Failure> {
    if is_custom(&id) && caller != Caller::Owner {
        return Err(not_the_owner());
    }
    server.library.start_download(&id)?;
    Ok(StatusCode::ACCEPTED)
}

async fn remove_model(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<StatusCode, Failure> {
    if is_custom(&id) && caller != Caller::Owner {
        return Err(not_the_owner());
    }
    server.remove_model(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes a model unless it is in use: what a delete with Undo asks for
/// once its Undo has passed. The reply says whether the model was removed.
async fn remove_unused_model(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, Failure> {
    if is_custom(&id) && caller != Caller::Owner {
        return Err(not_the_owner());
    }
    let removed = server.remove_unused_model(&id).await?;
    Ok(Json(serde_json::json!({ "removed": removed })))
}

/// The settings a client may change. An absent field stays as it is; an
/// empty one goes back to nothing chosen.
#[derive(Deserialize)]
struct SettingsChange {
    cloud: Option<cloud::Change>,
    #[serde(default)]
    chatgpt_model: Option<String>,
    #[serde(default)]
    claude_model: Option<String>,
    #[serde(default)]
    antigravity_model: Option<String>,
    /// The speech model in use.
    #[serde(default)]
    speech_model: Option<String>,
    /// The text provider that cleans up; empty turns cleanup off.
    #[serde(default)]
    cleanup_provider: Option<String>,
    /// The cleanup provider's model; empty goes back to its default.
    #[serde(default)]
    cleanup_model: Option<String>,
    /// The writing style of the cleanup in use: a name the app chose.
    #[serde(default)]
    writing_style: Option<String>,
    /// Whether the writing style follows the place the user dictates in.
    #[serde(default)]
    automatic_styling: Option<bool>,
    /// The style of each other category: an absent one stays, an empty one
    /// goes back to the app's default.
    #[serde(default)]
    category_styles: Option<CategoryStyles>,
    /// The owner's choice of category for one app or website; a `null`
    /// category goes back to the app's guess.
    #[serde(default)]
    place: Option<Choice>,
    /// The languages the user dictates in, as ISO codes; at least one.
    #[serde(default)]
    dictation_languages: Option<Vec<String>>,
    /// Whether the speech model finds the language itself.
    #[serde(default)]
    auto_detect_language: Option<bool>,
    /// Whether Claude answers in Fast.
    #[serde(default)]
    claude_fast: Option<bool>,
    /// How hard each plan's model thinks before it answers.
    #[serde(default)]
    claude_effort: Option<Effort>,
    #[serde(default)]
    chatgpt_effort: Option<Effort>,
    #[serde(default)]
    antigravity_effort: Option<Effort>,
    /// The owner's cleanup instructions, all of them: a part that is absent
    /// or empty goes back to the app's own. Only the owner changes them.
    #[serde(default)]
    instructions: Option<Instructions>,
    /// Newer models the user was asked to download and answered, either
    /// way: they are not asked about again.
    #[serde(default)]
    answered_new_models: Option<Vec<String>>,
}

async fn change_settings(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
    Json(change): Json<SettingsChange>,
) -> Result<Json<Status>, Failure> {
    // The instructions every cleanup is given touch every device: the
    // owner's choice.
    let paid = change
        .cleanup_provider
        .as_deref()
        .is_some_and(|id| cloud::APIS.contains(&id))
        || (change.cleanup_model.is_some()
            && change.cleanup_provider.is_none()
            && server
                .settings
                .get()
                .cleanup
                .is_some_and(|c| cloud::APIS.contains(&c.provider.as_str())));
    // Only the owner chooses or changes what spends API credits. Any device
    // may go back to the computer's own speech models.
    let paid_speech = change
        .cloud
        .as_ref()
        .is_some_and(|cloud| !cloud.only_local_speech());
    if ((change.cleanup_model.as_deref().is_some_and(is_custom)
        || change.speech_model.as_deref().is_some_and(is_custom))
        || paid
        || paid_speech
        || change.instructions.is_some()
        || change.claude_fast.is_some())
        && caller != Caller::Owner
    {
        return Err(not_the_owner());
    }
    let chosen = |value: Option<String>| {
        value.map(|value| Some(value).filter(|value| !value.trim().is_empty()))
    };
    if [change.claude_effort, change.antigravity_effort]
        .iter()
        .any(|e| matches!(e, Some(Effort::Off | Effort::Minimal)))
        || change.chatgpt_effort == Some(Effort::Minimal)
    {
        return Err(ServerError::new(Problem::BadRequest, "Unsupported effort").into());
    }
    // A provider's default model is part of what the provider says of itself.
    let cloud_providers = if change.cloud.is_some() {
        server.known_providers().await
    } else {
        Vec::new()
    };
    let asks_providers = change.cloud.is_some()
        || change.chatgpt_model.is_some()
        || change.claude_model.is_some()
        || change.antigravity_model.is_some()
        || change.claude_fast.is_some()
        || change.claude_effort.is_some()
        || change.chatgpt_effort.is_some()
        || change.antigravity_effort.is_some();
    // Checked and applied as one change: a choice must be something the
    // server has, and no other change comes between the check and the save.
    server.settings.try_update(|config| {
        if let Some(cloud) = change.cloud {
            config.cloud.apply(cloud, &cloud_providers)?;
        }
        if let Some(model) = chosen(change.chatgpt_model) {
            config.chatgpt_model = model;
        }
        if let Some(model) = chosen(change.claude_model) {
            config.claude_model = model;
        }
        if let Some(model) = chosen(change.antigravity_model) {
            config.antigravity_model = model;
        }
        if let Some(model) = chosen(change.speech_model) {
            if let Some(model) = &model {
                server.library.model(model, ModelKind::Speech)?;
            }
            config.speech_model = model;
        }
        if let Some(provider) = chosen(change.cleanup_provider) {
            let known = [
                chatgpt::ID,
                codex::ID,
                claude_code::ID,
                antigravity::ID,
                local::ID,
                cloud::OPENAI,
                cloud::GEMINI,
                cloud::CLAUDE,
            ];
            if let Some(unknown) = provider.as_deref().filter(|id| !known.contains(id)) {
                return Err(ServerError::new(
                    Problem::UnknownProvider,
                    format!("no text provider is named {unknown:?}"),
                ));
            }
            // A model is its provider's: it stays only while the provider does.
            let model = config
                .cleanup
                .take()
                .filter(|choice| Some(&choice.provider) == provider.as_ref())
                .and_then(|choice| choice.model);
            config.cleanup = provider.map(|provider| CleanupChoice { provider, model });
        }
        if let (Some(model), Some(cleanup)) =
            (chosen(change.cleanup_model), config.cleanup.as_mut())
        {
            if let (Some(model), local::ID) = (&model, cleanup.provider.as_str()) {
                server.library.model(model, ModelKind::Text)?;
            }
            cleanup.model = model;
        }
        if let Some(style) = chosen(change.writing_style) {
            config.writing_style = style;
        }
        if let Some(on) = change.automatic_styling {
            config.automatic_styling = on;
        }
        if let Some(styles) = change.category_styles {
            config.category_styles = config.category_styles.changed(styles);
        }
        if let Some(choice) = change.place {
            let place = server.seen.find(&choice.id).or_else(|| {
                config
                    .chosen_places
                    .iter()
                    .find(|kept| kept.place.id == choice.id)
                    .map(|kept| kept.place.clone())
            });
            styling::choose(&mut config.chosen_places, place, choice)?;
        }
        if let Some(mut languages) = change.dictation_languages {
            let mut seen = std::collections::HashSet::new();
            languages.retain(|code| seen.insert(code.clone()));
            if languages.is_empty() || !languages.iter().all(|code| is_language_code(code)) {
                return Err(ServerError::new(
                    Problem::BadRequest,
                    "dictation_languages must name at least one language, by ISO code",
                ));
            }
            config.dictation_languages = languages;
        }
        if let Some(auto) = change.auto_detect_language {
            config.auto_detect_language = auto;
        }
        if let Some(fast) = change.claude_fast {
            server.text.claude_code.choose_speed(config, fast);
        }
        if let Some(effort) = change.claude_effort {
            config.claude_effort = effort;
        }
        if let Some(effort) = change.chatgpt_effort {
            config.chatgpt_effort = effort;
        }
        if let Some(effort) = change.antigravity_effort {
            config.antigravity_effort = effort;
        }
        if let Some(instructions) = change.instructions {
            config.instructions = instructions.kept();
        }
        for id in change.answered_new_models.into_iter().flatten() {
            if !config.answered_new_models.contains(&id) {
                config.answered_new_models.push(id);
            }
        }
        Ok(())
    })?;
    server.changes.tell();
    let providers = if asks_providers {
        server.ask_providers().await
    } else {
        server.known_providers().await
    };
    Ok(Json(server.status(providers).for_caller(&caller)))
}

/// Notes an app or website a dictation goes to, for the owner to choose its
/// category on the settings page.
async fn note_place(
    State(server): State<Arc<Server>>,
    Json(place): Json<Place>,
) -> Result<StatusCode, Failure> {
    if server.seen.note(place.checked()?) {
        server.changes.tell();
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Asks the providers about themselves again, now: the user may just have
/// installed or updated Codex, Claude Code or Antigravity, or signed in, which
/// nothing tells the server.
async fn check_providers(
    State(server): State<Arc<Server>>,
    Extension(caller): Extension<Caller>,
) -> Json<Status> {
    server.text.installs.invalidate_all();
    server.text.chatgpt.check_again().await;
    server.text.codex.check_again().await;
    server.text.claude_code.check_again().await;
    server.text.antigravity.check_again().await;
    let (providers, ()) = tokio::join!(
        server.ask_providers(),
        server.text.installs.refresh_latest_now(),
    );
    Json(server.status(providers).for_caller(&caller))
}

#[derive(Serialize)]
struct SignInStarted {
    /// The page to open in a browser on the server's computer.
    url: String,
}

async fn sign_in_chatgpt(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<Json<SignInStarted>, Failure> {
    this_computer_only(peer, &headers)?;
    let url = server.sign_in_chatgpt().await?;
    Ok(Json(SignInStarted { url }))
}

async fn sign_out_chatgpt(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<StatusCode, Failure> {
    this_computer_only(peer, &headers)?;
    server.text.chatgpt.sign_out().await?;
    server.ask_providers().await;
    Ok(StatusCode::NO_CONTENT)
}

/// Starts installing a provider's program on the server's computer. The
/// status shows it installing.
async fn install_provider(
    State(server): State<Arc<Server>>,
    Path(provider): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<StatusCode, Failure> {
    this_computer_only(peer, &headers)?;
    server.install(&provider)?;
    Ok(StatusCode::ACCEPTED)
}

/// Starts the sign-in of Claude Code or Antigravity: their own program's.
/// The page it returns may be opened in any browser; that page then shows a
/// code, which `PUT` brings back.
async fn begin_sign_in(
    State(server): State<Arc<Server>>,
    Path(provider): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<Json<SignInStarted>, Failure> {
    this_computer_only(peer, &headers)?;
    let url = server.begin_sign_in(&provider).await?;
    Ok(Json(SignInStarted { url }))
}

#[derive(Deserialize)]
struct SignInCode {
    /// The code the sign-in page showed. For Antigravity, the address of
    /// the page that showed it will do too.
    code: String,
}

async fn finish_sign_in(
    State(server): State<Arc<Server>>,
    Path(provider): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(answer): Json<SignInCode>,
) -> Result<StatusCode, Failure> {
    this_computer_only(peer, &headers)?;
    server.finish_sign_in(&provider, &answer.code).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Signs out of Antigravity or Claude Code. Claude Code's sign-in is
/// shared with the user's own `claude`, so callers should confirm first.
async fn sign_out(
    State(server): State<Arc<Server>>,
    Path(provider): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<StatusCode, Failure> {
    this_computer_only(peer, &headers)?;
    match provider.as_str() {
        antigravity::ID => server.text.antigravity.sign_out().await?,
        claude_code::ID => server.text.claude_code.sign_out().await?,
        _ => {
            return Err(ServerError::new(
                Problem::UnknownProvider,
                format!("the server cannot sign out of {provider:?}"),
            )
            .into());
        }
    }
    server.ask_providers().await;
    Ok(StatusCode::NO_CONTENT)
}

/// Stops the server once this reply is sent. Only its own computer may, and
/// only with the Server Key: a device cannot end the server its owner runs,
/// nor can another account on the same computer, which cannot read the key.
async fn stop(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
) -> Result<StatusCode, Failure> {
    this_computer_only(peer, &headers)?;
    let sent = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !same(sent.as_bytes(), server.settings.get().key.as_bytes()) {
        return Err(Failure::new(
            StatusCode::UNAUTHORIZED,
            "wrong_key",
            "stopping the server takes its Server Key",
        ));
    }
    let shutdown = Arc::clone(&server.shutdown);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        log::info!("the server stops, as its computer asked");
        shutdown.notify_one();
    });
    Ok(StatusCode::ACCEPTED)
}

fn this_computer_only(peer: SocketAddr, headers: &axum::http::HeaderMap) -> Result<(), Failure> {
    if is_this_computer(peer, headers) {
        Ok(())
    } else {
        Err(Failure::new(
            StatusCode::FORBIDDEN,
            "this_computer_only",
            "sign-ins are changed on the server's own computer",
        ))
    }
}

/// An error as the client reads it: `{"error": {"problem", "message"}}`.
struct Failure {
    status: StatusCode,
    problem: String,
    message: String,
}

impl Failure {
    fn new(status: StatusCode, problem: &str, message: &str) -> Self {
        Self {
            status,
            problem: problem.into(),
            message: message.into(),
        }
    }
}

impl From<ServerError> for Failure {
    fn from(error: ServerError) -> Self {
        let status = match error.problem {
            Problem::BadRequest => StatusCode::BAD_REQUEST,
            Problem::UnknownProvider | Problem::UnknownModel => StatusCode::NOT_FOUND,
            Problem::NotInstalled | Problem::NotSignedIn => StatusCode::CONFLICT,
            Problem::UsageLimit => StatusCode::TOO_MANY_REQUESTS,
            Problem::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Problem::Upstream => StatusCode::BAD_GATEWAY,
        };
        let problem = serde_json::to_value(error.problem)
            .ok()
            .and_then(|problem| problem.as_str().map(str::to_string))
            .unwrap_or_default();
        Self {
            status,
            problem,
            message: error.message,
        }
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let body = serde_json::json!({
            "error": { "problem": self.problem, "message": self.message }
        });
        (self.status, Json(body)).into_response()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use axum::body::Body;
    use futures_util::StreamExt;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::config::{Home, Settings};

    pub(crate) const HERE: &str = "127.0.0.1:5000";
    pub(crate) const ELSEWHERE: &str = "192.168.1.20:5000";

    pub(crate) fn server(dir: &std::path::Path) -> Arc<Server> {
        Server::new(Arc::new(Settings::open(Home::at(dir)).unwrap()))
    }

    async fn send(
        server: &Arc<Server>,
        method: &str,
        path: &str,
        key: Option<&str>,
        peer: &str,
        body: &str,
    ) -> Response {
        let mut request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:47800")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = key {
            request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        router(Arc::clone(server)).oneshot(request).await.unwrap()
    }

    pub(crate) async fn call(
        server: &Arc<Server>,
        method: &str,
        path: &str,
        key: Option<&str>,
        peer: &str,
        body: &str,
    ) -> (StatusCode, serde_json::Value) {
        let response = send(server, method, path, key, peer, body).await;
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    /// The secret a pairing link carries for a phone.
    fn link_secret(made: &serde_json::Value) -> String {
        let link = url::Url::parse(made["link"].as_str().unwrap()).unwrap();
        let found = link.query_pairs().find(|(name, _)| name == "code");
        found.unwrap().1.into_owned()
    }

    #[tokio::test]
    async fn answering_a_recommendation_keeps_the_saved_cleanup_model() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let choose = r#"{"cleanup_provider":"local","cleanup_model":"s1_mini"}"#;
        let (code, _) = call(&server, "PUT", "/v1/settings", None, HERE, choose).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            server.new_models(&server.settings.get()),
            ["minidictate_01"]
        );

        let answer = r#"{"answered_new_models":["minidictate_01"]}"#;
        let (code, _) = call(&server, "PUT", "/v1/settings", None, HERE, answer).await;
        assert_eq!(code, StatusCode::OK);
        let saved = Settings::open(Home::at(dir.path())).unwrap().get();
        assert!(server.new_models(&saved).is_empty());
        assert_eq!(saved.answered_new_models, ["minidictate_01"]);
        assert_eq!(saved.cleanup.unwrap().model.as_deref(), Some("s1_mini"));
    }

    #[tokio::test]
    async fn api_keys_require_a_local_owner_and_an_explicit_value() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let path = "/v1/api/claude_api/key";
        let key = server.settings.get().key;
        let (status, _) = call(
            &server,
            "PUT",
            path,
            Some(&key),
            ELSEWHERE,
            r#"{"key":null}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for body in ["{}", r#"{"key":null,"extra":true}"#] {
            assert_eq!(
                send(&server, "PUT", path, None, HERE, body).await.status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        assert!(serde_json::from_str::<ApiKey>(r#"{"key":null}"#)
            .unwrap()
            .key
            .is_none());
    }

    #[tokio::test]
    async fn a_phone_is_added_with_the_links_secret_never_the_digits() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, made) = call(&server, "POST", "/v1/pairing-code", None, HERE, "").await;
        let secret = link_secret(&made);
        assert_ne!(secret, made["code"].as_str().unwrap());
        let ask = |code: serde_json::Value| {
            let body =
                serde_json::json!({ "code": code, "name": "Alex's iPhone", "kind": "phone" });
            let server = Arc::clone(&server);
            async move {
                call(
                    &server,
                    "POST",
                    "/v1/devices",
                    None,
                    ELSEWHERE,
                    &body.to_string(),
                )
                .await
                .0
            }
        };
        // The six digits, and a wrong secret, are refused and use nothing up.
        assert_eq!(ask(made["code"].clone()).await, StatusCode::FORBIDDEN);
        assert_eq!(ask("A".repeat(22).into()).await, StatusCode::FORBIDDEN);
        assert!(server.devices.pairing());
        assert_eq!(ask(secret.into()).await, StatusCode::OK);
    }

    /// Adds a device the way one adds itself: the owner's computer makes a
    /// code, and the device trades it. Returns the device's id and key.
    pub(crate) async fn add_device(server: &Arc<Server>, name: &str) -> (String, String) {
        let (_, made) = call(server, "POST", "/v1/pairing-code", None, HERE, "").await;
        let body = serde_json::json!({ "code": link_secret(&made), "name": name, "kind": "phone" });
        let (status, added) = call(
            server,
            "POST",
            "/v1/devices",
            None,
            ELSEWHERE,
            &body.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let text = |key: &str| added[key].as_str().unwrap().to_string();
        (text("id"), text("key"))
    }

    #[tokio::test]
    async fn a_computer_pairs_through_the_exchange_and_its_key_works() {
        use crate::devices::{
            confirmation, CLIENT_CONFIRMS, CLIENT_SIDE, SERVER_CONFIRMS, SERVER_SIDE,
        };
        use base64::Engine;
        use spake2::{Ed25519Group, Identity, Password, Spake2};
        let base64 = base64::engine::general_purpose::STANDARD;
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let fingerprint = server.tls().unwrap().fingerprint;
        let (_, made) = call(&server, "POST", "/v1/pairing-code", None, HERE, "").await;
        let code = made["code"].as_str().unwrap();
        // The link a phone reads names the server's key.
        let fp = format!("fp={}", crate::tls::hex(&fingerprint));
        assert!(made["link"].as_str().unwrap().contains(&fp));

        let (side, message) = Spake2::<Ed25519Group>::start_a(
            &Password::new(code.as_bytes()),
            &Identity::new(CLIENT_SIDE),
            &Identity::new(SERVER_SIDE),
        );
        let start = serde_json::json!({ "spake": base64.encode(&message) });
        let (status, started) = call(
            &server,
            "POST",
            "/v1/pairing/start",
            None,
            ELSEWHERE,
            &start.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let reply = base64.decode(started["spake"].as_str().unwrap()).unwrap();
        let key = side.finish(&reply).unwrap();
        let finish = serde_json::json!({
            "session": started["session"],
            "confirm": base64.encode(confirmation(&key, CLIENT_CONFIRMS, &fingerprint)),
            "name": "Alex's PC",
            "kind": "computer",
            "system": "Windows",
        });
        let (status, added) = call(
            &server,
            "POST",
            "/v1/pairing/finish",
            None,
            ELSEWHERE,
            &finish.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let confirm = base64.decode(added["confirm"].as_str().unwrap()).unwrap();
        assert_eq!(confirm, confirmation(&key, SERVER_CONFIRMS, &fingerprint));
        assert_eq!(added["server"], server.settings.get().id);
        let device_key = added["key"].as_str().unwrap();
        let (status, _) = call(
            &server,
            "GET",
            "/v1/status",
            Some(device_key),
            ELSEWHERE,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_key_that_works_marks_its_own_connection_trusted_on_any_route() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (device, device_key) = add_device(&server, "Alex's iPhone").await;
        // A request on a connection with a trust of its own.
        let ask = |key: Option<&str>, trust: &Arc<network::Trust>| {
            let mut request = axum::http::Request::builder()
                .uri("/v1/info")
                .header(header::HOST, "192.168.1.10:47800");
            if let Some(key) = key {
                request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
            }
            let mut request = request.body(Body::empty()).unwrap();
            let peer: SocketAddr = ELSEWHERE.parse().unwrap();
            request.extensions_mut().insert(ConnectInfo(peer));
            request.extensions_mut().insert(Arc::clone(trust));
            router(Arc::clone(&server)).oneshot(request)
        };
        let connection = Arc::new(network::Trust::default());
        // No key, or a wrong one: still on trial.
        for key in [None, Some("tmd_wrong")] {
            ask(key, &connection).await.unwrap();
            assert!(!connection.holds(&server));
        }
        // A device's key, even where none is needed, on this connection only.
        let other = Arc::new(network::Trust::default());
        ask(Some(&device_key), &connection).await.unwrap();
        assert!(connection.holds(&server) && !other.holds(&server));
        // It holds only while the device is added.
        server.devices.remove(&device).unwrap();
        assert!(!connection.holds(&server));
    }

    #[tokio::test]
    async fn the_settings_page_gets_its_fonts_and_the_owner_a_qr_code() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let font = send(&server, "GET", "/fonts/inter-400.woff2", None, HERE, "").await;
        assert_eq!(font.status(), StatusCode::OK);
        assert_eq!(font.headers()[header::CONTENT_TYPE], "font/woff2");
        let (status, _) = call(&server, "GET", "/fonts/other.woff2", None, HERE, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let link = r#"{"text":"talkmate://pair?v=2&code=q8Zr1mT0bV3xW6yE2nA9cQ"}"#;
        let picture = send(&server, "POST", "/v1/qr", None, HERE, link).await;
        assert_eq!(picture.status(), StatusCode::OK);
        assert_eq!(picture.headers()[header::CONTENT_TYPE], "image/svg+xml");
        let bytes = picture.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.starts_with(b"<?xml") || bytes.starts_with(b"<svg"));
        // A device's key draws no code: adding devices is the owner's.
        let (_, device_key) = add_device(&server, "Phone").await;
        let (status, _) = call(
            &server,
            "POST",
            "/v1/qr",
            Some(&device_key),
            ELSEWHERE,
            link,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_settings_page_opens_on_this_computer_only() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let key = server.settings.get().key;
        let (status, _) = call(&server, "GET", "/", None, HERE, "").await;
        assert_eq!(status, StatusCode::OK);
        // Not elsewhere, not even with the Server Key.
        let (status, _) = call(&server, "GET", "/", Some(&key), ELSEWHERE, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn only_the_server_key_stops_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, device_key) = add_device(&server, "Alex's iPhone").await;
        // The server's own computer, but no key, a device's key, or the key
        // from elsewhere: refused.
        let key = server.settings.get().key;
        for (key, peer) in [
            (None, HERE),
            (Some(device_key.as_str()), HERE),
            (Some(key.as_str()), ELSEWHERE),
        ] {
            let (status, _) = call(&server, "POST", "/v1/stop", key, peer, "").await;
            assert!(status.is_client_error(), "stop from {peer}: {status}");
        }
        let (status, _) = call(&server, "POST", "/v1/stop", Some(&key), HERE, "").await;
        assert_eq!(status, StatusCode::ACCEPTED);
        tokio::time::timeout(Duration::from_secs(2), server.shutdown.notified())
            .await
            .expect("the owner can stop the server");
    }

    #[tokio::test]
    async fn only_the_info_is_given_without_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (status, info) = call(&server, "GET", "/v1/info", None, ELSEWHERE, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(info["api"], API_VERSION);
        assert_eq!(info["id"], server.settings.get().id);

        for key in [None, Some("tms_wrong")] {
            let (status, body) = call(&server, "GET", "/v1/status", key, ELSEWHERE, "").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(body["error"]["problem"], "wrong_key");
        }
        // The server's own computer is its owner's: no key is asked of it.
        let (status, _) = call(&server, "GET", "/v1/status", None, HERE, "").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[test]
    fn only_a_request_addressed_to_this_computer_is_this_computers() {
        let request = |host: Option<&str>, origin: Option<&str>| {
            let mut headers = axum::http::HeaderMap::new();
            if let Some(host) = host {
                headers.insert(header::HOST, host.parse().unwrap());
            }
            if let Some(origin) = origin {
                headers.insert(header::ORIGIN, origin.parse().unwrap());
            }
            headers
        };
        let here: SocketAddr = HERE.parse().unwrap();
        assert!(is_this_computer(
            here,
            &request(Some("127.0.0.1:47800"), None)
        ));
        assert!(is_this_computer(here, &request(Some("[::1]:47800"), None)));
        // The server's own page.
        assert!(is_this_computer(
            here,
            &request(Some("localhost:47800"), Some("http://localhost:47800"))
        ));
        // A request that names no host cannot be told from a passed-on one.
        assert!(!is_this_computer(here, &request(None, None)));
        // A proxy on this computer passing on another device's request.
        assert!(!is_this_computer(
            here,
            &request(Some("pc.tailnet.ts.net"), None)
        ));
        let mut passed_on = request(Some("127.0.0.1:47800"), None);
        passed_on.insert("x-forwarded-for", "100.64.0.7".parse().unwrap());
        assert!(!is_this_computer(here, &passed_on));
        // A website in the owner's browser, and a page of another local program.
        for origin in ["https://example.com", "http://127.0.0.1:3000"] {
            assert!(!is_this_computer(
                here,
                &request(Some("127.0.0.1:47800"), Some(origin))
            ));
        }
        let elsewhere: SocketAddr = ELSEWHERE.parse().unwrap();
        assert!(!is_this_computer(
            elsewhere,
            &request(Some("127.0.0.1:47800"), None)
        ));
    }

    #[tokio::test]
    async fn browser_import_streams_only_for_the_local_owner() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let key = server.settings.get().key;
        for (peer, authorized, expected) in [
            (ELSEWHERE, true, StatusCode::FORBIDDEN),
            (HERE, false, StatusCode::FORBIDDEN),
            (HERE, true, StatusCode::BAD_REQUEST),
        ] {
            // Larger than axum's default 2 MiB. An invalid header must get as
            // far as model validation, and leave neither an entry nor a file.
            let mut body = b"--test\r\nContent-Disposition: form-data; name=\"instructions\"\r\n\r\nKeep names\r\n--test\r\nContent-Disposition: form-data; name=\"model\"; filename=\"local.gguf\"\r\n\r\n".to_vec();
            body.resize(3 * 1024 * 1024, 0);
            body.extend_from_slice(b"\r\n--test--\r\n");
            let mut request = axum::http::Request::post("/v1/import/file")
                .header(header::HOST, "127.0.0.1:47800")
                .header(header::ORIGIN, "http://127.0.0.1:47800")
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=test");
            if authorized {
                request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
            }
            let mut request = request.body(Body::from(body)).unwrap();
            request
                .extensions_mut()
                .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
            let response = router(server.clone()).oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::BAD_REQUEST {
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let error: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(error["error"]["message"], "Invalid GGUF header.");
            }
        }
        assert_eq!(
            std::fs::read_dir(dir.path().join("custom-models"))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn the_status_says_an_import_runs_until_it_ends_or_its_page_closes() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let key = server.settings.get().key;
        let working = || async {
            let (_, status) = call(&server, "GET", "/v1/status", Some(&key), HERE, "").await;
            status["working"].clone()
        };
        assert_eq!(working().await, false);
        // An upload that stops arriving part-way.
        let sent = b"--test\r\nContent-Disposition: form-data; name=\"model\"; filename=\"a.gguf\"\r\n\r\nGGUF";
        let body = futures_util::stream::once(async { Ok::<_, Infallible>(sent.to_vec()) })
            .chain(futures_util::stream::pending());
        let mut request = axum::http::Request::post("/v1/import/file")
            .header(header::HOST, "127.0.0.1:47800")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=test")
            .body(Body::from_stream(body))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(HERE.parse::<SocketAddr>().unwrap()));
        let import = tokio::spawn(router(server.clone()).oneshot(request));
        tokio::time::timeout(Duration::from_secs(5), async {
            while working().await != true {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        // The page closes: its request is dropped.
        import.abort();
        let _ = import.await;
        assert_eq!(working().await, false);
    }

    #[tokio::test]
    async fn paired_devices_cannot_import_or_request_local_custom_models() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, key) = add_device(&server, "Phone").await;
        for (method, path, body) in [
            ("POST", "/v1/models/custom-example", ""),
            ("POST", "/v1/import", r#"{"repository":"owner/repo"}"#),
            (
                "POST",
                "/v1/speech",
                r#"{"model":"custom-example","audio":"AAAA"}"#,
            ),
            (
                "PUT",
                "/v1/settings",
                r#"{"speech_model":"custom-example"}"#,
            ),
            (
                "PUT",
                "/v1/settings",
                r#"{"cleanup_provider":"local","cleanup_model":"custom-example"}"#,
            ),
            (
                "POST",
                "/v1/completions",
                r#"{"model":"custom-example","prompt":"hello","max_tokens":5}"#,
            ),
        ] {
            let (status, _) = call(&server, method, path, Some(&key), ELSEWHERE, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn the_status_carries_each_models_card() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, status) = call(&server, "GET", "/v1/status", None, HERE, "").await;
        let models = status["models"].as_array().unwrap();
        let model = |id: &str| models.iter().find(|model| model["id"] == id).unwrap();

        let nano = model("cohere_transcribe_2_nano");
        assert_eq!(nano["kind"], "speech");
        assert_eq!(nano["family"], "cohere_v2");
        assert_eq!(nano["badge"], "Best for most");
        assert_eq!(nano["recommended"], true);
        assert_eq!(nano["installed"], false);
        assert_eq!(nano["preparing"], false);
        assert_eq!(model("fluid_speech_pro")["recommended"], false);
        // A number is dots of five; a text is shown as it is.
        assert_eq!(
            nano["meters"][0],
            serde_json::json!({ "label": "Speed", "value": 5 })
        );
        assert_eq!(
            model("fluid_speech_pro")["meters"][3],
            serde_json::json!({ "label": "Memory", "value": "1 GB" })
        );
        assert_eq!(model("rumble_2_flash")["more"], true);
        assert_eq!(model("s1_mini")["writing_style"], true);
        assert_eq!(model("emberon_2")["meters"][3]["value"], false);
        // Where a file comes from is the server's business.
        assert!(nano.get("url").is_none() && nano.get("sha256").is_none());

        assert_eq!(status["plan"]["name"], "Your AI plan");
        // Nobody signed in to ChatGPT in this empty home: that is what to do.
        let chatgpt = &status["text"][0];
        assert_eq!(chatgpt["action"], "sign_in");
        assert_eq!(chatgpt["writing_style"], true);
    }

    async fn put_settings(server: &Arc<Server>, body: &str) -> (StatusCode, serde_json::Value) {
        call(server, "PUT", "/v1/settings", None, HERE, body).await
    }

    #[tokio::test]
    async fn what_is_in_use_is_kept_on_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        // The providers have said what they are.
        call(&server, "GET", "/v1/status", None, HERE, "").await;
        let (_, status) = put_settings(&server, "{}").await;
        assert!(status["speech"].is_null() && status["cleanup"].is_null());

        let (_, status) = put_settings(
            &server,
            r#"{"speech_model":"fluid_speech_pro","cleanup_provider":"local",
                "cleanup_model":"s1_mini","writing_style":"formal"}"#,
        )
        .await;
        assert_eq!(status["speech"], "fluid_speech_pro");
        assert_eq!(status["writing_style"], "formal");
        assert_eq!(status["cleanup"]["provider"], "local");
        assert_eq!(status["cleanup"]["kind"], "completion");
        assert_eq!(status["cleanup"]["model"], "s1_mini");
        assert_eq!(status["cleanup"]["writing_style"], true);
        // S1-mini is not downloaded in this empty home.
        assert_eq!(status["cleanup"]["ready"], false);
        // Reopened from disk, the choices are still there.
        let reopened = Settings::open(Home::at(dir.path())).unwrap().get();
        assert_eq!(reopened.speech_model.as_deref(), Some("fluid_speech_pro"));
        assert_eq!(reopened.writing_style.as_deref(), Some("formal"));

        let (_, status) = put_settings(
            &server,
            r#"{"cleanup_provider":"claude_code","cleanup_model":"sonnet"}"#,
        )
        .await;
        assert_eq!(status["cleanup"]["kind"], "chat");
        // A short name is shown as the exact model it runs.
        assert_eq!(status["cleanup"]["model"], "claude-sonnet-5-5");
        // The model stays while its provider does, and goes with it.
        let (_, status) = put_settings(&server, r#"{"cleanup_provider":"claude_code"}"#).await;
        assert_eq!(status["cleanup"]["model"], "claude-sonnet-5-5");
        let (_, status) = put_settings(&server, r#"{"cleanup_provider":"chatgpt"}"#).await;
        assert_ne!(status["cleanup"]["model"], "claude-sonnet-5-5");
        put_settings(
            &server,
            r#"{"cleanup_provider":"claude_code","cleanup_model":"sonnet"}"#,
        )
        .await;
        // Without a chosen model, the provider's own default is named.
        let (_, status) = put_settings(&server, r#"{"cleanup_model":""}"#).await;
        assert_eq!(status["cleanup"]["model"], "claude-opus-5-5");
        // The style stays when the cleanup changes.
        assert_eq!(status["writing_style"], "formal");

        // A choice must be something the server has.
        for body in [
            r#"{"speech_model":"s1_mini"}"#,
            r#"{"cleanup_provider":"local","cleanup_model":"qwen3_asr"}"#,
        ] {
            let (status, error) = put_settings(&server, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(error["error"]["problem"], "unknown_model");
        }
        let (status, _) = put_settings(&server, r#"{"cleanup_provider":"nobody"}"#).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // A model that is removed is no longer the one in use.
        put_settings(&server, r#"{"cleanup_provider":""}"#).await;
        call(
            &server,
            "DELETE",
            "/v1/models/fluid_speech_pro",
            None,
            HERE,
            "",
        )
        .await;
        let (_, status) = put_settings(&server, "{}").await;
        assert!(status["speech"].is_null() && status["cleanup"].is_null());
    }

    #[tokio::test]
    async fn the_dictation_languages_are_kept_for_the_clients() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        // English, as the app starts.
        let (_, status) = put_settings(&server, "{}").await;
        assert_eq!(status["dictation_languages"], serde_json::json!(["en"]));
        assert_eq!(status["auto_detect_language"], false);

        // The picks stay while the model finds the language.
        let (_, status) = put_settings(
            &server,
            r#"{"dictation_languages":["fr","yue","fr"],"auto_detect_language":true}"#,
        )
        .await;
        assert_eq!(
            status["dictation_languages"],
            serde_json::json!(["fr", "yue"])
        );
        assert_eq!(status["auto_detect_language"], true);
        let reopened = Settings::open(Home::at(dir.path())).unwrap().get();
        assert_eq!(reopened.dictation_languages, ["fr", "yue"]);

        for body in [
            r#"{"dictation_languages":[]}"#,
            r#"{"dictation_languages":["English"]}"#,
        ] {
            let (status, error) = put_settings(&server, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(error["error"]["problem"], "bad_request");
        }
    }

    #[tokio::test]
    async fn automatic_styling_is_kept_with_the_owners_choices_only() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, device_key) = add_device(&server, "Alex's Mac").await;
        // On by default, with the app's own styles and no places yet.
        let (_, status) = put_settings(&server, "{}").await;
        assert_eq!(status["automatic_styling"], true);
        assert!(status["category_styles"]["email"].is_null());
        assert_eq!(status["places"], serde_json::json!([]));

        // A device notes where it dictates: a website only by its host.
        let note = |body: &'static str| {
            let server = Arc::clone(&server);
            let key = device_key.clone();
            async move { call(&server, "POST", "/v1/places", Some(&key), ELSEWHERE, body).await }
        };
        let slack = r#"{"id":"site:yourcompany.slack.com","name":"yourcompany.slack.com","guess":"work_chat"}"#;
        assert_eq!(note(slack).await.0, StatusCode::NO_CONTENT);
        let url = r#"{"id":"site:mail.google.com/mail/u/0","name":"Gmail","guess":"email"}"#;
        assert_eq!(note(url).await.0, StatusCode::BAD_REQUEST);

        let (_, status) = put_settings(
            &server,
            r#"{"automatic_styling":false,"category_styles":{"email":"semi_formal"},
                "writing_style":"formal",
                "place":{"id":"site:yourcompany.slack.com","category":"personal_chat"}}"#,
        )
        .await;
        assert_eq!(status["automatic_styling"], false);
        assert_eq!(status["category_styles"]["email"], "semi_formal");
        assert_eq!(status["writing_style"], "formal");
        assert_eq!(
            status["places"],
            serde_json::json!([{
                "id": "site:yourcompany.slack.com", "name": "yourcompany.slack.com",
                "guess": "work_chat", "chosen": "personal_chat",
            }])
        );

        // Only the choice is saved: it is there after a restart.
        // As the server starts again.
        let reopened = crate::http::tests::server(dir.path());
        let (_, status) = call(&reopened, "GET", "/v1/status", None, HERE, "").await;
        assert_eq!(status["automatic_styling"], false);
        assert_eq!(status["category_styles"]["email"], "semi_formal");
        assert_eq!(status["places"][0]["chosen"], "personal_chat");
        // Automatic removes it, and an empty style goes back to the app's.
        let (_, status) = call(
            &reopened,
            "PUT",
            "/v1/settings",
            None,
            HERE,
            r#"{"category_styles":{"email":""},
                "place":{"id":"site:yourcompany.slack.com","category":null}}"#,
        )
        .await;
        assert!(status["category_styles"]["email"].is_null());
        assert_eq!(status["places"], serde_json::json!([]));
        assert!(Settings::open(Home::at(dir.path()))
            .unwrap()
            .get()
            .chosen_places
            .is_empty());
        // A place never dictated in has nothing to choose.
        let (code, _) = put_settings(
            &server,
            r#"{"place":{"id":"app:mail.exe","category":"email"}}"#,
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_request_names_its_problem_so_the_client_can_act_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let key = server.settings.get().key;
        let text = |body: &'static str| {
            let server = Arc::clone(&server);
            let key = key.clone();
            async move { call(&server, "POST", "/v1/text", Some(&key), HERE, body).await }
        };
        let (status, body) =
            text(r#"{"provider":"nobody","instructions":"Clean.","input":"hi"}"#).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["problem"], "unknown_provider");

        let (status, body) =
            text(r#"{"provider":"chatgpt","instructions":"Clean.","input":"  "}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["problem"], "bad_request");

        // Nobody has signed in to ChatGPT in this empty home.
        let (status, body) =
            text(r#"{"provider":"chatgpt","instructions":"Clean.","input":"hi"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["problem"], "not_signed_in");
    }

    #[tokio::test]
    async fn the_owners_instructions_are_kept_and_put_into_a_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, device_key) = add_device(&server, "Alex's iPhone").await;
        let words = r#"{"instructions":{"base":"Fix this dictation.","formal":""},"claude_fast":false,"claude_effort":"xhigh"}"#;
        // Every device is cleaned up with them: the owner's to change.
        let (status, _) = call(
            &server,
            "PUT",
            "/v1/settings",
            Some(&device_key),
            ELSEWHERE,
            words,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (_, status) = call(&server, "PUT", "/v1/settings", None, HERE, words).await;
        assert_eq!(status["instructions"]["base"], "Fix this dictation.");
        assert!(status["instructions"]["formal"].is_null());
        assert!(status["own_instructions"]["formal"]
            .as_str()
            .is_some_and(|own| own.starts_with("Writing style: formal")));
        let config = server.settings.get();
        assert!(!config.cloud.fast_for(claude_code::ID, "claude-opus-5-5"));
        assert!(config.cloud.fast_for(claude_code::ID, "claude-fable-5-2"));
        assert_eq!(config.claude_effort, Effort::Xhigh);
        assert_eq!(config.chatgpt_effort, Effort::Low);
        let own = status["own_instructions"]["base"].as_str().unwrap();
        assert_eq!(
            config.instructions.apply(format!("{own} Style: x")),
            "Fix this dictation. Style: x"
        );
    }

    #[tokio::test]
    async fn antigravity_dictation_validates_audio_and_requires_its_own_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        for (audio, problem) in [("YQ==", "bad_request"), ("AQI=", "not_signed_in")] {
            let body =
                serde_json::json!({"audio": audio, "instructions": "Transcribe."}).to_string();
            let (status, reply) = call(
                &server,
                "POST",
                "/v1/antigravity/dictate",
                None,
                HERE,
                &body,
            )
            .await;
            assert!(!status.is_success());
            assert_eq!(reply["error"]["problem"], problem);
            assert!(reply.get("text").is_none());
        }
    }

    #[tokio::test]
    async fn api_routes_require_setup_and_never_reuse_a_subscription() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, device_key) = add_device(&server, "Phone").await;
        server
            .settings
            .update(|cfg| {
                cfg.cloud.stored.push(cloud::CLAUDE.into());
                cfg.cleanup = Some(CleanupChoice {
                    provider: cloud::CLAUDE.into(),
                    model: None,
                });
            })
            .unwrap();
        let (_, status) = call(
            &server,
            "GET",
            "/v1/status",
            Some(&device_key),
            ELSEWHERE,
            "",
        )
        .await;
        assert_eq!(status["cleanup"]["provider"], cloud::CLAUDE);
        for (path, body) in [
            ("/v1/settings", r#"{"cleanup_provider":"claude_api"}"#),
            (
                "/v1/text",
                r#"{"provider":"openai_api","input":"test","instructions":"test"}"#,
            ),
        ] {
            let method = if path.ends_with("text") {
                "POST"
            } else {
                "PUT"
            };
            let (code, _) = call(&server, method, path, Some(&device_key), ELSEWHERE, body).await;
            assert_eq!(code, StatusCode::FORBIDDEN);
        }
        server
            .settings
            .update(|cfg| cfg.cloud.stored.clear())
            .unwrap();
        for (path, body) in [
            (
                "/v1/api/openai_api/dictate",
                r#"{"audio":"AQI=","smart":false}"#,
            ),
            (
                "/v1/api/gemini_api/dictate",
                r#"{"audio":"AQI=","smart":true}"#,
            ),
            (
                "/v1/text",
                r#"{"provider":"claude_api","input":"test","instructions":"test"}"#,
            ),
        ] {
            let (_, reply) = call(&server, "POST", path, None, HERE, body).await;
            assert_eq!(reply["error"]["problem"], "not_signed_in");
        }
    }

    #[tokio::test]
    async fn a_paired_device_uses_the_owners_api_choices_and_never_changes_them() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (phone, phone_key) = add_device(&server, "Phone").await;
        server
            .settings
            .update(|cfg| {
                cfg.cloud.stored = cloud::APIS.map(String::from).to_vec();
                cfg.cloud.speech = Some(cloud::Route::OpenaiApi);
                cfg.cleanup = Some(CleanupChoice {
                    provider: cloud::CLAUDE.into(),
                    model: None,
                });
            })
            .unwrap();
        let ask = |method: &'static str, path: &'static str, body: &'static str| {
            let (server, key) = (Arc::clone(&server), phone_key.clone());
            async move { call(&server, method, path, Some(&key), ELSEWHERE, body).await }
        };
        // It sees the API providers in use, and no other the owner has a key for.
        let (_, status) = ask("GET", "/v1/status", "").await;
        assert_eq!(status["cloud"]["speech"], cloud::OPENAI);
        assert_eq!(status["cleanup"]["provider"], cloud::CLAUDE);
        assert_eq!(
            status["cloud"]["stored"],
            serde_json::json!([cloud::OPENAI, cloud::CLAUDE])
        );
        let text = status["text"].as_array().unwrap();
        assert!(text.iter().any(|p| p["id"] == cloud::CLAUDE));
        assert!(!text.iter().any(|p| p["id"] == cloud::GEMINI));
        assert!(status["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["api_credits"] == true));

        // Its work reaches the key store, which has no key in a test. A model
        // it names is replaced by the owner's.
        let cleanup =
            r#"{"provider":"claude_api","model":"unknown","input":"test","instructions":"test"}"#;
        let audio = r#"{"audio":"AQI=","smart":false}"#;
        for (path, body) in [
            ("/v1/text", cleanup),
            ("/v1/text/result", cleanup),
            ("/v1/api/openai_api/dictate", audio),
        ] {
            let (_, reply) = ask("POST", path, body).await;
            assert_eq!(reply["error"]["problem"], "not_signed_in", "{path}");
        }

        // Any other provider, every API choice and every key are the owner's.
        for (method, path, body) in [
            (
                "POST",
                "/v1/text",
                r#"{"provider":"gemini_api","input":"test","instructions":"test"}"#,
            ),
            ("POST", "/v1/api/gemini_api/dictate", audio),
            (
                "PUT",
                "/v1/settings",
                r#"{"cleanup_provider":"claude_api"}"#,
            ),
            (
                "PUT",
                "/v1/settings",
                r#"{"cleanup_model":"claude-haiku-5-5"}"#,
            ),
            (
                "PUT",
                "/v1/settings",
                r#"{"cloud":{"speech":"gemini_api"}}"#,
            ),
            ("PUT", "/v1/settings", r#"{"cloud":{"smart":false}}"#),
            (
                "PUT",
                "/v1/settings",
                r#"{"cloud":{"provider":"claude_api","model":"claude-haiku-5-5"}}"#,
            ),
            ("PUT", "/v1/settings", r#"{"instructions":{}}"#),
            ("PUT", "/v1/api/claude_api/key", r#"{"key":null}"#),
            ("GET", "/v1/api/openai_api/live?delay=low&smart=false", ""),
            (
                "POST",
                "/v1/api/openai_api/dictate",
                r#"{"audio":"","realtime":true}"#,
            ),
        ] {
            let (code, reply) = ask(method, path, body).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{path} {body}");
            assert_eq!(reply["error"]["problem"], "owner_only", "{path} {body}");
        }
        let config = server.settings.get();
        assert_eq!(config.cloud.speech, Some(cloud::Route::OpenaiApi));
        assert!(config.cloud.smart);
        assert_eq!(config.cleanup.unwrap().model, None);

        // Going back to the computer's own speech models costs nothing, and
        // ends its use of the API.
        let (code, _) = ask("PUT", "/v1/settings", r#"{"cloud":{"speech":"local"}}"#).await;
        assert_eq!(code, StatusCode::OK);
        let (code, _) = ask("POST", "/v1/api/openai_api/dictate", audio).await;
        assert_eq!(code, StatusCode::FORBIDDEN);

        // Removed, it can do nothing more.
        assert!(server.devices.remove(&phone).unwrap());
        let (code, _) = ask("POST", "/v1/text", cleanup).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn an_older_app_cannot_turn_off_a_devices_api_use() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (phone, phone_key) = add_device(&server, "Phone").await;
        let path = format!("/v1/devices/{phone}");
        let (on, off) = (r#"{"api_credits":true}"#, r#"{"api_credits":false}"#);
        for (path, key, peer, body, expected) in [
            (path.as_str(), None, HERE, on, StatusCode::NO_CONTENT),
            (&path, None, HERE, off, StatusCode::BAD_REQUEST),
            (&path, None, HERE, "{}", StatusCode::UNPROCESSABLE_ENTITY),
            ("/v1/devices/nobody", None, HERE, on, StatusCode::NOT_FOUND),
            (
                &path,
                Some(phone_key.as_str()),
                ELSEWHERE,
                on,
                StatusCode::FORBIDDEN,
            ),
        ] {
            let (code, _) = call(&server, "PUT", path, key, peer, body).await;
            assert_eq!(code, expected, "{path} {body}");
        }
    }

    #[tokio::test]
    async fn another_device_cannot_change_a_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, device_key) = add_device(&server, "Alex's iPhone").await;
        let sign_ins = [
            ("PUT", "/v1/api/openai_api/key"),
            ("POST", "/v1/api/gemini_api/dictate"),
            ("GET", "/v1/codex/account"),
            ("POST", "/v1/codex/account"),
            ("DELETE", "/v1/codex/account"),
            ("POST", "/v1/codex/dictate"),
            ("POST", "/v1/antigravity/dictate"),
            ("DELETE", "/v1/text/chatgpt/sign-in"),
            ("POST", "/v1/text/antigravity/sign-in"),
            ("DELETE", "/v1/text/antigravity/sign-in"),
            ("POST", "/v1/text/antigravity/install"),
            ("POST", "/v1/text/claude_code/install"),
            ("POST", "/v1/text/codex/install"),
            ("POST", "/v1/text/claude_code/sign-in"),
            ("PUT", "/v1/text/claude_code/sign-in"),
            ("DELETE", "/v1/text/claude_code/sign-in"),
        ];
        for key in [server.settings.get().key, device_key] {
            for (method, path) in sign_ins {
                let code = if path.ends_with("/key") {
                    r#"{"key":null}"#
                } else {
                    r#"{"code":"x","audio":"AQI=","instructions":"test","smart":false}"#
                };
                let (status, body) = call(&server, method, path, Some(&key), ELSEWHERE, code).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert!(
                    body["error"]["problem"] == "this_computer_only"
                        || (path.starts_with("/v1/api/")
                            && body["error"]["problem"] == "owner_only")
                );
            }
        }
    }

    #[tokio::test]
    async fn a_pairing_code_adds_a_device_once() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        assert!(!server.shares());
        let (status, made) = call(&server, "POST", "/v1/pairing-code", None, HERE, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(made["code"].as_str().unwrap().len(), 6);
        // The link carries the code's secret, never the digits.
        let secret = link_secret(&made);
        let code = secret.as_str();
        assert_ne!(code, made["code"].as_str().unwrap());
        assert_eq!(made["expires_in"], 120);
        // The server shares from the code on, before any device is added.
        assert!(server.shares());

        let trade = |code: &str| {
            let server = Arc::clone(&server);
            let body = serde_json::json!({
                "code": code, "name": "Work laptop", "kind": "computer", "system": "Windows",
            });
            async move {
                let body = body.to_string();
                call(&server, "POST", "/v1/devices", None, ELSEWHERE, &body).await
            }
        };
        let (status, added) = trade(code).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(added["server"], server.settings.get().id);
        let key = added["key"].as_str().unwrap();

        // The device's own key opens the server from another machine.
        let (status, seen) = call(&server, "GET", "/v1/status", Some(key), ELSEWHERE, "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(seen["pairing"], false);
        let device = &seen["devices"][0];
        assert_eq!(device["id"], added["id"]);
        assert_eq!(device["name"], "Work laptop");
        assert_eq!(device["kind"], "computer");
        assert_eq!(device["system"], "Windows");
        assert!(device["active"].as_u64().unwrap() >= device["created"].as_u64().unwrap());
        // Its key is nowhere in what a client is shown.
        assert!(!seen.to_string().contains(key));

        // A used code is refused, and so is a cancelled one.
        let (status, refused) = trade(code).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(refused["error"]["problem"], "wrong_code");
        let (_, made) = call(&server, "POST", "/v1/pairing-code", None, HERE, "").await;
        call(&server, "DELETE", "/v1/pairing-code", None, HERE, "").await;
        let (status, _) = trade(&link_secret(&made)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_device_has_the_models_and_settings_but_not_the_other_devices() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (phone, phone_key) = add_device(&server, "Alex's iPhone").await;
        let (laptop, laptop_key) = add_device(&server, "Work laptop").await;
        let as_phone = |method: &'static str, path: String, body: &'static str| {
            let server = Arc::clone(&server);
            let key = phone_key.clone();
            async move { call(&server, method, &path, Some(&key), ELSEWHERE, body).await }
        };

        // Full control of models and settings.
        let change = r#"{"speech_model":"qwen3_asr"}"#;
        let (status, changed) = as_phone("PUT", "/v1/settings".into(), change).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(changed["speech"], "qwen3_asr");
        // A delete that waited for its Undo leaves the model in use alone.
        let (status, kept) = as_phone("DELETE", "/v1/models/qwen3_asr/unused".into(), "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(kept["removed"], false);
        let (_, kept) = as_phone("GET", "/v1/status".into(), "").await;
        assert_eq!(kept["speech"], "qwen3_asr");
        let (status, _) = as_phone("DELETE", "/v1/models/qwen3_asr".into(), "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, gone) = as_phone("GET", "/v1/status".into(), "").await;
        assert!(gone["speech"].is_null());

        // Nothing about other devices, and never the Server Key.
        for (method, path) in [
            ("POST", "/v1/pairing-code".to_string()),
            ("DELETE", "/v1/pairing-code".to_string()),
            ("DELETE", format!("/v1/devices/{laptop}")),
            ("GET", "/v1/connection".to_string()),
            ("POST", "/mcp".to_string()),
        ] {
            let (status, refused) = as_phone(method, path.clone(), "{}").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
            assert_eq!(refused["error"]["problem"], "owner_only");
        }
        // The owner disconnects a device: its key stops working at once.
        let key = server.settings.get().key;
        let path = format!("/v1/devices/{laptop}");
        let (status, _) = call(&server, "DELETE", &path, Some(&key), ELSEWHERE, "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let asked = call(
            &server,
            "GET",
            "/v1/status",
            Some(&laptop_key),
            ELSEWHERE,
            "",
        )
        .await;
        assert_eq!(asked.0, StatusCode::UNAUTHORIZED);
        let (status, _) = call(&server, "DELETE", &path, None, HERE, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // A device may disconnect itself. With no device left, nothing is shared.
        assert!(server.shares());
        let (status, _) = as_phone("DELETE", format!("/v1/devices/{phone}"), "").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!server.shares());
    }

    #[tokio::test]
    async fn a_status_stream_sends_the_status_and_then_what_changes() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, key) = add_device(&server, "Alex's iPhone").await;
        let response = send(&server, "GET", "/v1/events", Some(&key), ELSEWHERE, "").await;
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let mut body = response.into_body();
        let mut next = async || {
            let frame = body.frame().await?.unwrap().into_data().unwrap();
            let event = String::from_utf8(frame.to_vec()).unwrap();
            let Some(status) = event.strip_prefix("event: status\ndata: ") else {
                return Some(serde_json::Value::String(event));
            };
            Some(serde_json::from_str::<serde_json::Value>(status).unwrap())
        };
        let first = next().await.unwrap();
        assert!(first["writing_style"].is_null());
        assert_eq!(first["devices"][0]["name"], "Alex's iPhone");

        let change = r#"{"writing_style":"semi_casual"}"#;
        call(&server, "PUT", "/v1/settings", None, HERE, change).await;
        assert_eq!(next().await.unwrap()["writing_style"], "semi_casual");

        // A disconnected device is told so, and its stream ends.
        let id = first["devices"][0]["id"].as_str().unwrap();
        call(
            &server,
            "DELETE",
            &format!("/v1/devices/{id}"),
            None,
            HERE,
            "",
        )
        .await;
        let goodbye = next().await.unwrap();
        assert!(goodbye
            .as_str()
            .unwrap()
            .starts_with("event: disconnected\n"));
        assert!(next().await.is_none());
    }

    #[tokio::test]
    async fn a_first_status_waits_for_the_providers_only_where_dictation_uses_one() {
        let speech = crate::models::catalogue().speech_default.model.as_str();
        for (cleanup, paired) in [
            (local::ID, false),
            (local::ID, true),
            (claude_code::ID, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let server = server(dir.path());
            server.library.pretend_installed(speech);
            server
                .settings
                .update(|config| {
                    config.speech_model = Some(speech.into());
                    config.cleanup = Some(crate::config::CleanupChoice {
                        provider: cleanup.into(),
                        model: None,
                    });
                })
                .unwrap();
            let caller = if paired {
                Caller::Device(add_device(&server, "Work laptop").await.0)
            } else {
                Caller::Owner
            };
            let mut follower = Follower {
                changes: server.changes.follow(),
                server: Arc::clone(&server),
                caller,
                seen: None,
            };
            let mut first = Box::pin(follower.next());
            let at_once = futures_util::poll!(&mut first).is_ready();
            assert_eq!(at_once, cleanup == local::ID, "{cleanup}");
            if !at_once {
                continue;
            }
            drop(first);
            let (_, status) = follower.seen.as_ref().unwrap();
            let status: serde_json::Value = serde_json::from_str(status).unwrap();
            assert_eq!(status["speech"], speech);
            assert_eq!(status["cleanup"]["provider"], cleanup);
            // Not there yet, rather than shown as missing or signed out.
            let shown = |status: &serde_json::Value| {
                let text = status["text"].as_array().unwrap();
                text.iter()
                    .any(|provider| provider["id"] == claude_code::ID)
            };
            assert!(!shown(&status));
            // They are asked all the same, and the stream says when they answer.
            let answered = async {
                while !shown(&serde_json::from_str(&follower.seen.as_ref().unwrap().1).unwrap()) {
                    follower.next().await.unwrap();
                }
            };
            let waited = tokio::time::timeout(Duration::from_secs(30), answered).await;
            assert!(waited.is_ok());
        }
    }

    #[tokio::test]
    async fn a_status_stream_stops_waiting_when_its_device_is_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (id, _) = add_device(&server, "Alex's iPhone").await;
        let mut follower = Follower {
            changes: server.changes.follow(),
            server: Arc::clone(&server),
            caller: Caller::Device(id.clone()),
            seen: None,
        };
        // The providers never say what they are.
        let waiting = follower.unless_disconnected(std::future::pending::<()>());
        let disconnect = async {
            tokio::task::yield_now().await;
            server.devices.remove(&id).unwrap();
        };
        let both = async { tokio::join!(waiting, disconnect).0 };
        let waited = tokio::time::timeout(Duration::from_secs(5), both).await;
        assert_eq!(waited, Ok(None));
    }

    #[tokio::test]
    async fn a_chosen_model_is_saved_and_an_empty_one_goes_back_to_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let key = server.settings.get().key;
        let change = |body: &'static str| {
            let server = Arc::clone(&server);
            let key = key.clone();
            async move { call(&server, "PUT", "/v1/settings", Some(&key), HERE, body).await }
        };
        change(r#"{"claude_model":"sonnet"}"#).await;
        assert_eq!(
            server.settings.get().claude_model.as_deref(),
            Some("sonnet")
        );
        // Reopened from disk, the choice is still there.
        let reopened = Settings::open(Home::at(dir.path())).unwrap();
        assert_eq!(reopened.get().claude_model.as_deref(), Some("sonnet"));
        change(r#"{"claude_model":""}"#).await;
        assert_eq!(server.settings.get().claude_model, None);
    }

    #[tokio::test]
    async fn codex_provider_is_registered_in_status_settings_and_generation() {
        let dir = tempfile::tempdir().unwrap();
        let server = server(dir.path());
        let (_, status) = call(&server, "GET", "/v1/status", None, HERE, "").await;
        let providers = status["text"].as_array().unwrap();
        let ids: Vec<&str> = providers
            .iter()
            .filter_map(|provider| provider["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "chatgpt",
                "codex",
                "claude_code",
                "antigravity",
                "local",
                "openai_api",
                "claude_api",
                "gemini_api"
            ]
        );

        let codex = providers
            .iter()
            .find(|provider| provider["id"] == "codex")
            .unwrap();
        assert_eq!(codex["name"], "ChatGPT via Codex");
        assert_eq!(codex["kind"], "chat");
        assert_eq!(codex["ready"], false);
        assert_eq!(codex["writing_style"], true);
        assert_eq!(codex["default_model"], crate::codex::MODEL);
        assert!(codex.get("effort").is_none());
        assert_eq!(
            codex["models"],
            serde_json::json!([{"id": crate::codex::MODEL, "name": crate::codex::MODEL_NAME}])
        );
        assert!(codex["install"]["command"].is_string());

        // Settings accept `codex` as the cleanup provider.
        let (code, updated) = call(
            &server,
            "PUT",
            "/v1/settings",
            None,
            HERE,
            r#"{"cleanup_provider":"codex"}"#,
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(updated["cleanup"]["provider"], "codex");
        assert_eq!(updated["cleanup"]["kind"], "chat");
        assert_eq!(updated["cleanup"]["model"], crate::codex::MODEL);
        assert_eq!(updated["cleanup"]["writing_style"], true);

        // Generation validates input, model, and isolated sign-in state.
        let (code, body) = call(
            &server,
            "POST",
            "/v1/text",
            None,
            HERE,
            r#"{"provider":"codex","instructions":"Clean.","input":"  "}"#,
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["problem"], "bad_request");

        let (code, body) = call(
            &server,
            "POST",
            "/v1/text",
            None,
            HERE,
            r#"{"provider":"codex","instructions":"Clean.","input":"hi","model":"other"}"#,
        )
        .await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["problem"], "unknown_model");

        let (code, body) = call(
            &server,
            "POST",
            "/v1/text",
            None,
            HERE,
            r#"{"provider":"codex","instructions":"Clean.","input":"hi"}"#,
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert!(matches!(
            body["error"]["problem"].as_str(),
            Some("not_installed" | "not_signed_in")
        ));

        // Account check keeps the isolated status and rejects non-managed installers.
        let (code, acct) = call(&server, "GET", "/v1/codex/account", None, HERE, "").await;
        assert_eq!(code, StatusCode::OK);
        assert!(matches!(
            acct.as_str(),
            Some("not_installed" | "not_signed_in")
        ));

        for unmanaged in ["chatgpt", "local", "evil"] {
            let path = format!("/v1/text/{unmanaged}/install");
            let (code, body) = call(&server, "POST", &path, None, HERE, "").await;
            assert_eq!(code, StatusCode::NOT_FOUND);
            assert_eq!(body["error"]["problem"], "unknown_provider");
        }
    }

    #[tokio::test]
    async fn claude_code_sign_out_runs_locally_refreshes_status_and_preserves_other_providers() {
        let dir = tempfile::tempdir().unwrap();
        let state_file = dir.path().join("signed-in");
        let logout_log = dir.path().join("logout.log");
        std::fs::write(&state_file, "1").unwrap();
        let fake = claude_code::tests::write_fake_cli(dir.path(), &state_file, &logout_log);

        let server = server(dir.path());
        server.text.claude_code.set_test_program(Some(fake));
        let (_, device_key) = add_device(&server, "Alex's iPhone").await;
        let owner_key = server.settings.get().key;

        // Paired device and remote owner requests are rejected without invoking Claude.
        for key in [&owner_key, &device_key] {
            let (code, body) = call(
                &server,
                "DELETE",
                "/v1/text/claude_code/sign-in",
                Some(key),
                ELSEWHERE,
                "",
            )
            .await;
            assert_eq!(code, StatusCode::FORBIDDEN);
            assert_eq!(body["error"]["problem"], "this_computer_only");
        }
        // Cross-origin local browser requests are also rejected, even with the Server Key.
        let mut cross_origin = axum::http::Request::builder()
            .method("DELETE")
            .uri("/v1/text/claude_code/sign-in")
            .header(header::HOST, "127.0.0.1:47800")
            .header(header::ORIGIN, "https://example.com")
            .header(header::AUTHORIZATION, format!("Bearer {owner_key}"))
            .body(Body::empty())
            .unwrap();
        cross_origin
            .extensions_mut()
            .insert(ConnectInfo(HERE.parse::<SocketAddr>().unwrap()));
        let response = router(Arc::clone(&server))
            .oneshot(cross_origin)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["problem"], "this_computer_only");
        assert!(!logout_log.exists());
        assert!(state_file.exists());

        // Initially signed in.
        let (code, before) = call(&server, "GET", "/v1/status", None, HERE, "").await;
        assert_eq!(code, StatusCode::OK);
        let find_claude = |status: &serde_json::Value| {
            status["text"]
                .as_array()
                .unwrap()
                .iter()
                .find(|provider| provider["id"] == claude_code::ID)
                .unwrap()
                .clone()
        };
        let claude_before = find_claude(&before);
        assert_eq!(claude_before["ready"], true);
        assert_eq!(claude_before["account"], "owner@example.com");
        assert_eq!(claude_before["action"], "use");

        // Explicit local DELETE signs out, returns 204, and refreshes cached providers.
        let changes = server.changes.follow();
        let (code, body) = call(
            &server,
            "DELETE",
            "/v1/text/claude_code/sign-in",
            None,
            HERE,
            "",
        )
        .await;
        assert_eq!(code, StatusCode::NO_CONTENT);
        assert!(body.is_null());
        assert_eq!(
            std::fs::read_to_string(&logout_log).unwrap().trim(),
            "auth logout"
        );
        assert!(!state_file.exists());
        assert!(changes.has_changed().unwrap());

        let known = server.known_providers().await;
        let claude_known = known
            .iter()
            .find(|provider| provider.id == claude_code::ID)
            .unwrap();
        assert!(!claude_known.ready);
        assert_eq!(claude_known.problem, Some(Problem::NotSignedIn));
        assert_eq!(claude_known.action, Some(crate::text::Action::SignIn));
        assert_eq!(claude_known.account, None);

        let (code, after) = call(&server, "GET", "/v1/status", None, HERE, "").await;
        assert_eq!(code, StatusCode::OK);
        let claude_after = find_claude(&after);
        assert_eq!(claude_after["ready"], false);
        assert_eq!(claude_after["problem"], "not_signed_in");
        assert_eq!(claude_after["action"], "sign_in");
        assert!(claude_after.get("account").is_none());

        // Failing CLI surfaces a private upstream error without leaking CLI output.
        let secret = "sk-ant-http-secret-do-not-leak";
        server
            .text
            .claude_code
            .set_test_program(Some(claude_code::tests::write_failing_cli(
                dir.path(),
                secret,
            )));
        let (code, body) = call(
            &server,
            "DELETE",
            "/v1/text/claude_code/sign-in",
            None,
            HERE,
            "",
        )
        .await;
        assert_eq!(code, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"]["problem"], "upstream");
        assert_eq!(body["error"]["message"], "Claude Code could not sign out");
        assert!(!body.to_string().contains(secret));

        // Missing CLI returns Conflict / not_installed.
        server.text.claude_code.set_test_program(None);
        let (code, body) = call(
            &server,
            "DELETE",
            "/v1/text/claude_code/sign-in",
            None,
            HERE,
            "",
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(body["error"]["problem"], "not_installed");

        // Antigravity and direct ChatGPT local sign-out remain supported in this empty temp home.
        for path in ["/v1/text/antigravity/sign-in", "/v1/text/chatgpt/sign-in"] {
            let (code, body) = call(&server, "DELETE", path, None, HERE, "").await;
            assert_eq!(code, StatusCode::NO_CONTENT, "{path}");
            assert!(body.is_null(), "{path}");
        }

        // Unsupported and unknown providers stay rejected with unknown_provider.
        for unsupported in ["codex", "local", "nobody"] {
            let path = format!("/v1/text/{unsupported}/sign-in");
            let (code, body) = call(&server, "DELETE", &path, None, HERE, "").await;
            assert_eq!(code, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body["error"]["problem"], "unknown_provider", "{path}");
        }
    }
}
