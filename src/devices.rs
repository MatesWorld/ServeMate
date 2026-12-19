//! The other devices that may use this server, and how one is added.
//!
//! The owner's computer makes a pairing code: six digits that live two
//! minutes and work once. A device trades the code for a device key of its
//! own. The server keeps each key as its SHA-256 only (`devices.json`), so the
//! file gives no key away. Disconnecting a device forgets its key, which
//! stops working at once.
//!
//! A phone reads a QR code, which holds the server's key fingerprint and,
//! with the same lifetime as the digits, a secret of its own: 128 random
//! bits, which no one can guess. The phone knows the server from its first
//! request and sends that secret as it is ([`Devices::pair`]). A wrong one is
//! just refused. A computer only has the six digits a person typed: it
//! proves it knows them without sending them, and learns that no one sits
//! between it and the server, through SPAKE2 ([`Devices::start_exchange`]).
//!
//! Six digits can be guessed, so they have one try: an exchange that fails,
//! or is left unfinished, uses them up. A guesser gets one try in a million
//! per code the owner makes. The link's secret stays: someone who fails the
//! digits does not stop a phone. Either way, a device added ends the code.

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::changes::Changes;
use crate::config::{random_token, same, Home};

/// How long a pairing code can be traded.
pub const CODE_LIFETIME: Duration = Duration::from_secs(120);
/// How long a computer has to finish the exchange it started. Until then no
/// other exchange starts; after it, the code is used up.
const EXCHANGE_TIME: Duration = Duration::from_secs(10);
/// The random bytes of the secret a pairing link carries: 128 bits.
const SECRET_BYTES: usize = 16;
/// SPAKE2's names for the two sides of a pairing exchange. These and the
/// confirmations are protocol names from ServeMate's first name, which
/// paired apps use: they stay as they are.
pub const CLIENT_SIDE: &[u8] = b"talkmate client";
pub const SERVER_SIDE: &[u8] = b"talkmate server";
/// What each side's confirmation starts with, before the fingerprint.
pub const CLIENT_CONFIRMS: &[u8] = b"talkmate client confirms";
pub const SERVER_CONFIRMS: &[u8] = b"talkmate server confirms";
/// A device's last-active time is saved when it is this many seconds old.
const ACTIVE_STEP_SECONDS: u64 = 60;
const NAME_CHARACTERS: usize = 64;
const DEVICES_FILE: &str = "devices.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Phone,
    Computer,
}

/// What a client may know about a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    /// The name the device gave itself, such as "Alex's iPhone".
    pub name: String,
    pub kind: DeviceKind,
    /// What the device runs, as it said: "iPhone", "Windows".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// When it was added, in seconds since 1970.
    pub created: u64,
    /// When it last used the server, to the minute.
    pub active: u64,
    /// Whether the owner lets it spend the owner's API credits for speech
    /// and cleanup. Off for every device until the owner turns it on on the
    /// server's computer. The keys themselves never leave that computer.
    #[serde(default)]
    pub api_credits: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    device: Device,
    key_sha256: String,
}

struct Code {
    /// What a person types on a computer, proved through an exchange only.
    /// `None` once its one try is used up.
    digits: Option<String>,
    /// What the pairing link carries for a phone, sent as it is.
    secret: String,
    expires: Instant,
    /// The exchange started with the digits, the code's one try.
    exchange: Option<Exchange>,
}

struct Exchange {
    session: String,
    /// The key both sides derive.
    key: Vec<u8>,
    /// When the exchange, left unfinished, has used up the code.
    deadline: Instant,
}

/// A new pairing code: the digits a person sees, and the secret the pairing
/// link carries.
pub struct NewCode {
    pub digits: String,
    pub secret: String,
}

/// Why a device was not added.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The code is wrong, was used, was cancelled or ran out.
    WrongCode,
    /// Another exchange with the code is under way.
    Busy,
    /// No exchange under way has this session. Nothing changed.
    UnknownSession,
    /// The exchange's message cannot be read.
    BadExchange,
    /// The device gave no name.
    NoName,
    /// The device could not be saved.
    NotSaved(String),
}

pub struct Devices {
    home: Home,
    changes: Changes,
    state: Mutex<State>,
}

/// The devices and the pairing code, which change together: a traded code
/// and the device it adds are one step. Whoever asks whether the server
/// shares (see [`Devices::shares`]) never finds the code gone and the device
/// not yet there.
struct State {
    saved: Vec<Saved>,
    code: Option<Code>,
}

