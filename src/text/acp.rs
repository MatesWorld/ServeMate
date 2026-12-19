//! A client of the Agent Client Protocol (ACP): JSON-RPC 2.0 over an agent
//! program's standard input and output, one message per line. Antigravity's
//! `agy acp` speaks it (see `antigravity.rs`).
//!
//! The client offers the agent nothing of this computer: no files and no
//! terminal. Every permission the agent asks for is refused, and any other
//! request of the agent's is answered as not offered.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout};
use tokio::sync::{mpsc, oneshot};

/// What Antigravity prints outside the protocol when it needs a sign-in in
/// a browser, which a server cannot give it.
const SIGN_IN_LINK: &str = "Open the following link to authenticate the ACP server: ";

/// Why a request got no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The agent answered with an error.
    Refused { message: String },
    /// The agent asked for a sign-in in a browser.
    SignInNeeded,
    /// The program stopped, or its output broke off.
    Stopped,
    /// No answer in time.
    TimedOut,
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, Failure>>>>>;
type Listeners = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Value>>>>;

/// A running agent program and the requests it has yet to answer.
pub struct Connection {
    child: Mutex<Child>,
    outgoing: mpsc::UnboundedSender<String>,
    next_id: AtomicU64,
    waiting: Waiting,
    /// Each session's updates go to its listener, if it has one.
    listeners: Listeners,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    stopped: AtomicBool,
    sign_in_needed: AtomicBool,
}

impl Connection {
    /// Talks to `child`, whose standard input and output are piped.
    pub fn start(mut child: Child) -> Self {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (outgoing, mut lines) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let waiting = Waiting::default();
        let listeners = Listeners::default();
        let state = Arc::new(State::default());
        tokio::spawn(read(
            stdout,
            outgoing.clone(),
            Arc::clone(&waiting),
            Arc::clone(&listeners),
            Arc::clone(&state),
        ));
        Self {
            child: Mutex::new(child),
            outgoing,
            next_id: AtomicU64::new(1),
            waiting,
            listeners,
            state,
        }
    }

    /// Whether the program still runs and needs no sign-in.
    pub fn alive(&self) -> bool {
        !self.state.stopped.load(Ordering::SeqCst)
            && !self.state.sign_in_needed.load(Ordering::SeqCst)
    }

    /// Stops the program; whatever waits for it fails.
    pub fn stop(&self) {
        let _ = self
            .child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .start_kill();
    }

    /// Stops the program and waits briefly for it to exit so an in-place
    /// update on Windows does not hit a locked executable.
    pub async fn stop_and_wait(&self) {
        self.stop();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            let exited = self
                .child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .try_wait()
                .ok()
                .flatten()
                .is_some();
            if exited {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Sends a request and waits for its result.
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        lock(&self.waiting).insert(id, sender);
        // Checked after the request waits: the reader marks the program
        // stopped before it fails every request still waiting.
        if let Some(failure) = self.failure() {
            lock(&self.waiting).remove(&id);
            return Err(failure);
        }
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if self.outgoing.send(format!("{message}\n")).is_err() {
            lock(&self.waiting).remove(&id);
            return Err(Failure::Stopped);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Failure::Stopped),
            Err(_) => {
                lock(&self.waiting).remove(&id);
                Err(Failure::TimedOut)
            }
        }
    }

    /// Sends a message that gets no answer.
    pub fn notify(&self, method: &str, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.outgoing.send(format!("{message}\n"));
    }

    /// The updates of `session` from now on: each `update` of its
    /// `session/update` notifications.
    pub fn listen(&self, session: &str) -> mpsc::UnboundedReceiver<Value> {
        let (sender, receiver) = mpsc::unbounded_channel();
        lock(&self.listeners).insert(session.to_string(), sender);
        receiver
    }

    pub fn forget(&self, session: &str) {
        lock(&self.listeners).remove(session);
    }

    fn failure(&self) -> Option<Failure> {
        if self.state.sign_in_needed.load(Ordering::SeqCst) {
            Some(Failure::SignInNeeded)
        } else if self.state.stopped.load(Ordering::SeqCst) {
            Some(Failure::Stopped)
        } else {
            None
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads the program's output to its end.
async fn read(
    stdout: ChildStdout,
    outgoing: mpsc::UnboundedSender<String>,
    waiting: Waiting,
    listeners: Listeners,
    state: Arc<State>,
) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            if line.trim_start().starts_with(SIGN_IN_LINK) {
                state.sign_in_needed.store(true, Ordering::SeqCst);
                fail_all(&waiting, Failure::SignInNeeded);
            }
            continue;
        };
        dispatch(&message, &outgoing, &waiting, &listeners);
    }
    state.stopped.store(true, Ordering::SeqCst);
    fail_all(&waiting, Failure::Stopped);
    lock(&listeners).clear();
}

