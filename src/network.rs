//! How ServeMate is reached.
//!
//! The server always answers its own computer. It answers the network only
//! while it shares: while a pairing code is live or a device is added (see
//! [`Server::shares`]). The switch needs no restart: the server's one
//! listening socket is closed and opened again on the other address. This
//! computer's own connections stay through it. Those of other devices end
//! when the server stops sharing.
//!
//! While it shares, the server also says so on the local network (mDNS), so
//! a computer that wants to be added can find it by name.
//!
//! Every connection from another device is TLS, with the server's own key
//! (see `tls.rs`): the network never gets an answer in plain HTTP. Only this
//! computer's own connections, which come from a loopback address, are plain.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::ConnectInfo;
use axum::serve::ListenerExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::http::Caller;
use crate::server::Server;
use crate::tls::hex;

/// The service a computer browses for to find ServeMates. As the pairing
/// link's `talkmate://` (see [`pairing_link`]), a protocol name from
/// ServeMate's first name, which paired apps use: it stays as it is.
const SERVICE: &str = "_talkmate._tcp.local.";
/// How the server's host name on the network starts, before its id: a name
/// from before the rename to ServeMate, which stays as [`SERVICE`] does.
const HOST_PREFIX: &str = "servermate-";
/// The most addresses a pairing link carries.
const LINK_ADDRESSES: usize = 6;
/// How long after the network could not be listened on it is tried again:
/// the first time, and at most. Each wait is twice the one before.
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// How long another device's connection lasts after the server stopped
/// sharing: the time a reply on its way has to be sent.
const LAST_REPLY: Duration = Duration::from_secs(1);
/// How long another device has to finish its TLS handshake.
const HANDSHAKE_TIME: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(5)
};
/// How long another device's connection may last before one of its requests
/// carried a key that works (see [`Trusted`]): long enough to pair, too
/// short to hold a place for long. A trusted connection has no limit, so a
/// long recording, or a status stream, is never cut off.
const TRIAL_TIME: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(10)
};
/// The most connections other devices hold at once before a key works on
/// them, from all addresses and from any one. More are closed as they come.
/// Trusted connections, and this computer's own, are never counted, so they
/// always get through.
const MOST_REMOTE_CONNECTIONS: usize = 64;
const MOST_FROM_ONE_ADDRESS: usize = 8;