impl State {
    /// Whether a pairing code can be traded now. One that ran out is
    /// dropped. An exchange left unfinished used up the digits.
    fn pairing(&mut self) -> bool {
        let now = Instant::now();
        self.code.take_if(|code| code.expires <= now);
        if let Some(live) = self.code.as_mut() {
            if live
                .exchange
                .take_if(|exchange| exchange.deadline <= now)
                .is_some()
            {
                live.digits = None;
            }
        }
        self.code.is_some()
    }

    /// Whether the live code's digits can still add a computer.
    fn digits(&mut self) -> bool {
        self.pairing() && self.code.as_ref().is_some_and(|live| live.digits.is_some())
    }
}

/// One side's proof that it derived `key` and saw the server key
/// `fingerprint`: HMAC-SHA256 with `key`, of `side` and then `fingerprint`.
pub fn confirmation(key: &[u8], side: &[u8], fingerprint: &[u8; 32]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(side);
    mac.update(fingerprint);
    mac.finalize().into_bytes().to_vec()
}

/// Whether `sent` is [`confirmation`] of `key`, `side` and `fingerprint`,
/// compared in constant time.
fn confirmation_matches(key: &[u8], side: &[u8], fingerprint: &[u8; 32], sent: &[u8]) -> bool {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(side);
    mac.update(fingerprint);
    mac.verify_slice(sent).is_ok()
}