fn fail_all(waiting: &Waiting, failure: Failure) {
    for (_, sender) in lock(waiting).drain() {
        let _ = sender.send(Err(failure.clone()));
    }
}

/// Acts on one message of the agent's: a result, a request of its own, or
/// a session's update.
fn dispatch(
    message: &Value,
    outgoing: &mpsc::UnboundedSender<String>,
    waiting: &Waiting,
    listeners: &Listeners,
) {
    let method = message.get("method").and_then(Value::as_str);
    match (method, message.get("id")) {
        (None, Some(id)) => {
            let Some(sender) = id.as_u64().and_then(|id| lock(waiting).remove(&id)) else {
                return;
            };
            let result = match message.get("error") {
                Some(error) => Err(Failure::Refused {
                    message: error_message(error),
                }),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = sender.send(result);
        }
        (Some(method), Some(id)) => {
            let reply = match answer(method, message.get("params")) {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(refusal) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": refusal },
                }),
            };
            let _ = outgoing.send(format!("{reply}\n"));
        }
        (Some("session/update"), None) => {
            let params = message.get("params");
            let session = params
                .and_then(|params| params.get("sessionId"))
                .and_then(Value::as_str);
            let update = params.and_then(|params| params.get("update"));
            if let (Some(session), Some(update)) = (session, update) {
                if let Some(listener) = lock(listeners).get(session) {
                    let _ = listener.send(update.clone());
                }
            }
        }
        _ => {}
    }
}

/// An error's message, with its details when it has any.
fn error_message(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("no reason given")
        .to_string();
    match error.get("data") {
        Some(Value::String(data)) if !data.is_empty() => format!("{message}: {data}"),
        Some(data @ Value::Object(_)) => format!("{message}: {data}"),
        _ => message,
    }
}

/// The client's answer to a request of the agent's.
fn answer(method: &str, params: Option<&Value>) -> Result<Value, String> {
    match method {
        "session/request_permission" => {
            let options = params
                .and_then(|params| params.get("options"))
                .and_then(Value::as_array);
            let refusal = ["reject_once", "reject_always"].iter().find_map(|kind| {
                options?
                    .iter()
                    .find(|option| option.get("kind").and_then(Value::as_str) == Some(kind))?
                    .get("optionId")
                    .cloned()
            });
            Ok(match refusal {
                Some(option) => json!({ "outcome": { "outcome": "selected", "optionId": option } }),
                None => json!({ "outcome": { "outcome": "cancelled" } }),
            })
        }
        other => Err(format!("{other} is not offered")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_permission_is_refused() {
        let params = json!({
            "sessionId": "s",
            "options": [
                { "optionId": "yes", "kind": "allow_once" },
                { "optionId": "always", "kind": "allow_always" },
                { "optionId": "no", "kind": "reject_once" },
            ],
        });
        let reply = answer("session/request_permission", Some(&params)).unwrap();
        assert_eq!(reply["outcome"]["optionId"], "no");
        // With nothing to refuse with, the request is cancelled.
        let params = json!({ "options": [{ "optionId": "yes", "kind": "allow_once" }] });
        let reply = answer("session/request_permission", Some(&params)).unwrap();
        assert_eq!(reply["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn files_and_terminals_are_not_offered() {
        assert!(answer("fs/read_text_file", None).is_err());
        assert!(answer("terminal/create", None).is_err());
    }

    #[test]
    fn a_session_update_goes_to_its_listener_only() {
        let (outgoing, _) = mpsc::unbounded_channel();
        let waiting = Waiting::default();
        let listeners = Listeners::default();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        lock(&listeners).insert("mine".into(), sender);
        let update = |session: &str| {
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": session, "update": { "sessionUpdate": "agent_message_chunk" } },
            })
        };
        dispatch(&update("other"), &outgoing, &waiting, &listeners);
        dispatch(&update("mine"), &outgoing, &waiting, &listeners);
        assert_eq!(
            receiver.try_recv().unwrap()["sessionUpdate"],
            "agent_message_chunk"
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn a_reply_ends_its_request() {
        let (outgoing, _) = mpsc::unbounded_channel();
        let waiting = Waiting::default();
        let listeners = Listeners::default();
        let (sender, mut receiver) = oneshot::channel();
        lock(&waiting).insert(7, sender);
        let refused = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "error": { "code": -32000, "message": "Authentication required" },
        });
        dispatch(&refused, &outgoing, &waiting, &listeners);
        assert_eq!(
            receiver.try_recv().unwrap(),
            Err(Failure::Refused {
                message: "Authentication required".into()
            })
        );
    }
}
