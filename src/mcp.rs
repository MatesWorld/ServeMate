//! ServeMate as an MCP server, so an agent can set it up for its user:
//! see what is ready, start a sign-in, download a speech model, add a
//! device.
//!
//! This is MCP's Streamable HTTP transport at `POST /mcp`, answering each
//! JSON-RPC request with one JSON reply. It is the owner's: an agent on
//! another computer sends the Server Key, and a device key is refused. The
//! tools change the same state the HTTP routes and the command line do; none
//! of them runs a model.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::server::Server;

/// The MCP versions this server speaks, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

pub async fn handle(
    State(server): State<Arc<Server>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    let local = crate::http::is_this_computer(peer, &headers);
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    // A message without an id is a notification: it gets no reply.
    let Some(id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => Ok(call(&server, local, &params).await),
        other => Err(json!({ "code": -32601, "message": format!("unknown method {other:?}") })),
    };
    let reply = match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    };
    Json(reply).into_response()
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    // The client's version when this server speaks it, else the newest here.
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|version| Some(**version) == asked)
        .unwrap_or(&PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "servemate", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Sets up a ServeMate for its user. Call get_status first. \
            A sign-in opens a page that the user must finish in a browser on the server's computer.",
    })
}

fn tools() -> Value {
    let no_input = json!({ "type": "object", "properties": {} });
    let model = |description: &str| {
        json!({
            "type": "object",
            "properties": { "model": { "type": "string", "description": description } },
            "required": ["model"],
        })
    };
    json!([
        {
            "name": "get_status",
            "description": "What the server can run now: each text provider with its account and models, \
                each model that runs on this computer and whether it is downloaded, and how devices connect.",
            "inputSchema": no_input,
        },
        {
            "name": "start_chatgpt_sign_in",
            "description": "Starts a ChatGPT sign-in and returns the page the user must open in a browser \
                on the server's computer. get_status shows ChatGPT as ready once they finish.",
            "inputSchema": no_input,
        },
        {
            "name": "sign_out_chatgpt",
            "description": "Signs the server out of ChatGPT.",
            "inputSchema": no_input,
        },
        {
            "name": "set_default_model",
            "description": "Sets the model a text provider uses when a request names none. \
                An empty model goes back to the provider's own default.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "enum": ["chatgpt", "claude_code", "antigravity"] },
                    "model": { "type": "string", "description": "A model id from get_status, or empty." },
                },
                "required": ["provider", "model"],
            },
        },
        {
            "name": "set_cleanup",
            "description": "Chooses what cleans up a dictation for the devices that use this server: \
                a text provider from get_status that is ready, and optionally one of its models. \
                An empty provider turns cleanup on the server off.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "description": "A text provider id from get_status, or empty." },
                    "model": { "type": "string", "description": "One of the provider's model ids, or empty for its default." },
                },
                "required": ["provider"],
            },
        },
        {
            "name": "download_model",
            "description": "Starts downloading a speech or text model to this computer. \
                get_status reports how far it is.",
            "inputSchema": model("A model id from get_status."),
        },
        {
            "name": "remove_model",
            "description": "Removes a downloaded model, or stops its download.",
            "inputSchema": model("A model id from get_status."),
        },
        {
            "name": "add_device",
            "description": "Makes a one-time code that adds another device to this server. The user types \
                the code into the app on that device within two minutes. While a code is live or a device \
                is added, the server answers the network; get_status lists the devices.",
            "inputSchema": no_input,
        },
        {
            "name": "disconnect_device",
            "description": "Disconnects a device: its key stops working at once.",
            "inputSchema": {
                "type": "object",
                "properties": { "device": { "type": "string", "description": "A device id from get_status." } },
                "required": ["device"],
            },
        },
    ])
}