impl Devices {
    /// The saved devices. A file that cannot be read admits nobody.
    pub fn open(home: &Home, changes: Changes) -> Self {
        let saved = home.read(DEVICES_FILE).unwrap_or_else(|error| {
            log::warn!("the devices could not be read: {error:#}");
            None
        });
        Self {
            home: home.clone(),
            changes,
            state: Mutex::new(State {
                saved: saved.unwrap_or_default(),
                code: None,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list(&self) -> Vec<Device> {
        let state = self.state();
        state
            .saved
            .iter()
            .map(|saved| saved.device.clone())
            .collect()
    }

    pub fn has(&self, id: &str) -> bool {
        self.state().saved.iter().any(|saved| saved.device.id == id)
    }

    /// Whether other devices have a reason to reach the server: one is
    /// added, or a pairing code can add one.
    pub fn shares(&self) -> bool {
        let mut state = self.state();
        !state.saved.is_empty() || state.pairing()
    }

    /// Makes a new pairing code, in place of any other. The caller tells
    /// [`Changes`] when its lifetime is over.
    pub fn start_pairing(&self) -> NewCode {
        let made = NewCode {
            digits: format!("{:06}", rand::random_range(0..1_000_000u32)),
            secret: random_token(SECRET_BYTES),
        };
        self.state().code = Some(Code {
            digits: Some(made.digits.clone()),
            secret: made.secret.clone(),
            expires: Instant::now() + CODE_LIFETIME,
            exchange: None,
        });
        self.changes.tell();
        made
    }

    pub fn cancel_pairing(&self) {
        self.state().code = None;
        self.changes.tell();
    }

    /// Whether a pairing code can be traded now.
    pub fn pairing(&self) -> bool {
        self.state().pairing()
    }

    /// Whether the pairing code's six digits can still add a computer.
    pub fn pairing_digits(&self) -> bool {
        self.state().digits()
    }

    /// Adds the device that sent the live pairing link's `secret`, and
    /// returns it with its new key. The key is shown this once. A wrong
    /// secret is refused and changes nothing: it cannot be guessed. The six
    /// digits are no secret here; they work only through an exchange. The
    /// code is spent only when the device is saved: a device that could not
    /// be saved may try again.
    pub fn pair(
        &self,
        secret: &str,
        name: &str,
        kind: DeviceKind,
        system: Option<&str>,
    ) -> Result<(Device, String), Refused> {
        let name = short(name);
        if name.is_empty() {
            return Err(Refused::NoName);
        }
        let mut state = self.state();
        state.pairing();
        let live = state.code.as_ref().ok_or(Refused::WrongCode)?;
        if !same(secret.as_bytes(), live.secret.as_bytes()) {
            return Err(Refused::WrongCode);
        }
        self.add(state, name, kind, system)
    }

    /// Starts a pairing exchange with the live code: `spake` is the
    /// computer's SPAKE2 message. Returns the exchange's session and the
    /// server's SPAKE2 message. Nothing in the reply depends on the code
    /// being right, so it tells a guesser nothing. The exchange is the
    /// digits' one try: no other starts while it is under way, and one left
    /// unfinished for [`EXCHANGE_TIME`] uses them up.
    pub fn start_exchange(&self, spake: &[u8]) -> Result<(String, Vec<u8>), Refused> {
        let mut state = self.state();
        if !state.digits() {
            return Err(Refused::WrongCode);
        }
        let live = state.code.as_mut().expect("a live code");
        if live.exchange.is_some() {
            return Err(Refused::Busy);
        }
        let digits = live.digits.as_deref().expect("live digits");
        let (side, message) = Spake2::<Ed25519Group>::start_b(
            &Password::new(digits.as_bytes()),
            &Identity::new(CLIENT_SIDE),
            &Identity::new(SERVER_SIDE),
        );
        let key = side.finish(spake).map_err(|_| Refused::BadExchange)?;
        let session = random_token(12);
        live.exchange = Some(Exchange {
            session: session.clone(),
            key,
            deadline: Instant::now() + EXCHANGE_TIME,
        });
        // When the exchange is left unfinished, the digits go, and a window
        // that shows them says so.
        let changes = self.changes.clone();
        std::thread::spawn(move || {
            std::thread::sleep(EXCHANGE_TIME + Duration::from_millis(100));
            changes.tell();
        });
        Ok((session, message))
    }

    /// Finishes the exchange of `session`: `confirm` is the computer's
    /// [`confirmation`] (`None` when it could not be read), over the server
    /// key `fingerprint` that this server has. It matches only when the
    /// computer used the live code and saw this server's key, so no one sat
    /// between. Then the computer is added, as [`Devices::pair`] adds a
    /// device, and the server's own confirmation comes back with its key.
    /// A session that is not the exchange under way changes nothing. For
    /// that session, anything else uses up the digits; the link's secret
    /// stays.
    pub fn finish_exchange(
        &self,
        session: &str,
        confirm: Option<&[u8]>,
        fingerprint: &[u8; 32],
        name: &str,
        kind: DeviceKind,
        system: Option<&str>,
    ) -> Result<(Device, String, Vec<u8>), Refused> {
        let mut state = self.state();
        if !state.digits() {
            return Err(Refused::WrongCode);
        }
        let under_way = state.code.as_ref().and_then(|live| live.exchange.as_ref());
        if !under_way.is_some_and(|exchange| same(session.as_bytes(), exchange.session.as_bytes()))
        {
            return Err(Refused::UnknownSession);
        }
        // This is the digits' one try: they go, unless the try succeeds.
        let live = state.code.as_mut().expect("a live code");
        let exchange = live.exchange.take().expect("an exchange under way");
        live.digits = None;
        let name = short(name);
        let checked = match confirm {
            None => Err(Refused::BadExchange),
            Some(_) if name.is_empty() => Err(Refused::NoName),
            Some(confirm)
                if confirmation_matches(&exchange.key, CLIENT_CONFIRMS, fingerprint, confirm) =>
            {
                Ok(())
            }
            Some(_) => Err(Refused::WrongCode),
        };
        if let Err(refused) = checked {
            drop(state);
            self.changes.tell();
            return Err(refused);
        }
        let (device, device_key) = self.add(state, name, kind, system)?;
        Ok((
            device,
            device_key,
            confirmation(&exchange.key, SERVER_CONFIRMS, fingerprint),
        ))
    }

    /// Adds a device for the live code, which `state` holds and is spent.
    fn add(
        &self,
        mut state: MutexGuard<'_, State>,
        name: String,
        kind: DeviceKind,
        system: Option<&str>,
    ) -> Result<(Device, String), Refused> {
        let key = format!("tmd_{}", random_token(32));
        let now = now();
        let device = Device {
            id: random_token(9),
            name,
            kind,
            system: system.map(short).filter(|system| !system.is_empty()),
            created: now,
            active: now,
            api_credits: false,
        };
        let mut saved = state.saved.clone();
        saved.push(Saved {
            device: device.clone(),
            key_sha256: sha256(&key),
        });
        self.home
            .write(DEVICES_FILE, &saved)
            .map_err(|error| Refused::NotSaved(format!("{error:#}")))?;
        state.saved = saved;
        state.code = None;
        drop(state);
        self.changes.tell();
        Ok((device, key))
    }

    /// The id of the device whose key is `key`, noting that it is active.
    pub fn with_key(&self, key: &str) -> Option<String> {
        let sent = sha256(key);
        let mut state = self.state();
        let found = state
            .saved
            .iter_mut()
            .find(|saved| same(saved.key_sha256.as_bytes(), sent.as_bytes()))?;
        let id = found.device.id.clone();
        let now = now();
        if now >= found.device.active + ACTIVE_STEP_SECONDS {
            found.device.active = now;
            if let Err(error) = self.home.write(DEVICES_FILE, &state.saved) {
                log::warn!("a device's last use could not be saved: {error:#}");
            }
            drop(state);
            self.changes.tell();
        }
        Some(id)
    }

    /// Whether device `id` may spend the owner's API credits now.
    pub fn uses_api_credits(&self, id: &str) -> bool {
        self.state()
            .saved
            .iter()
            .any(|saved| saved.device.id == id && saved.device.api_credits)
    }

    /// Lets device `id` spend the owner's API credits, or stops it at once.
    /// False when no device has that id.
    pub fn set_api_credits(&self, id: &str, on: bool) -> anyhow::Result<bool> {
        let mut state = self.state();
        let mut saved = state.saved.clone();
        let Some(found) = saved.iter_mut().find(|saved| saved.device.id == id) else {
            return Ok(false);
        };
        if found.device.api_credits == on {
            return Ok(true);
        }
        found.device.api_credits = on;
        self.home.write(DEVICES_FILE, &saved)?;
        state.saved = saved;
        drop(state);
        self.changes.tell();
        Ok(true)
    }

    /// Forgets a device: its key stops working at once. False when no device
    /// has that id.
    pub fn remove(&self, id: &str) -> anyhow::Result<bool> {
        let mut state = self.state();
        let mut saved = state.saved.clone();
        saved.retain(|saved| saved.device.id != id);
        if saved.len() == state.saved.len() {
            return Ok(false);
        }
        self.home.write(DEVICES_FILE, &saved)?;
        state.saved = saved;
        drop(state);
        self.changes.tell();
        Ok(true)
    }
}

/// `text` as a device gives its name or system: trimmed and short.
fn short(text: &str) -> String {
    text.trim().chars().take(NAME_CHARACTERS).collect()
}

fn sha256(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devices(dir: &std::path::Path) -> Devices {
        Devices::open(&Home::at(dir), Changes::default())
    }

    /// A phone, with what it read from the pairing link.
    fn pair(devices: &Devices, secret: &str) -> Result<(Device, String), Refused> {
        devices.pair(secret, " Alex's iPhone ", DeviceKind::Phone, Some("iPhone"))
    }

    #[test]
    fn api_credits_start_off_outlive_a_restart_and_end_with_the_device() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let (device, _) = pair(&devices, &devices.start_pairing().secret).unwrap();
        assert!(!device.api_credits);
        assert!(!devices.uses_api_credits(&device.id));
        assert!(devices.set_api_credits(&device.id, true).unwrap());
        let reopened = self::devices(dir.path());
        assert!(reopened.uses_api_credits(&device.id));
        assert!(reopened.list()[0].api_credits);
        assert!(reopened.set_api_credits(&device.id, false).unwrap());
        assert!(!reopened.uses_api_credits(&device.id));
        assert!(reopened.set_api_credits(&device.id, true).unwrap());
        assert!(reopened.remove(&device.id).unwrap());
        assert!(!reopened.uses_api_credits(&device.id));
        assert!(!reopened.set_api_credits(&device.id, true).unwrap());
        // A device saved before the permission existed reads as not allowed.
        let old: Device =
            serde_json::from_str(r#"{"id":"a","name":"b","kind":"phone","created":1,"active":1}"#)
                .unwrap();
        assert!(!old.api_credits);
    }

    #[test]
    fn a_link_secret_adds_one_device_whose_key_outlives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        assert!(!devices.pairing());
        let code = devices.start_pairing();
        assert_eq!(code.digits.len(), 6);
        // 128 bits, in URL-safe base64.
        assert_eq!(code.secret.len(), 22);
        assert!(devices.pairing());

        let (device, key) = pair(&devices, &code.secret).unwrap();
        assert_eq!(device.name, "Alex's iPhone");
        assert!(key.starts_with("tmd_"));
        // The code is spent.
        assert!(!devices.pairing());
        assert_eq!(
            pair(&devices, &code.secret).unwrap_err(),
            Refused::WrongCode
        );

        // The file holds the key's hash only.
        let file = std::fs::read_to_string(dir.path().join(DEVICES_FILE)).unwrap();
        assert!(!file.contains(&key));
        let reopened = self::devices(dir.path());
        assert_eq!(reopened.with_key(&key), Some(device.id.clone()));
        assert_eq!(reopened.with_key("tmd_wrong"), None);

        assert!(reopened.remove(&device.id).unwrap());
        assert_eq!(reopened.with_key(&key), None);
        assert!(!reopened.remove(&device.id).unwrap());
    }

    #[test]
    fn a_wrong_secret_is_refused_and_the_code_stays() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        let wrong = random_token(SECRET_BYTES);
        assert_eq!(pair(&devices, &wrong).unwrap_err(), Refused::WrongCode);
        assert!(devices.pairing());
        pair(&devices, &code.secret).unwrap();
    }

    #[test]
    fn the_six_digits_add_no_phone() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        assert_eq!(
            pair(&devices, &code.digits).unwrap_err(),
            Refused::WrongCode
        );
        assert!(devices.list().is_empty());
        // Nor do they use up the code.
        assert!(devices.pairing());
    }

    /// A code that is not `code`.
    fn other_than(code: &str) -> &'static str {
        if code == "000000" {
            "111111"
        } else {
            "000000"
        }
    }