/// Starts listening on `port`: on the network when the server shares, else
/// on this computer only.
pub async fn open(server: Arc<Server>, port: u16) -> Result<Door> {
    let network = (!local_only()).then_some(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    Door::open(server, port, network, true).await
}

// A new debug executable should not inherit the installed app's network
// listener just because the same account already has paired devices.
fn local_only() -> bool {
    cfg!(test)
        || (cfg!(all(windows, debug_assertions))
            && crate::models::app_managed()
            && crate::config::env("DEV_LAN").as_deref() != Some(std::ffi::OsStr::new("1")))
}

/// Answers requests through `door` until the server is stopped.
pub async fn serve(server: Arc<Server>, door: Door) -> Result<()> {
    // Tapped for nothing: axum gives the peer to a tapped listener.
    let door = door.tap_io(|_| ());
    let shutdown = Arc::clone(&server.shutdown);
    let app = crate::http::router(server).layer(axum::middleware::from_fn(peer_info));
    let serving = axum::serve(door, app.into_make_service_with_connect_info::<Peer>());
    // A status stream never ends, so stopping does not wait for connections.
    tokio::select! {
        result = serving => result.context("the server stopped"),
        _ = tokio::signal::ctrl_c() => Ok(()),
        _ = shutdown.notified() => Ok(()),
    }
}

/// The server's listening socket, on the address that fits whether the
/// server shares.
pub struct Door {
    server: Arc<Server>,
    /// Takes the TLS handshake of another device's connection.
    tls: tokio_rustls::TlsAcceptor,
    port: u16,
    /// The address that other devices reach. Tests use this computer's own.
    network_host: Option<IpAddr>,
    advertises: bool,
    changes: watch::Receiver<()>,
    /// Whether the server shared when the socket was last opened.
    shared: bool,
    /// Gone only while the socket is being opened again.
    listener: Option<TcpListener>,
    advert: Option<Advert>,
    /// Set while the server shares but the network could not be listened
    /// on: when to try again, and the wait that led there.
    retry: Option<(Instant, Duration)>,
    /// Followed by the connections of other devices. It is replaced when the
    /// server stops sharing, which ends them (see [`Connection`]).
    sharing: watch::Sender<()>,
    /// One permit for each untrusted connection other devices may hold.
    remote: Arc<Semaphore>,
    /// The untrusted connections each address holds.
    per_address: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

impl Door {
    async fn open(
        server: Arc<Server>,
        port: u16,
        network_host: Option<IpAddr>,
        advertises: bool,
    ) -> Result<Self> {
        let mut door = Self {
            changes: server.changes.follow(),
            shared: network_host.is_some() && server.shares(),
            tls: server.tls()?.acceptor.clone(),
            server,
            port,
            network_host,
            advertises,
            listener: None,
            advert: None,
            retry: None,
            sharing: watch::channel(()).0,
            remote: Arc::new(Semaphore::new(MOST_REMOTE_CONNECTIONS)),
            per_address: Arc::default(),
        };
        let (listener, on_network) = door.bind().await;
        let listener = listener
            .with_context(|| format!("port {port} is in use; is ServeMate already running?"))?;
        // Port 0 is any free port; the door keeps the one it got.
        door.port = listener.local_addr()?.port();
        door.opened(listener, on_network);
        Ok(door)
    }

    /// The port the door listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// A socket for whether the server shares, and whether it is on the
    /// network. When the network cannot be listened on, the socket answers
    /// this computer only.
    async fn bind(&self) -> (io::Result<TcpListener>, bool) {
        if let Some(host) = self.network_host.filter(|_| self.shared) {
            match TcpListener::bind((host, self.port)).await {
                Ok(listener) => return (Ok(listener), true),
                Err(error) => log::warn!("the network could not be listened on: {error}"),
            }
        }
        let this_computer = TcpListener::bind((Ipv4Addr::LOCALHOST, self.port)).await;
        (this_computer, false)
    }

    fn opened(&mut self, listener: TcpListener, on_network: bool) {
        self.listener = Some(listener);
        self.server.set_on_network(on_network);
        if on_network && self.advertises {
            self.advert = Advert::start(&self.server.settings.get().id, self.port);
        }
        // What stopped the network may pass: a later try may get through.
        self.retry = (self.shared && !on_network).then(|| {
            let wait = self.retry.map_or(FIRST_RETRY, |(_, wait)| wait * 2);
            let wait = wait.min(LONGEST_RETRY);
            (Instant::now() + wait, wait)
        });
        log::info!(
            "{}",
            if on_network {
                "other devices can connect"
            } else {
                "only this computer can connect"
            }
        );
    }

    /// Closes the socket and opens it again for whether the server shares.
    /// The old socket goes first: on Linux the two addresses cannot hold the
    /// port together.
    async fn reopen(&mut self) {
        self.advert = None;
        self.listener = None;
        if !self.shared {
            // The connections of other devices end with the sharing.
            self.sharing = watch::channel(()).0;
        }
        let (listener, on_network) = loop {
            match self.bind().await {
                (Ok(listener), on_network) => break (listener, on_network),
                (Err(error), _) => {
                    log::warn!("port {} could not be opened again: {error}", self.port);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        self.opened(listener, on_network);
    }

    /// An accepted connection, as the server keeps it: this computer's own
    /// for as long as it lasts, in plain HTTP; another device's while the
    /// server shares, over TLS. `None` when other devices, or this one's
    /// address, hold as many untrusted connections as they may: the new one
    /// is closed.
    fn connection(&self, stream: TcpStream, peer: SocketAddr) -> Option<Connection> {
        // A reply is small and waited for; it is not held back to fill a packet.
        let _ = stream.set_nodelay(true);
        if peer.ip().is_loopback() {
            return Some(Connection {
                stream: Stream::Plain(stream),
                life: Life::Kept,
                server: Arc::clone(&self.server),
                trust: Arc::default(),
                standing: Standing::Own,
            });
        }
        let Some(slot) = AddressSlot::take(&self.per_address, peer.ip()) else {
            log::debug!("a connection from {peer} was closed: that address holds too many");
            return None;
        };
        let Ok(permit) = Arc::clone(&self.remote).try_acquire_owned() else {
            log::debug!("a connection from {peer} was closed: too many are open");
            return None;
        };
        let mut sharing = self.sharing.subscribe();
        Some(Connection {
            stream: Stream::Handshake(Box::pin(tokio::time::timeout(
                HANDSHAKE_TIME,
                self.tls.accept(stream),
            ))),
            life: Life::Shared(Box::pin(async move {
                let _ = sharing.changed().await;
            })),
            server: Arc::clone(&self.server),
            trust: Arc::default(),
            standing: Standing::Trial(Trial {
                ends: Box::pin(tokio::time::sleep(TRIAL_TIME)),
                _permit: permit,
                _slot: slot,
            }),
        })
    }
}

impl axum::serve::Listener for Door {
    type Io = Connection;
    type Addr = Peer;

    async fn accept(&mut self) -> (Connection, Peer) {
        loop {
            let shares = self.network_host.is_some() && self.server.shares();
            if shares != self.shared {
                self.shared = shares;
                self.reopen().await;
            }
            let listener = self.listener.as_ref().expect("the door is open");
            let retry = self.retry.map(|(at, _)| at);
            tokio::select! {
                // A connection that waits is taken before the socket is
                // closed for another try at the network.
                biased;
                accepted = listener.accept() => match accepted {
                    Ok((stream, peer)) => {
                        if let Some(connection) = self.connection(stream, peer) {
                            let trust = Arc::clone(&connection.trust);
                            return (connection, Peer { address: peer, trust });
                        }
                    }
                    Err(error) => {
                        log::debug!("a connection could not be accepted: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
                // Something changed: perhaps whether the server shares.
                _ = self.changes.changed() => {}
                _ = tokio::time::sleep_until(retry.unwrap_or_else(Instant::now)),
                    if retry.is_some() => self.reopen().await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<Peer> {
        let address = self
            .listener
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))
            .and_then(TcpListener::local_addr)?;
        Ok(Peer {
            address,
            trust: Arc::default(),
        })
    }
}

/// Done when what a connection waits for has come.
type Wait = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Who is at the other end of a connection: its address, and the
/// connection's own [`Trust`].
#[derive(Clone)]
pub struct Peer {
    address: SocketAddr,
    trust: Arc<Trust>,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.address.fmt(f)
    }
}

/// Gives each request its peer's address, as the HTTP side reads it
/// (`ConnectInfo<SocketAddr>`), and its connection's [`Trust`].
async fn peer_info(
    ConnectInfo(peer): ConnectInfo<Peer>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    request.extensions_mut().insert(ConnectInfo(peer.address));
    request.extensions_mut().insert(peer.trust);
    next.run(request).await
}

/// Whose key worked on one of another device's connections, kept with that
/// connection alone. The HTTP side grants it (`http.rs`); from then on the
/// connection is held to no time and no limit, for as long as that key
/// still works.
#[derive(Default)]
pub struct Trust(Mutex<Option<Caller>>);

impl Trust {
    /// Notes that `caller`'s key worked on the connection. The first stays.
    pub fn grant(&self, caller: Caller) {
        let mut by = self.0.lock().unwrap_or_else(|e| e.into_inner());
        by.get_or_insert(caller);
    }

    /// Whether the connection is trusted now: the owner's key worked on it,
    /// or the key of a device that is still added.
    pub fn holds(&self, server: &Server) -> bool {
        match &*self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            None => false,
            Some(Caller::Owner) => true,
            Some(Caller::Device(id)) => server.devices.has(id),
        }
    }
}

/// One accepted connection. Another device's ends when the server stops
/// sharing, even while it waits for a request or sends a status stream: the
/// server answers the network only while it shares.
pub struct Connection {
    stream: Stream,
    life: Life,
    server: Arc<Server>,
    /// Whose key worked on this connection.
    trust: Arc<Trust>,
    standing: Standing,
}

/// What a connection is held to.
enum Standing {
    /// This computer's own: nothing.
    Own,
    /// Another device's, until a key works on it.
    Trial(Trial),
    /// Another device's, trusted: woken whenever something changes on the
    /// server, to see that the key that trusted it still works. When it no
    /// longer does, as when its device is disconnected, the connection ends
    /// after the reply on its way.
    Trusted(Wait),
}

/// Done at the server's next change.
fn next_change(server: &Server) -> Wait {
    let mut changes = server.changes.follow();
    Box::pin(async move {
        let _ = changes.changed().await;
    })
}

/// An untrusted connection's time, and its places among those other devices
/// may hold, given back once it is trusted or ends.
struct Trial {
    ends: Pin<Box<tokio::time::Sleep>>,
    _permit: OwnedSemaphorePermit,
    _slot: AddressSlot,
}

/// One of the untrusted connections an address may hold.
struct AddressSlot {
    held: Arc<Mutex<HashMap<IpAddr, usize>>>,
    address: IpAddr,
}

impl AddressSlot {
    fn take(held: &Arc<Mutex<HashMap<IpAddr, usize>>>, address: IpAddr) -> Option<Self> {
        let mut counts = held.lock().unwrap_or_else(|e| e.into_inner());
        let count = counts.entry(address).or_default();
        if *count >= MOST_FROM_ONE_ADDRESS {
            return None;
        }
        *count += 1;
        Some(Self {
            held: Arc::clone(held),
            address,
        })
    }
}

impl Drop for AddressSlot {
    fn drop(&mut self) {
        let mut counts = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = counts.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.address);
            }
        }
    }
}

/// What a connection reads and writes through.
enum Stream {
    /// This computer's own.
    Plain(TcpStream),
    /// Another device's, until its TLS handshake is done. One that fails,
    /// such as a request in plain HTTP, or takes longer than
    /// [`HANDSHAKE_TIME`], ends the connection unanswered.
    Handshake(Pin<Box<tokio::time::Timeout<tokio_rustls::Accept<TcpStream>>>>),
    Tls(Box<tokio_rustls::server::TlsStream<TcpStream>>),
}

/// A byte stream in either direction.
trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// How long a connection lasts.
enum Life {
    /// This computer's own connection, which stays.
    Kept,
    /// Another device's, until the server stops sharing.
    Shared(Wait),
    /// The server stopped sharing. No further request is read. The reply on
    /// its way is still sent, for as long as the wait lasts: it may be the
    /// reply to the very request that ended the sharing.
    LastReply(Wait),
    Ended,
}

impl Connection {
    /// Where the connection stands now. It asks to be woken when that changes.
    fn life(&mut self, context: &mut TaskContext<'_>) -> &Life {
        if let Life::Shared(sharing) = &mut self.life {
            if sharing.as_mut().poll(context).is_ready() {
                self.life = Life::LastReply(Box::pin(tokio::time::sleep(LAST_REPLY)));
            }
        }
        if let Life::LastReply(wait) = &mut self.life {
            if wait.as_mut().poll(context).is_ready() {
                self.life = Life::Ended;
            }
        }
        &self.life
    }

    /// Fails once the connection ended. An untrusted one ends when its
    /// time is up; a trusted one gives back its places, and ends once the
    /// key that trusted it no longer works.
    fn check(&mut self, context: &mut TaskContext<'_>) -> io::Result<()> {
        match &mut self.standing {
            Standing::Own => {}
            Standing::Trial(trial) => {
                if self.trust.holds(&self.server) {
                    let mut watching = next_change(&self.server);
                    let _ = watching.as_mut().poll(context);
                    self.standing = Standing::Trusted(watching);
                } else if trial.ends.as_mut().poll(context).is_ready() {
                    self.life = Life::Ended;
                }
            }
            Standing::Trusted(watching) => {
                if watching.as_mut().poll(context).is_ready() {
                    // Watched again before looking, so no change is missed.
                    *watching = next_change(&self.server);
                    let _ = watching.as_mut().poll(context);
                    // As when the server stops sharing, the reply on its way
                    // is still sent: a status stream's last event tells the
                    // device it was disconnected.
                    if !self.trust.holds(&self.server) && matches!(self.life, Life::Shared(_)) {
                        self.life = Life::LastReply(Box::pin(tokio::time::sleep(LAST_REPLY)));
                    }
                }
            }
        }
        match self.life(context) {
            Life::Ended => Err(io::ErrorKind::ConnectionAborted.into()),
            _ => Ok(()),
        }
    }

    /// The stream to read and write, once a TLS handshake is done.
    fn io(&mut self, context: &mut TaskContext<'_>) -> Poll<io::Result<&mut dyn Io>> {
        if let Stream::Handshake(handshake) = &mut self.stream {
            match handshake.as_mut().poll(context) {
                Poll::Ready(Ok(Ok(tls))) => self.stream = Stream::Tls(Box::new(tls)),
                Poll::Ready(Ok(Err(error))) => return Poll::Ready(Err(error)),
                Poll::Ready(Err(_)) => return Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(Ok(match &mut self.stream {
            Stream::Plain(stream) => stream,
            Stream::Tls(stream) => stream.as_mut(),
            Stream::Handshake(_) => unreachable!("the handshake is done"),
        }))
    }
}

/// Polls `$io` with the stream of `$connection` once it is ready.
macro_rules! through {
    ($connection:expr, $context:expr, |$io:ident| $poll:expr) => {
        match $connection.io($context) {
            Poll::Ready(Ok($io)) => $poll,
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    };
}

impl AsyncRead for Connection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check(context)?;
        if matches!(self.life, Life::LastReply(_)) {
            return Poll::Pending;
        }
        through!(self, context, |io| Pin::new(io).poll_read(context, buffer))
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(context)?;
        through!(self, context, |io| Pin::new(io).poll_write(context, buffer))
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check(context)?;
        through!(self, context, |io| Pin::new(io)
            .poll_write_vectored(context, buffers))
    }

    fn is_write_vectored(&self) -> bool {
        match &self.stream {
            Stream::Plain(stream) => stream.is_write_vectored(),
            Stream::Tls(stream) => stream.is_write_vectored(),
            Stream::Handshake(_) => false,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        through!(self, context, |io| Pin::new(io).poll_flush(context))
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut TaskContext<'_>,
    ) -> Poll<io::Result<()>> {
        through!(self, context, |io| Pin::new(io).poll_shutdown(context))
    }
}

/// The server's entry among the services of the local network, for as long
/// as this lives.
struct Advert {
    daemon: mdns_sd::ServiceDaemon,
    fullname: String,
}

impl Advert {
    /// Best effort: without it a device can still be added with a pairing
    /// link, which carries the server's addresses.
    fn start(id: &str, port: u16) -> Option<Self> {
        let start = || -> mdns_sd::Result<Self> {
            let daemon = mdns_sd::ServiceDaemon::new()?;
            let properties = [
                ("id", id),
                ("name", computer_name()),
                ("system", system()),
                ("api", &crate::http::API_VERSION.to_string()),
            ];
            // A name on the network holds 63 bytes at most.
            let mut name = computer_name();
            while name.len() > 63 {
                name = &name[..name.len() - name.chars().next_back().map_or(1, char::len_utf8)];
            }
            let service = mdns_sd::ServiceInfo::new(
                SERVICE,
                name,
                &format!("{HOST_PREFIX}{id}.local."),
                (),
                port,
                &properties[..],
            )?
            // The computer's addresses change with its network.
            .enable_addr_auto();
            let fullname = service.get_fullname().to_string();
            daemon.register(service)?;
            Ok(Self { daemon, fullname })
        };
        start()
            .inspect_err(|error| log::warn!("the server could not be announced: {error}"))
            .ok()
    }
}

impl Drop for Advert {
    fn drop(&mut self) {
        // The daemon says goodbye for the service, then stops.
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

/// This computer's name, as its owner knows it.
pub fn computer_name() -> &'static str {
    static NAME: LazyLock<String> = LazyLock::new(|| {
        whoami::devicename()
            .ok()
            .map(|name| name.trim().chars().take(48).collect::<String>())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "ServeMate".into())
    });
    &NAME
}

/// What this computer runs, as a person names it.
pub fn system() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// This computer's address on its network, as other devices reach it. No
/// packet is sent: the socket is only asked which address it would use.
pub fn network_address() -> Option<IpAddr> {
    if local_only() {
        return None;
    }
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("192.0.2.1", 9)).ok()?;
    socket.local_addr().ok().map(|address| address.ip())
}

/// Every address another device may reach this computer at, the likeliest
/// first: a computer can be on several networks (Wi-Fi, a cable, Tailscale).
pub fn addresses() -> Vec<IpAddr> {
    if local_only() {
        return Vec::new();
    }
    let mut addresses: Vec<IpAddr> = network_address().into_iter().collect();
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        let address = interface.ip();
        if address.is_ipv4()
            && !interface.is_loopback()
            && !interface.is_link_local()
            && !addresses.contains(&address)
        {
            addresses.push(address);
        }
    }
    addresses.retain(|address| !address.is_unspecified());
    addresses
}

/// What a phone reads from the pairing QR code: everything it needs to
/// reach this server, know its key (`fingerprint`) and trade the code's
/// `secret` for its own key, with no discovery. The secret goes in the
/// field `code`; the six digits a person sees are never in the link.
pub fn pairing_link(id: &str, port: u16, secret: &str, fingerprint: &[u8; 32]) -> String {
    let mut link = url::Url::parse("talkmate://pair").expect("a valid link");
    {
        let mut query = link.query_pairs_mut();
        query
            .append_pair("v", "2")
            .append_pair("code", secret)
            .append_pair("fp", &hex(fingerprint))
            .append_pair("port", &port.to_string())
            .append_pair("id", id)
            .append_pair("name", computer_name());
        for address in addresses().iter().take(LINK_ADDRESSES) {
            query.append_pair("host", &address.to_string());
        }
    }
    link.into()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};

    use super::*;
    use crate::config::{Home, Settings};

    /// The names paired apps and devices know the server by are protocol:
    /// they stayed as they were through the rename to ServeMate, so no
    /// device has to pair again.
    #[test]
    fn the_names_paired_devices_know_stay_after_the_rename() {
        use crate::devices::{CLIENT_CONFIRMS, CLIENT_SIDE, SERVER_CONFIRMS, SERVER_SIDE};
        assert_eq!(SERVICE, "_talkmate._tcp.local.");
        assert_eq!(HOST_PREFIX, "servermate-");
        assert_eq!(crate::tls::NAME, "servermate");
        assert_eq!(crate::http::PROTOCOL_NAME, "TalkMate Server");
        assert_eq!(crate::http::API_VERSION, 2);
        assert_eq!(
            [CLIENT_SIDE, SERVER_SIDE, CLIENT_CONFIRMS, SERVER_CONFIRMS],
            [
                &b"talkmate client"[..],
                b"talkmate server",
                b"talkmate client confirms",
                b"talkmate server confirms",
            ]
        );
        let link = pairing_link("abc", 47800, "482913", &[0xab; 32]);
        assert!(link.starts_with("talkmate://pair?v=2&"), "{link}");
    }

    #[test]
    fn a_pairing_link_carries_the_code_and_how_to_reach_the_server() {
        let link = url::Url::parse(&pairing_link("abc", 47800, "482913", &[0xab; 32])).unwrap();
        assert_eq!(link.scheme(), "talkmate");
        let value = |name: &str| {
            let found = link.query_pairs().find(|(key, _)| key == name);
            found.map(|(_, value)| value.into_owned())
        };
        assert_eq!(value("v").as_deref(), Some("2"));
        assert_eq!(value("code").as_deref(), Some("482913"));
        assert_eq!(value("fp"), Some("ab".repeat(32)));
        assert_eq!(value("port").as_deref(), Some("47800"));
        assert_eq!(value("id").as_deref(), Some("abc"));
        assert_eq!(value("name").as_deref(), Some(computer_name()));
    }

    /// One plain request on a new connection; the reply's first line.
    fn get(port: u16, path: &str) -> std::io::Result<String> {
        let mut connection = std::net::TcpStream::connect(("127.0.0.1", port))?;
        write!(
            connection,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        )?;
        let mut reply = String::new();
        connection.read_to_string(&mut reply)?;
        Ok(reply.lines().next().unwrap_or_default().to_string())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_door_opens_again_without_a_restart_and_keeps_its_connections() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        // This computer's own address stands in for the network's, so the
        // test asks nothing of a firewall.
        let host: IpAddr = Ipv4Addr::LOCALHOST.into();
        let door = Door::open(Arc::clone(&server), 0, Some(host), false)
            .await
            .unwrap();
        let port = door.port;
        tokio::spawn(serve(Arc::clone(&server), door));

        // A status stream that stays open while the door opens again. It
        // tells when the server is on the network and when it is not.
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "GET /v1/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        )
        .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut lines = BufReader::new(stream).lines();
        let mut wait_until_on_network = move |wanted: bool| loop {
            let line = lines.next().expect("the stream stays open").unwrap();
            let Some(status) = line.strip_prefix("data: ") else {
                continue;
            };
            let status: serde_json::Value = serde_json::from_str(status).unwrap();
            if status["on_network"] == wanted {
                break;
            }
        };
        wait_until_on_network(false);

        // A pairing code makes the server share, and its end stops that.
        server.devices.start_pairing();
        wait_until_on_network(true);
        assert!(get(port, "/v1/info").unwrap().contains("200"));
        server.devices.cancel_pairing();
        wait_until_on_network(false);
        assert!(get(port, "/v1/info").unwrap().contains("200"));
    }

    /// A TLS client that takes any server key: these tests are about the
    /// server's side.
    pub(crate) fn any_key_client() -> tokio_rustls::TlsConnector {
        use rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use rustls::crypto::CryptoProvider;
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use rustls::{DigitallySignedStruct, SignatureScheme};

        #[derive(Debug)]
        struct AnyKey(Arc<CryptoProvider>);
        impl ServerCertVerifier for AnyKey {
            fn verify_server_cert(
                &self,
                _: &CertificateDer<'_>,
                _: &[CertificateDer<'_>],
                _: &ServerName<'_>,
                _: &[u8],
                _: UnixTime,
            ) -> Result<ServerCertVerified, rustls::Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                message: &[u8],
                certificate: &CertificateDer<'_>,
                signed: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                rustls::crypto::verify_tls12_signature(
                    message,
                    certificate,
                    signed,
                    &self.0.signature_verification_algorithms,
                )
            }
            fn verify_tls13_signature(
                &self,
                message: &[u8],
                certificate: &CertificateDer<'_>,
                signed: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                rustls::crypto::verify_tls13_signature(
                    message,
                    certificate,
                    signed,
                    &self.0.signature_verification_algorithms,
                )
            }
            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                self.0.signature_verification_algorithms.supported_schemes()
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyKey(provider)))
            .with_no_client_auth();
        tokio_rustls::TlsConnector::from(Arc::new(config))
    }

    fn server_name() -> rustls::pki_types::ServerName<'static> {
        rustls::pki_types::ServerName::try_from(crate::tls::NAME).unwrap()
    }

    #[tokio::test]
    async fn another_devices_connection_never_answers_plain_http() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let host: IpAddr = Ipv4Addr::LOCALHOST.into();
        let door = Door::open(Arc::clone(&server), 0, Some(host), false)
            .await
            .unwrap();
        // A connection taken as the door takes another device's.
        let mut plain = TcpStream::connect((host, door.port)).await.unwrap();
        let (stream, _) = door.listener.as_ref().unwrap().accept().await.unwrap();
        let mut taken = door
            .connection(stream, "192.168.1.20:5000".parse().unwrap())
            .unwrap();
        plain
            .write_all(b"GET /v1/info HTTP/1.1\r\nHost: 192.168.1.10\r\n\r\n")
            .await
            .unwrap();
        // The request is never read as one: the TLS handshake fails.
        let mut buffer = [0u8; 64];
        assert!(taken.read(&mut buffer).await.is_err());
        drop(taken);
        let mut answer = Vec::new();
        let _ = plain.read_to_end(&mut answer).await;
        assert!(!String::from_utf8_lossy(&answer).contains("HTTP/1.1"));
    }

    #[tokio::test]
    async fn a_stalled_handshake_ends_and_a_full_door_still_takes_this_computer() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let host: IpAddr = Ipv4Addr::LOCALHOST.into();
        let door = Door::open(Arc::clone(&server), 0, Some(host), false)
            .await
            .unwrap();
        let remote: SocketAddr = "192.168.1.20:5000".parse().unwrap();
        let take = |peer: SocketAddr| {
            let door = &door;
            async move {
                let near = TcpStream::connect((host, door.port)).await.unwrap();
                let (stream, _) = door.listener.as_ref().unwrap().accept().await.unwrap();
                (near, door.connection(stream, peer))
            }
        };
        // Another device connects and never says a word.
        let (_silent, stalled) = take(remote).await;
        let mut stalled = stalled.unwrap();
        let mut byte = [0u8; 1];
        let ended = stalled.read(&mut byte).await.unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::TimedOut);
        drop(stalled);

        // Other devices hold every place: one more is closed, but this
        // computer's own connection is taken.
        let device = |n: usize| SocketAddr::from(([192, 168, 2, n as u8], 5000));
        let mut held = Vec::new();
        for n in 0..MOST_REMOTE_CONNECTIONS {
            held.push(take(device(n)).await);
        }
        assert!(held.iter().all(|(_, connection)| connection.is_some()));
        assert!(take(device(200)).await.1.is_none());
        assert!(take("127.0.0.1:5000".parse().unwrap()).await.1.is_some());
        // A place comes free when a connection ends.
        held.pop();
        assert!(take(device(200)).await.1.is_some());
    }

    /// A connection taken as the door takes another device's from `peer`,
    /// with its TLS handshake done.
    async fn handshaken(door: &Door, peer: SocketAddr) -> (TlsStream, Connection) {
        use tokio::io::AsyncWriteExt;
        let near = TcpStream::connect(("127.0.0.1", door.port)).await.unwrap();
        let (stream, _) = door.listener.as_ref().unwrap().accept().await.unwrap();
        let mut taken = door.connection(stream, peer).unwrap();
        let (near, flushed) =
            tokio::join!(any_key_client().connect(server_name(), near), taken.flush());
        flushed.unwrap();
        (near.unwrap(), taken)
    }

    type TlsStream = tokio_rustls::client::TlsStream<TcpStream>;

    #[tokio::test]
    async fn a_connection_without_a_key_that_works_is_closed_after_its_trial() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let door = Door::open(
            Arc::clone(&server),
            0,
            Some(Ipv4Addr::LOCALHOST.into()),
            false,
        )
        .await
        .unwrap();
        // Two connections from one address and port, as someone relaying a
        // paired device's traffic could make to two of this computer's
        // addresses: trust belongs to the one a key worked on.
        let peer: SocketAddr = "192.168.1.30:5000".parse().unwrap();
        let (_near, mut untrusted) = handshaken(&door, peer).await;
        let (_near, mut trusted) = handshaken(&door, peer).await;
        trusted.trust.grant(Caller::Owner);
        tokio::time::sleep(TRIAL_TIME + Duration::from_millis(300)).await;
        let mut byte = [0u8; 1];
        let ended = untrusted.read(&mut byte).await.unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::ConnectionAborted);
        // The trusted one still waits for its next request.
        let waiting = tokio::time::timeout(Duration::from_millis(200), trusted.read(&mut byte));
        assert!(waiting.await.is_err());
    }

    #[tokio::test]
    async fn a_connection_a_device_trusted_ends_when_the_device_is_disconnected() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let door = Door::open(
            Arc::clone(&server),
            0,
            Some(Ipv4Addr::LOCALHOST.into()),
            false,
        )
        .await
        .unwrap();
        let code = server.devices.start_pairing();
        let (device, _) = server
            .devices
            .pair(
                &code.secret,
                "Alex's iPhone",
                crate::devices::DeviceKind::Phone,
                None,
            )
            .unwrap();
        let (_near, mut connection) = handshaken(&door, "192.168.1.32:5000".parse().unwrap()).await;
        connection.trust.grant(Caller::Device(device.id.clone()));
        // Trusted, it outlives its trial while it waits for a request.
        let mut byte = [0u8; 1];
        let waiting = tokio::time::timeout(
            TRIAL_TIME + Duration::from_millis(300),
            connection.read(&mut byte),
        );
        assert!(waiting.await.is_err());
        // The owner disconnects the device: the connection ends, after the
        // reply on its way.
        let reading = tokio::spawn(async move { connection.read(&mut byte).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.devices.remove(&device.id).unwrap();
        let ended = tokio::time::timeout(LAST_REPLY + Duration::from_secs(1), reading)
            .await
            .expect("the connection ended")
            .unwrap()
            .unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[tokio::test]
    async fn one_address_holds_a_few_untrusted_connections_and_trust_frees_a_place() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let host: IpAddr = Ipv4Addr::LOCALHOST.into();
        let door = Door::open(Arc::clone(&server), 0, Some(host), false)
            .await
            .unwrap();
        let take = |peer: SocketAddr| {
            let door = &door;
            async move {
                let near = TcpStream::connect((host, door.port)).await.unwrap();
                let (stream, _) = door.listener.as_ref().unwrap().accept().await.unwrap();
                (near, door.connection(stream, peer))
            }
        };
        let from = |port: u16| SocketAddr::from(([192, 168, 1, 40], port));
        let mut held = Vec::new();
        for port in 0..MOST_FROM_ONE_ADDRESS as u16 {
            held.push(take(from(port)).await);
        }
        assert!(held.iter().all(|(_, connection)| connection.is_some()));
        // One more from that address is closed; another address gets in.
        assert!(take(from(100)).await.1.is_none());
        assert!(take("192.168.1.41:5000".parse().unwrap()).await.1.is_some());
        // A key works on one of them: it no longer counts.
        let connection = held[0].1.as_mut().unwrap();
        connection.trust.grant(Caller::Owner);
        let mut byte = [0u8; 1];
        let _ = tokio::time::timeout(Duration::from_millis(50), connection.read(&mut byte)).await;
        assert!(take(from(101)).await.1.is_some());
    }

    fn sharing_server(dir: &std::path::Path) -> Arc<Server> {
        let server = Server::new(Arc::new(Settings::open(Home::at(dir)).unwrap()));
        server.devices.start_pairing();
        server
    }

    #[tokio::test]
    async fn a_local_only_server_stays_private_even_during_pairing() {
        use axum::serve::Listener;
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let mut door = open(Arc::clone(&server), 0).await.unwrap();
        assert!(server.shares());
        assert!(door
            .listener
            .as_ref()
            .unwrap()
            .local_addr()
            .unwrap()
            .ip()
            .is_loopback());
        assert!(!server.on_network() && door.advert.is_none() && door.retry.is_none());
        assert!(addresses().is_empty());
        let _client = TcpStream::connect((Ipv4Addr::LOCALHOST, door.port))
            .await
            .unwrap();
        let _ = door.accept().await;
        assert!(!door.shared && !server.on_network());
    }

    #[tokio::test]
    async fn a_network_that_could_not_be_listened_on_is_tried_again() {
        use axum::serve::Listener;
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        // An address that is not this computer's cannot be listened on.
        let nowhere: IpAddr = Ipv4Addr::new(192, 0, 2, 1).into();
        let mut door = Door::open(Arc::clone(&server), 0, Some(nowhere), false)
            .await
            .unwrap();
        assert!(server.shares() && !server.on_network());

        // What stopped the network passes.
        door.network_host = Some(Ipv4Addr::LOCALHOST.into());
        let mut changes = server.changes.follow();
        let on_network = async {
            while !server.on_network() {
                changes.changed().await.unwrap();
            }
        };
        tokio::select! {
            _ = door.accept() => unreachable!("nobody connects"),
            () = on_network => {}
            () = tokio::time::sleep(Duration::from_secs(10)) => {
                panic!("the network was not tried again")
            }
        }
    }

    #[tokio::test]
    async fn other_devices_connections_end_when_the_server_stops_sharing() {
        use axum::serve::Listener;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let server = sharing_server(dir.path());
        let host: IpAddr = Ipv4Addr::LOCALHOST.into();
        let mut door = Door::open(Arc::clone(&server), 0, Some(host), false)
            .await
            .unwrap();
        // Two connections: this computer's own, and one taken as the door
        // takes another device's.
        let _own_end = TcpStream::connect((host, door.port)).await.unwrap();
        let (mut own, _) = door.accept().await;
        let other_end = TcpStream::connect((host, door.port)).await.unwrap();
        let (stream, _) = door.listener.as_ref().unwrap().accept().await.unwrap();
        let mut other = door
            .connection(stream, "192.168.1.20:5000".parse().unwrap())
            .unwrap();
        // Another device speaks TLS.
        let (other_end, flushed) = tokio::join!(
            any_key_client().connect(server_name(), other_end),
            other.flush()
        );
        let mut other_end = other_end.unwrap();
        flushed.unwrap();
        // A device that was added: its key worked.
        other.trust.grant(Caller::Owner);

        let mut changes = server.changes.follow();
        server.devices.cancel_pairing();
        let mut byte = [0u8; 1];
        let last = async {
            while server.on_network() {
                changes.changed().await.unwrap();
            }
            // The reply on its way is still sent: it may be the one that
            // tells a device it was disconnected. No request is read after it.
            other.write_all(b"reply").await.unwrap();
            other.read(&mut byte).await.unwrap_err()
        };
        let ended = tokio::select! {
            _ = door.accept() => unreachable!("nobody connects"),
            ended = last => ended,
            () = tokio::time::sleep(Duration::from_secs(10)) => {
                panic!("the other device's connection was kept")
            }
        };
        assert_eq!(ended.kind(), io::ErrorKind::ConnectionAborted);
        let mut reply = [0u8; 5];
        other_end.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"reply");
        // This computer's own connection still waits for its request.
        let waiting = tokio::time::timeout(Duration::from_millis(100), own.read(&mut byte));
        assert!(waiting.await.is_err());
    }
}