/// Runs one tool. A tool's failure is a result the agent reads, not a
/// protocol error.
async fn call(server: &Arc<Server>, local: bool, params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("{key} is missing"))
    };
    let outcome: Result<Value, String> = match name {
        "get_status" => Ok(status(server).await),
        "start_chatgpt_sign_in" | "sign_out_chatgpt" if !local => {
            Err("sign-ins are changed on the server's own computer".into())
        }
        "start_chatgpt_sign_in" => server
            .sign_in_chatgpt()
            .await
            .map(|url| json!({ "open_in_browser": url }))
            .map_err(|error| error.message),
        "sign_out_chatgpt" => server
            .text
            .chatgpt
            .sign_out()
            .await
            .map(|()| json!({ "signed_out": true }))
            .map_err(|error| error.message),
        "set_default_model" => match (text("provider"), text("model")) {
            (Ok(provider), Ok(model)) => {
                let model = Some(model).filter(|model| !model.trim().is_empty());
                match provider.as_str() {
                    "chatgpt" => server
                        .settings
                        .update(|config| config.chatgpt_model = model),
                    "claude_code" => server.settings.update(|config| config.claude_model = model),
                    "antigravity" => server
                        .settings
                        .update(|config| config.antigravity_model = model),
                    other => Err(anyhow::anyhow!("no text provider is named {other:?}")),
                }
                .map(|_| json!({ "saved": true }))
                .map_err(|error| format!("{error:#}"))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        "set_cleanup" => text("provider").and_then(|provider| {
            let chosen = |value: String| Some(value).filter(|value| !value.trim().is_empty());
            let model = text("model").ok().and_then(chosen);
            server
                .settings
                .update(|config| {
                    config.cleanup = chosen(provider)
                        .map(|provider| crate::config::CleanupChoice { provider, model })
                })
                .map(|_| json!({ "saved": true }))
                .map_err(|error| format!("{error:#}"))
        }),
        "download_model" => text("model").and_then(|model| {
            server
                .library
                .start_download(&model)
                .map(|()| json!({ "started": true }))
                .map_err(|error| error.message)
        }),
        "remove_model" => match text("model") {
            Ok(model) => server
                .remove_model(&model)
                .await
                .map(|()| json!({ "removed": true }))
                .map_err(|error| error.message),
            Err(error) => Err(error),
        },
        "add_device" => match server.tls() {
            Ok(tls) => {
                let pairing = server.start_pairing(&tls.fingerprint);
                Ok(json!({
                    "code": pairing.code,
                    "link": pairing.link,
                    "expires_in_seconds": pairing.expires_in,
                }))
            }
            Err(error) => Err(format!("{error:#}")),
        },
        "disconnect_device" => {
            text("device").and_then(|device| match server.devices.remove(&device) {
                Ok(true) => Ok(json!({ "disconnected": true })),
                Ok(false) => Err(format!("no device has the id {device:?}")),
                Err(error) => Err(format!("{error:#}")),
            })
        }
        other => Err(format!("no tool is named {other:?}")),
    };
    // A tool may have changed what the clients that follow the status show.
    if name != "get_status" {
        server.ask_providers().await;
        server.changes.tell();
    }
    match outcome {
        Ok(value) => json!({
            "content": [{ "type": "text", "text": value.to_string() }],
            "isError": false,
        }),
        Err(message) => json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true,
        }),
    }
}

async fn status(server: &Arc<Server>) -> Value {
    let config = server.settings.get();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "text_providers": server.ask_providers().await,
        "models": server.library.statuses(),
        "speech_model": config.speech_model,
        "cleanup": config.cleanup,
        "devices": server.devices.list(),
        "connect": {
            "port": server.port(),
            "on_network": server.on_network(),
            "this_computer": format!("http://127.0.0.1:{}", server.port()),
            "key": "Run `servemate key` on the server's computer to show the Server Key.",
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Home, Settings};

    async fn ask(server: &Arc<Server>, peer: &str, message: Value) -> Value {
        let response = handle(
            State(Arc::clone(server)),
            ConnectInfo(peer.parse().unwrap()),
            [(axum::http::header::HOST, "127.0.0.1:47800".parse().unwrap())]
                .into_iter()
                .collect(),
            Json(message),
        )
        .await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    fn call_tool(name: &str, arguments: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": arguments } })
    }

    #[tokio::test]
    async fn an_agent_can_look_and_then_change_what_it_saw() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        let local = "127.0.0.1:5000";

        let hello = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                            "params": { "protocolVersion": "2025-03-26" } });
        let reply = ask(&server, local, hello).await;
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        // A notification gets no reply.
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert_eq!(ask(&server, local, note).await, Value::Null);

        let reply = ask(&server, local, call_tool("get_status", json!({}))).await;
        let status: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(status["connect"]["on_network"], false);
        let changes = server.changes.follow();
        let again = ask(&server, local, call_tool("get_status", json!({}))).await;
        assert_eq!(again, reply);
        assert!(!changes.has_changed().unwrap());
        assert_eq!(
            server
                .text
                .status_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        assert_eq!(
            status["models"].as_array().unwrap().len(),
            crate::models::catalogue().offered().count()
        );

        let reply = ask(&server, local, call_tool("add_device", json!({}))).await;
        assert_eq!(reply["result"]["isError"], false);
        assert!(server.devices.pairing());

        let model = call_tool(
            "set_default_model",
            json!({ "provider": "claude_code", "model": "sonnet" }),
        );
        ask(&server, local, model).await;
        assert_eq!(
            server.settings.get().claude_model.as_deref(),
            Some("sonnet")
        );
    }

    #[tokio::test]
    async fn a_tool_that_cannot_run_says_why_as_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Arc::new(Settings::open(Home::at(dir.path())).unwrap()));
        // Another device may look, but not change a sign-in.
        let remote = "192.168.1.20:5000";
        let reply = ask(&server, remote, call_tool("sign_out_chatgpt", json!({}))).await;
        assert_eq!(reply["result"]["isError"], true);
        let reply = ask(&server, remote, call_tool("nobody", json!({}))).await;
        assert_eq!(reply["result"]["isError"], true);
        let unknown = json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" });
        assert_eq!(ask(&server, remote, unknown).await["error"]["code"], -32601);
    }
}