    const FINGERPRINT: [u8; 32] = [7; 32];
    /// Another server's key, as a computer sees it when someone sits between.
    const RELAYED: [u8; 32] = [9; 32];

    /// What the server gives a computer it adds: the device, its key, and
    /// the server's confirmation.
    type Added = (Device, String, Vec<u8>);

    /// The start of a computer's pairing exchange, with `code` typed: its
    /// session and the key it derived.
    fn start(devices: &Devices, code: &str) -> Result<(String, Vec<u8>), Refused> {
        let (side, message) = Spake2::<Ed25519Group>::start_a(
            &Password::new(code.as_bytes()),
            &Identity::new(CLIENT_SIDE),
            &Identity::new(SERVER_SIDE),
        );
        let (session, reply) = devices.start_exchange(&message)?;
        Ok((session, side.finish(&reply).unwrap()))
    }

    /// The end of the exchange of `session`, with the confirmation of `key`
    /// over the server key `seen` in the computer's TLS handshake.
    fn finish(
        devices: &Devices,
        session: &str,
        key: &[u8],
        seen: &[u8; 32],
    ) -> Result<Added, Refused> {
        let confirm = confirmation(key, CLIENT_CONFIRMS, seen);
        devices.finish_exchange(
            session,
            Some(&confirm),
            &FINGERPRINT,
            "Alex's PC",
            DeviceKind::Computer,
            Some("Windows"),
        )
    }

    /// A whole exchange. Returns the server's reply and the key the
    /// computer derived.
    fn exchange(
        devices: &Devices,
        code: &str,
        seen: &[u8; 32],
    ) -> Result<(Added, Vec<u8>), Refused> {
        let (session, key) = start(devices, code)?;
        Ok((finish(devices, &session, &key, seen)?, key))
    }

    #[test]
    fn a_computer_pairs_by_exchange_with_the_right_code() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing().digits;
        let ((device, key, confirm), derived) = exchange(&devices, &code, &FINGERPRINT).unwrap();
        assert_eq!(device.kind, DeviceKind::Computer);
        assert_eq!(devices.with_key(&key), Some(device.id));
        // The computer checks the server's side too.
        assert!(confirmation_matches(
            &derived,
            SERVER_CONFIRMS,
            &FINGERPRINT,
            &confirm
        ));
        assert!(!devices.pairing());
    }

    /// Whether `devices` still adds a phone with `secret`, and no computer.
    fn only_the_secret_works(devices: &Devices, code: &NewCode) {
        assert!(devices.pairing() && !devices.pairing_digits());
        assert_eq!(
            exchange(devices, &code.digits, &FINGERPRINT).unwrap_err(),
            Refused::WrongCode
        );
        assert!(devices.list().is_empty());
        pair(devices, &code.secret).unwrap();
    }

    #[test]
    fn a_wrong_code_in_an_exchange_uses_up_the_digits_only() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        let refused = exchange(&devices, other_than(&code.digits), &FINGERPRINT).unwrap_err();
        assert_eq!(refused, Refused::WrongCode);
        only_the_secret_works(&devices, &code);
    }

    #[test]
    fn an_exchange_relayed_through_another_key_adds_nothing() {
        // Someone between answers the computer with its own certificate and
        // passes the exchange on: the computer saw another key.
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        let refused = exchange(&devices, &code.digits, &RELAYED).unwrap_err();
        assert_eq!(refused, Refused::WrongCode);
        only_the_secret_works(&devices, &code);
    }

    #[test]
    fn a_finish_for_another_session_leaves_the_exchange_alone() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing().digits;
        let (session, key) = start(&devices, &code).unwrap();
        // Someone finishes a session that is not the one under way.
        let unrelated = finish(&devices, "not-the-session", &key, &FINGERPRINT);
        assert_eq!(unrelated.unwrap_err(), Refused::UnknownSession);
        // Nor does a second exchange push the first out.
        assert_eq!(start(&devices, &code).unwrap_err(), Refused::Busy);
        // The computer's own exchange still adds it.
        finish(&devices, &session, &key, &FINGERPRINT).unwrap();
    }

    #[test]
    fn an_exchange_left_unfinished_uses_up_the_digits_only() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        let (session, key) = start(&devices, &code.digits).unwrap();
        // Its time runs out.
        let mut state = devices.state();
        let live = state.code.as_mut().unwrap();
        live.exchange.as_mut().unwrap().deadline = Instant::now();
        drop(state);
        let late = finish(&devices, &session, &key, &FINGERPRINT);
        assert_eq!(late.unwrap_err(), Refused::WrongCode);
        only_the_secret_works(&devices, &code);
    }

    #[test]
    fn an_exchange_that_cannot_be_read_uses_up_the_digits_only() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        let (session, _) = start(&devices, &code.digits).unwrap();
        let unreadable = devices.finish_exchange(
            &session,
            None,
            &FINGERPRINT,
            "Alex's PC",
            DeviceKind::Computer,
            None,
        );
        assert_eq!(unreadable.unwrap_err(), Refused::BadExchange);
        only_the_secret_works(&devices, &code);
    }

    #[test]
    fn a_device_added_either_way_ends_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        // A phone: the digits go too.
        let code = devices.start_pairing();
        pair(&devices, &code.secret).unwrap();
        assert_eq!(
            start(&devices, &code.digits).unwrap_err(),
            Refused::WrongCode
        );
        // A computer: the secret goes too.
        let code = devices.start_pairing();
        exchange(&devices, &code.digits, &FINGERPRINT).unwrap();
        assert_eq!(
            pair(&devices, &code.secret).unwrap_err(),
            Refused::WrongCode
        );
        assert!(!devices.pairing());
    }

    #[test]
    fn a_confirmation_is_hmac_sha256_of_the_side_and_the_fingerprint() {
        // The worked example in docs/reference.md.
        let confirm = confirmation(&[1; 32], CLIENT_CONFIRMS, &[2; 32]);
        assert_eq!(
            crate::tls::hex(&confirm),
            "cf75f7f79c9e5c55c81fc069d40b6dc4138bab36b2c4f4c8460d86cf2a470cab"
        );
    }

    #[test]
    fn a_code_is_spent_only_when_its_device_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        // A home that cannot be written: a file is where its folder would be.
        let home = dir.path().join("home");
        std::fs::write(&home, "").unwrap();
        let devices = devices(&home);
        let code = devices.start_pairing();
        let refused = pair(&devices, &code.secret).unwrap_err();
        assert!(matches!(refused, Refused::NotSaved(_)));
        // Nothing changed: the server still shares, and the device tries again.
        assert!(devices.shares() && devices.pairing());
        std::fs::remove_file(&home).unwrap();
        pair(&devices, &code.secret).unwrap();
        assert!(devices.shares() && !devices.pairing());
    }

    #[test]
    fn a_code_that_ran_out_or_was_cancelled_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let devices = devices(dir.path());
        let code = devices.start_pairing();
        devices.state().code.as_mut().unwrap().expires = Instant::now();
        assert_eq!(
            pair(&devices, &code.secret).unwrap_err(),
            Refused::WrongCode
        );
        assert!(!devices.pairing());

        let code = devices.start_pairing();
        devices.cancel_pairing();
        assert_eq!(
            pair(&devices, &code.secret).unwrap_err(),
            Refused::WrongCode
        );
        // A device without a name is not asked for its code.
        let code = devices.start_pairing();
        let nameless = devices.pair(&code.secret, "  ", DeviceKind::Computer, None);
        assert_eq!(nameless.unwrap_err(), Refused::NoName);
        assert!(devices.pairing());
    }
}
