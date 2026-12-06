//! `skybox-mcp` — agent-side MCP shim. No credential, no policy, no egress.
//!
//! OpenCode starts this process when the *server* starts, which may be before
//! any `skybox` session exists. It therefore answers `initialize`, `ping`,
//! `tools/list`, `resources/list` and `prompts/list` itself from the capability
//! manifest, and connects to the bridge lazily on `tools/call`.
//!
//! If no bridge is listening it still advertises the capability manifest and
//! returns a clean tool error when called. The bridge validates every call;
//! this process only routes.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use skybox_policy::mountinfo::DEFAULT_MOUNTINFO;
use skybox_policy::{live_exports, read_mountinfo, DEFAULT_PROJECTS_ROOT};
use skybox_proto::{
    error, parse_frame, read_frame, result, tool_failure, write_frame, DEFAULT_PROTOCOL,
    SUPPORTED_PROTOCOLS,
};
use skybox_types::{limits, CAPABILITIES};

// The product version is inherited from the workspace Cargo.toml (D17).
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_BRIDGES: &str = "/var/lib/opencode-agent/coding/.bridges";
const EXPORTS_URI: &str = "skybox://exports";
const RESOURCE_MIME: &str = "application/json";
const SOCKET_SUFFIX: &[u8] = b".sock";
const MAX_RESPONSE: usize = 1_048_576;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_secs(600);

const NO_BRIDGE: &str =
    "no skybox bridge for this session — run `skybox` from the project checkout to expose it";
const NO_RUNNING_BRIDGE: &str =
    "no running skybox bridge for this session — run `skybox` from the project checkout";
const NOT_EXPORTED: &str =
    "this repository is not a live skybox export; run `skybox` from the project checkout";

/// A tool-level failure shown to the model. Transport failures are
/// [`RpcFailure::Unavailable`] instead, so another bridge can be tried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolError(String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

/// The one thing the handler needs from the bridge. Tests substitute a fake.
pub trait BridgeClient {
    fn call(&self, name: &str, arguments: &Value) -> Result<Value, ToolError>;
}

enum RpcFailure {
    /// The socket could not be reached or answered; try the next one.
    Unavailable(String),
    /// The bridge answered, but not with a usable result.
    Tool(String),
}

/// Read-only view of the live exports under the coding root.
///
/// The shim reads the same kernel mount table as `skybox list`; it never asks a
/// bridge and never writes anything. `main` uses the system paths and tests
/// point it at fixtures.
pub struct ExportSource {
    projects_root: PathBuf,
    mountinfo: PathBuf,
}

impl ExportSource {
    pub fn system() -> Self {
        Self {
            projects_root: PathBuf::from(DEFAULT_PROJECTS_ROOT),
            mountinfo: PathBuf::from(DEFAULT_MOUNTINFO),
        }
    }

    #[cfg(test)]
    fn new(projects_root: impl Into<PathBuf>, mountinfo: impl Into<PathBuf>) -> Self {
        Self {
            projects_root: projects_root.into(),
            mountinfo: mountinfo.into(),
        }
    }

    fn payload(&self) -> Result<Value, String> {
        let mounts = read_mountinfo(&self.mountinfo)
            .map_err(|err| format!("could not read the mount table: {err}"))?;
        let exports: Vec<Value> = live_exports(&mounts, &self.projects_root)
            .iter()
            .map(|export| {
                let name = export
                    .mountpoint
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| export.mountpoint.display().to_string());
                json!({
                    "name": name,
                    "path": export.mountpoint.display().to_string(),
                    "source": export.source.as_ref().map(|source| source.display().to_string()),
                })
            })
            .collect();
        Ok(json!({"exports": exports}))
    }
}

fn exports_resource() -> Value {
    json!({
        "uri": EXPORTS_URI,
        "name": "exports",
        "title": "Live skybox exports",
        "description": "Read-only list of the live skybox exports: project name, agent-side path, and host source when it can be resolved. Worktrees under coding/worktrees/ are not exports.",
        "mimeType": RESOURCE_MIME,
    })
}

/// Bridges are discovered under `.bridges/<uid>/*.sock`, lazily, on every call.
pub struct SocketBridgeClient {
    root: PathBuf,
    max_response: usize,
    connect_timeout: Duration,
    read_timeout: Duration,
}

impl SocketBridgeClient {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_response: MAX_RESPONSE,
            connect_timeout: CONNECT_TIMEOUT,
            read_timeout: READ_TIMEOUT,
        }
    }

    pub fn from_env() -> Self {
        let root = std::env::var_os("SKYBOX_BRIDGES")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_BRIDGES));
        Self::new(root)
    }

    /// Testing hook for the response cap; the default is [`MAX_RESPONSE`].
    pub fn with_response_cap(mut self, max_response: usize) -> Self {
        self.max_response = max_response;
        self
    }

    /// Testing hook for the receive timeout; the default is 600 seconds.
    pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self
    }

    fn rpc(&self, path: &Path, name: &str, arguments: &Value) -> Result<Value, RpcFailure> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        });
        let mut payload = serde_json::to_vec(&request)
            .map_err(|err| RpcFailure::Tool(format!("could not encode the request: {err}")))?;
        payload.push(b'\n');

        let mut stream = connect_unix(path, self.connect_timeout)
            .map_err(|err| RpcFailure::Unavailable(failure_reason(&err)))?;
        stream
            .set_read_timeout(Some(self.read_timeout))
            .map_err(|err| RpcFailure::Unavailable(failure_reason(&err)))?;
        stream
            .set_write_timeout(Some(self.read_timeout))
            .map_err(|err| RpcFailure::Unavailable(failure_reason(&err)))?;
        stream
            .write_all(&payload)
            .map_err(|err| RpcFailure::Unavailable(failure_reason(&err)))?;

        let mut reader = BufReader::new(&stream);
        let frame = read_frame(&mut reader, self.max_response)
            .map_err(|err| RpcFailure::Unavailable(failure_reason(&err)))?;
        let Some(frame) = frame else {
            return Err(RpcFailure::Unavailable(
                "bridge closed the connection".to_owned(),
            ));
        };
        if frame.len() > self.max_response {
            return Err(RpcFailure::Tool(
                "skybox bridge response is too large".to_owned(),
            ));
        }
        if frame.is_empty() {
            return Err(RpcFailure::Unavailable(
                "bridge closed the connection".to_owned(),
            ));
        }
        let text = String::from_utf8_lossy(&frame);
        let response: Value = serde_json::from_str(&text)
            .map_err(|_| RpcFailure::Tool("skybox bridge sent invalid JSON".to_owned()))?;
        if !response.is_object() {
            return Err(RpcFailure::Tool(
                "skybox bridge sent an invalid response".to_owned(),
            ));
        }
        Ok(response)
    }
}

impl BridgeClient for SocketBridgeClient {
    fn call(&self, name: &str, arguments: &Value) -> Result<Value, ToolError> {
        let paths = bridge_sockets(&self.root);
        if paths.is_empty() {
            return Err(ToolError::new(NO_BRIDGE));
        }

        let mut not_exported: Vec<String> = Vec::new();
        let mut unavailable: Vec<String> = Vec::new();
        for path in paths {
            let response = match self.rpc(&path, name, arguments) {
                Ok(response) => response,
                Err(RpcFailure::Unavailable(reason)) => {
                    let directory = path
                        .parent()
                        .map(|parent| parent.display().to_string())
                        .unwrap_or_default();
                    unavailable.push(format!("{directory}: {reason}"));
                    continue;
                }
                Err(RpcFailure::Tool(message)) => return Err(ToolError::new(message)),
            };

            if let Some(bridge_error) = response.get("error") {
                if bridge_error.is_object() {
                    if is_not_exported(bridge_error) {
                        not_exported.push(python_str(bridge_error.get("message")));
                        continue;
                    }
                    let message = bridge_error
                        .get("message")
                        .map(|value| python_str(Some(value)))
                        .unwrap_or_else(|| "skybox bridge error".to_owned());
                    return Err(ToolError::new(message));
                }
            }

            let Some(tool_result) = response.get("result").filter(|value| value.is_object()) else {
                return Err(ToolError::new("skybox bridge returned no result"));
            };
            if tool_result.get("isError").is_some_and(truthy) {
                let text = content_text(tool_result);
                return Err(ToolError::new(if text.is_empty() {
                    "skybox bridge failed".to_owned()
                } else {
                    text
                }));
            }
            return Ok(tool_result.clone());
        }

        if !unavailable.is_empty() && not_exported.is_empty() {
            Err(ToolError::new(NO_RUNNING_BRIDGE))
        } else {
            Err(ToolError::new(not_exported_message(&not_exported)))
        }
    }
}

/// Keep the generic guidance for an ordinary refusal, but surface a bridge's
/// worktree hint: it names the exported checkout the caller must pass instead.
fn not_exported_message(messages: &[String]) -> String {
    messages
        .iter()
        .filter(|message| message.contains("git worktree"))
        .max_by_key(|message| message.len())
        .cloned()
        .unwrap_or_else(|| NOT_EXPORTED.to_owned())
}

fn bridge_sockets(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let Ok(children) = fs::read_dir(entry.path()) else {
                continue;
            };
            for child in children.flatten() {
                if is_bridge_socket_name(&child.file_name()) && is_socket(&child.path()) {
                    paths.push(child.path());
                }
            }
        } else if is_bridge_socket_name(&entry.file_name()) && is_socket(&entry.path()) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    paths
}

fn is_bridge_socket_name(name: &OsStr) -> bool {
    name.as_bytes().ends_with(SOCKET_SUFFIX)
}

fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_socket())
        .unwrap_or(false)
}

/// Connect with a timeout. `std` has no `connect_timeout` for Unix sockets, so
/// perform the blocking connect on a worker thread and bound the wait here.
/// A worker that loses the race exits as soon as its connect returns.
fn connect_unix(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let (sender, receiver) = mpsc::channel();
    let path = path.to_owned();
    thread::Builder::new()
        .name("skybox-bridge-connect".to_owned())
        .spawn(move || {
            let _ = sender.send(UnixStream::connect(path));
        })?;

    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(
            "bridge connect worker exited without a result",
        )),
    }
}

fn failure_reason(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "timed out".to_owned(),
        _ => err.to_string(),
    }
}

fn is_not_exported(bridge_error: &Value) -> bool {
    bridge_error
        .get("data")
        .filter(|data| data.is_object())
        .and_then(|data| data.get("skybox"))
        .and_then(Value::as_str)
        == Some("not-exported")
}

fn python_str(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => other.to_string(),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(true),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn content_text(tool_result: &Value) -> String {
    let Some(content) = tool_result.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    let parts: Vec<&str> = content
        .iter()
        .filter_map(|item| {
            let item = item.as_object()?;
            if item.get("type").and_then(Value::as_str) != Some("text") {
                return None;
            }
            item.get("text").and_then(Value::as_str)
        })
        .collect();
    parts.join("\n")
}

/// Answer one JSON-RPC message. `None` means "notification: no response".
pub fn handle_request(request: &Value, client: &dyn BridgeClient) -> Option<Value> {
    handle_request_with(request, client, &ExportSource::system())
}

fn handle_request_with(
    request: &Value,
    client: &dyn BridgeClient,
    exports: &ExportSource,
) -> Option<Value> {
    let Value::Object(request) = request else {
        return Some(error(None, -32600, "invalid request", None));
    };
    let id = request.get("id")?;
    let method = request.get("method");

    match method.and_then(Value::as_str) {
        Some("initialize") => {
            let requested = request
                .get("params")
                .and_then(Value::as_object)
                .and_then(|params| params.get("protocolVersion"))
                .and_then(Value::as_str);
            let version = requested
                .filter(|value| SUPPORTED_PROTOCOLS.contains(value))
                .unwrap_or(DEFAULT_PROTOCOL);
            Some(result(
                Some(id),
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "resources": {"listChanged": false},
                    },
                    "serverInfo": {"name": "skybox", "version": SERVER_VERSION},
                    "instructions": skybox_types::INSTRUCTIONS,
                }),
            ))
        }
        Some("ping") => Some(result(Some(id), json!({}))),
        Some("tools/list") => {
            let tools: Vec<Value> = CAPABILITIES
                .iter()
                .map(|capability| capability.tool_json())
                .collect();
            Some(result(Some(id), json!({"tools": tools})))
        }
        Some("tools/call") => {
            let Some(params) = request.get("params").and_then(Value::as_object) else {
                return Some(error(Some(id), -32602, "params must be an object", None));
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error(Some(id), -32602, "unknown tool", None));
            };
            if skybox_types::find(name).is_none() {
                return Some(error(Some(id), -32602, "unknown tool", None));
            }
            let Some(arguments) = params.get("arguments").filter(|value| value.is_object()) else {
                return Some(error(Some(id), -32602, "arguments must be an object", None));
            };
            match client.call(name, arguments) {
                Ok(tool_result) if tool_result.is_object() => Some(result(Some(id), tool_result)),
                Ok(_) => Some(tool_failure(
                    Some(id),
                    "skybox bridge returned an invalid result",
                )),
                Err(err) => Some(tool_failure(Some(id), err.message())),
            }
        }
        Some("resources/list") => {
            Some(result(Some(id), json!({"resources": [exports_resource()]})))
        }
        Some("resources/read") => {
            let uri = request
                .get("params")
                .and_then(Value::as_object)
                .and_then(|params| params.get("uri"))
                .and_then(Value::as_str);
            if uri != Some(EXPORTS_URI) {
                return Some(error(Some(id), -32602, "unknown resource", None));
            }
            match exports.payload() {
                Ok(payload) => Some(result(
                    Some(id),
                    json!({
                        "contents": [{
                            "uri": EXPORTS_URI,
                            "mimeType": RESOURCE_MIME,
                            "text": payload.to_string(),
                        }]
                    }),
                )),
                Err(message) => Some(error(Some(id), -32603, &message, None)),
            }
        }
        Some("prompts/list") => Some(result(Some(id), json!({"prompts": []}))),
        Some("notifications/initialized") => None,
        _ => {
            let label = match method {
                Some(Value::String(value)) => format!("'{value}'"),
                Some(value) => value.to_string(),
                None => "None".to_owned(),
            };
            Some(error(
                Some(id),
                -32601,
                &format!("method not found: {label}"),
                None,
            ))
        }
    }
}

/// Answer one parsed line: a single request or a JSON-RPC batch.
pub fn handle_message(message: Value, client: &dyn BridgeClient) -> Option<Value> {
    handle_message_with(message, client, &ExportSource::system())
}

fn handle_message_with(
    message: Value,
    client: &dyn BridgeClient,
    exports: &ExportSource,
) -> Option<Value> {
    match message {
        Value::Array(items) => {
            let responses: Vec<Value> = items
                .iter()
                .filter_map(|item| handle_request_with(item, client, exports))
                .collect();
            if responses.is_empty() {
                None
            } else {
                Some(Value::Array(responses))
            }
        }
        single => handle_request_with(&single, client, exports),
    }
}

fn main() -> std::process::ExitCode {
    let client = SocketBridgeClient::from_env();
    let stdin = io::stdin();
    let stdout = io::stdout();
    match serve(stdin.lock(), stdout.lock(), &client) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("skybox-mcp: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn serve<R: BufRead, W: Write>(input: R, output: W, client: &dyn BridgeClient) -> io::Result<()> {
    serve_with_limit(input, output, client, limits::MAX_REQUEST)
}

/// The stdio loop, with an injectable frame cap for tests.
fn serve_with_limit<R: BufRead, W: Write>(
    mut input: R,
    mut output: W,
    client: &dyn BridgeClient,
    max_frame: usize,
) -> io::Result<()> {
    while let Some(frame) = read_frame(&mut input, max_frame)? {
        if frame.len() > max_frame {
            // `read_frame` stopped at the cap; discard the rest of the line so
            // the next request stays in sync.
            drain_line(&mut input)?;
            if !write_response(&mut output, &error(None, -32700, "request too large", None))? {
                return Ok(());
            }
            continue;
        }
        if frame.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        let request = match parse_frame(&frame) {
            Ok(request) => request,
            Err(_) => {
                if !write_response(&mut output, &error(None, -32700, "parse error", None))? {
                    return Ok(());
                }
                continue;
            }
        };
        if let Some(response) = handle_message(request, client) {
            if !write_response(&mut output, &response)? {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Consume bytes up to and including the next newline without buffering more
/// than the reader's internal buffer.
fn drain_line<R: BufRead>(input: &mut R) -> io::Result<()> {
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
            input.consume(position + 1);
            return Ok(());
        }
        let length = available.len();
        input.consume(length);
    }
}

/// Write one frame. `false` means the reader went away (broken pipe), which is
/// a normal end for a stdio server.
fn write_response<W: Write>(output: &mut W, response: &Value) -> io::Result<bool> {
    match write_frame(output, response) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    struct FakeClient {
        response: Result<Value, ToolError>,
        seen: RefCell<Option<(String, Value)>>,
    }

    impl FakeClient {
        fn ok(response: Value) -> Self {
            Self {
                response: Ok(response),
                seen: RefCell::new(None),
            }
        }

        fn err(message: &str) -> Self {
            Self {
                response: Err(ToolError::new(message)),
                seen: RefCell::new(None),
            }
        }

        fn seen(&self) -> Option<Value> {
            self.seen
                .borrow()
                .as_ref()
                .map(|(_name, arguments)| arguments.clone())
        }

        fn seen_call(&self) -> Option<(String, Value)> {
            self.seen.borrow().clone()
        }
    }

    impl BridgeClient for FakeClient {
        fn call(&self, name: &str, arguments: &Value) -> Result<Value, ToolError> {
            *self.seen.borrow_mut() = Some((name.to_owned(), arguments.clone()));
            self.response.clone()
        }
    }

    fn tools_call(id: i64, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": "open_pr", "arguments": arguments},
        })
    }

    #[test]
    fn initialize_echoes_a_supported_protocol() {
        let client = FakeClient::err("initialize must not call the bridge");
        let response = handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25"},
            }),
            &client,
        )
        .unwrap();

        assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(
            response["result"]["capabilities"],
            json!({
                "tools": {"listChanged": false},
                "resources": {"listChanged": false},
            })
        );
        assert_eq!(
            response["result"]["serverInfo"],
            json!({"name": "skybox", "version": env!("CARGO_PKG_VERSION")})
        );
        assert_eq!(
            response["result"]["instructions"],
            skybox_types::INSTRUCTIONS
        );
        assert!(client.seen().is_none());
    }

    #[test]
    fn initialize_falls_back_to_the_default_protocol() {
        for params in [
            json!({}),
            json!({"protocolVersion": "1999-01-01"}),
            json!({"protocolVersion": 5}),
            json!(null),
        ] {
            let response = handle_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": params,
                }),
                &FakeClient::err("unused"),
            )
            .unwrap();
            assert_eq!(response["result"]["protocolVersion"], DEFAULT_PROTOCOL);
        }
    }

    #[test]
    fn initialize_and_tools_list_work_with_no_bridge_at_all() {
        let root = tempfile::tempdir().unwrap();
        let client = SocketBridgeClient::new(root.path());

        let response = handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25"},
            }),
            &client,
        )
        .unwrap();
        assert_eq!(response["result"]["protocolVersion"], "2025-11-25");

        let response = handle_request(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &client,
        )
        .unwrap();
        assert_eq!(response["result"]["tools"][0]["name"], "open_pr");

        let response = handle_request(&tools_call(3, json!({"repo": "/x"})), &client).unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(response["result"]["content"][0]["text"], NO_BRIDGE);
    }

    #[test]
    fn tools_list_works_without_a_bridge() {
        let response = handle_request(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &FakeClient::err("tools/list must not call the bridge"),
        )
        .unwrap();
        let expected: Vec<Value> = skybox_types::CAPABILITIES
            .iter()
            .map(|capability| capability.tool_json())
            .collect();
        assert_eq!(response["result"]["tools"], json!(expected));
    }

    #[test]
    fn every_manifest_tool_name_is_forwarded() {
        for name in ["edit_pr", "list_issues", "get_issue", "create_issue"] {
            let client = FakeClient::ok(json!({
                "content": [{"type": "text", "text": "ok"}],
                "isError": false,
            }));
            let response = handle_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {"name": name, "arguments": {"repo": "/x"}},
                }),
                &client,
            )
            .unwrap();
            assert_eq!(response["result"]["isError"], false, "{name}");
            assert_eq!(client.seen_call().unwrap().0, name);
            assert_eq!(client.seen().unwrap(), json!({"repo": "/x"}));
        }
    }

    #[test]
    fn ping_resources_and_prompts_are_local() {
        let client = FakeClient::err("unused");
        assert_eq!(
            handle_request(
                &json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
                &client
            )
            .unwrap()["result"],
            json!({})
        );
        assert_eq!(
            handle_request(
                &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
                &client
            )
            .unwrap()["result"]["resources"][0]["uri"],
            EXPORTS_URI
        );
        assert_eq!(
            handle_request(
                &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
                &client
            )
            .unwrap()["result"]["resources"][0]["mimeType"],
            RESOURCE_MIME
        );
        assert_eq!(
            handle_request(
                &json!({"jsonrpc": "2.0", "id": 3, "method": "prompts/list"}),
                &client
            )
            .unwrap()["result"],
            json!({"prompts": []})
        );
    }

    fn export_fixture() -> (tempfile::TempDir, ExportSource, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let home = base.join("home");
        let coding = base.join("coding");
        let project = home.join("project");
        let target = coding.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&target).unwrap();
        let mountinfo = base.join("mountinfo");
        fs::write(
            &mountinfo,
            format!(
                "1 0 0:1 {home} {home} rw - btrfs /dev/x rw\n\
                 2 1 0:1 {project} {target} rw,idmapped - btrfs /dev/x rw\n",
                home = home.display(),
                project = project.display(),
                target = target.display(),
            ),
        )
        .unwrap();
        (temp, ExportSource::new(&coding, &mountinfo), target)
    }

    #[test]
    fn exports_resource_lists_live_exports() {
        let (_temp, source, target) = export_fixture();
        let client = FakeClient::err("resources/read must not call the bridge");
        let response = handle_request_with(
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "resources/read",
                "params": {"uri": EXPORTS_URI},
            }),
            &client,
            &source,
        )
        .unwrap();

        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["contents"][0]["uri"], EXPORTS_URI);
        assert_eq!(response["result"]["contents"][0]["mimeType"], RESOURCE_MIME);
        let text = response["result"]["contents"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["exports"][0]["name"], "project");
        assert_eq!(payload["exports"][0]["path"], target.display().to_string());
        assert!(payload["exports"][0]["source"]
            .as_str()
            .unwrap()
            .ends_with("project"));
        assert!(client.seen().is_none());
    }

    #[test]
    fn exports_resource_is_empty_without_live_exports() {
        let temp = tempfile::tempdir().unwrap();
        let mountinfo = temp.path().join("mountinfo");
        fs::write(&mountinfo, "").unwrap();
        let source = ExportSource::new(temp.path().join("coding"), &mountinfo);
        let response = handle_request_with(
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "resources/read",
                "params": {"uri": EXPORTS_URI},
            }),
            &FakeClient::err("unused"),
            &source,
        )
        .unwrap();
        let text = response["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap()["exports"],
            json!([])
        );
    }

    #[test]
    fn reading_an_unknown_resource_is_invalid_params() {
        let response = handle_request_with(
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "resources/read",
                "params": {"uri": "skybox://other"},
            }),
            &FakeClient::err("unused"),
            &ExportSource::system(),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "unknown resource");

        let response = handle_request_with(
            &json!({"jsonrpc": "2.0", "id": 11, "method": "resources/read"}),
            &FakeClient::err("unused"),
            &ExportSource::system(),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
    }

    #[test]
    fn tool_call_passes_the_bridge_result_through() {
        let bridge_result = json!({
            "content": [{"type": "text", "text": "{\"url\":\"https://github.com/o/r/pull/1\"}"}],
            "isError": false,
        });
        let client = FakeClient::ok(bridge_result.clone());
        let response = handle_request(&tools_call(3, json!({"repo": "/x"})), &client).unwrap();

        assert_eq!(response["result"], bridge_result);
        assert_eq!(client.seen().unwrap(), json!({"repo": "/x"}));
    }

    #[test]
    fn tool_error_is_a_result_not_a_transport_error() {
        let response = handle_request(&tools_call(4, json!({})), &FakeClient::err("nope")).unwrap();

        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(response["result"]["content"][0]["text"], "nope");
    }

    #[test]
    fn non_object_bridge_result_is_a_tool_error() {
        let response =
            handle_request(&tools_call(9, json!({})), &FakeClient::ok(json!("nope"))).unwrap();

        assert_eq!(response["result"]["isError"], true);
        assert_eq!(
            response["result"]["content"][0]["text"],
            "skybox bridge returned an invalid result"
        );
    }

    #[test]
    fn unknown_tool_is_invalid_params() {
        let response = handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "gh_api", "arguments": {}},
            }),
            &FakeClient::err("unused"),
        )
        .unwrap();

        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "unknown tool");
    }

    #[test]
    fn params_and_arguments_must_be_objects() {
        let response = handle_request(
            &json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": 5}),
            &FakeClient::err("unused"),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "params must be an object");

        let response = handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": 5},
            }),
            &FakeClient::err("unused"),
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "arguments must be an object");
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let response = handle_request(
            &json!({"jsonrpc": "2.0", "id": 8, "method": "tools/execute"}),
            &FakeClient::err("unused"),
        )
        .unwrap();

        assert_eq!(response["error"]["code"], -32601);
        assert_eq!(
            response["error"]["message"],
            "method not found: 'tools/execute'"
        );
    }

    #[test]
    fn notifications_have_no_response() {
        let client = FakeClient::err("unused");
        assert!(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": {}},
            }),
            &client
        )
        .is_none());
        assert!(handle_request(
            &json!({"jsonrpc": "2.0", "id": 7, "method": "notifications/initialized"}),
            &client
        )
        .is_none());
    }

    #[test]
    fn an_explicit_null_id_still_gets_a_response() {
        let response = handle_request(
            &json!({"jsonrpc": "2.0", "id": null, "method": "ping"}),
            &FakeClient::err("unused"),
        )
        .unwrap();

        assert!(response["id"].is_null());
        assert_eq!(response["result"], json!({}));
    }

    #[test]
    fn non_object_requests_are_invalid() {
        for request in [json!(5), json!(["ping"]), json!(null), json!("initialize")] {
            let response = handle_request(&request, &FakeClient::err("unused")).unwrap();
            assert_eq!(response["error"]["code"], -32600);
            assert_eq!(response["error"]["message"], "invalid request");
            assert!(response["id"].is_null());
        }
    }

    #[test]
    fn batch_responses_keep_only_answered_requests() {
        let client = FakeClient::err("unused");
        let response = handle_message(
            json!([
                {"jsonrpc": "2.0", "id": 1, "method": "ping"},
                {"jsonrpc": "2.0", "method": "notifications/initialized"},
                {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            ]),
            &client,
        )
        .unwrap();

        let responses = response.as_array().unwrap();
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(responses[0]["result"], json!({}));
        assert_eq!(responses[1]["id"], 2);
        assert_eq!(responses[1]["result"]["tools"][0]["name"], "open_pr");
    }

    #[test]
    fn an_empty_batch_produces_no_response() {
        assert!(handle_message(json!([]), &FakeClient::err("unused")).is_none());
    }

    fn run_serve(input: &[u8], client: &dyn BridgeClient, limit: usize) -> Vec<Value> {
        let mut output = Vec::new();
        serve_with_limit(Cursor::new(input.to_vec()), &mut output, client, limit).unwrap();
        output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    #[test]
    fn serve_ignores_blank_lines_and_reports_parse_errors() {
        let input = b"\n   \n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\nnot json\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        let responses = run_serve(input, &FakeClient::err("unused"), limits::MAX_REQUEST);

        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["result"], json!({}));
        assert_eq!(responses[1]["error"]["code"], -32700);
        assert_eq!(responses[1]["error"]["message"], "parse error");
    }

    #[test]
    fn oversize_requests_fail_and_keep_the_stream_in_sync() {
        let input = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"padding\":\"{}\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}}\n",
            "x".repeat(128)
        );
        let responses = run_serve(input.as_bytes(), &FakeClient::err("unused"), 48);

        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[0]["error"]["message"], "request too large");
        assert_eq!(responses[1]["id"], 2);
        assert_eq!(responses[1]["result"], json!({}));
    }

    fn user_dir(root: &Path) -> PathBuf {
        let path = root.join("1000");
        fs::create_dir_all(&path).unwrap();
        path
    }

    /// Serve exactly one connection. The handler receives the parsed request
    /// line and returns the raw bytes to write back (including any newline).
    fn start_raw_bridge<F>(root: &Path, name: &str, handler: F) -> JoinHandle<()>
    where
        F: FnOnce(Value) -> Vec<u8> + Send + 'static,
    {
        let path = user_dir(root).join(name);
        let listener = UnixListener::bind(&path).unwrap();
        thread::spawn(move || {
            let Ok((mut stream, _address)) = listener.accept() else {
                return;
            };
            let request = {
                let mut reader = BufReader::new(&stream);
                let mut line = Vec::new();
                if reader.read_until(b'\n', &mut line).is_err() {
                    return;
                }
                serde_json::from_slice::<Value>(&line).unwrap_or(Value::Null)
            };
            let bytes = handler(request);
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        })
    }

    fn start_bridge<F>(root: &Path, name: &str, handler: F) -> JoinHandle<()>
    where
        F: FnOnce(Value) -> Value + Send + 'static,
    {
        start_raw_bridge(root, name, move |request| {
            let mut bytes = serde_json::to_vec(&handler(request)).unwrap();
            bytes.push(b'\n');
            bytes
        })
    }

    fn success_response(request: &Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": request["id"].clone(),
            "result": {
                "content": [{"type": "text", "text": "ok"}],
                "isError": false,
            },
        })
    }

    #[test]
    fn forwards_tools_call_to_a_bridge_socket() {
        let root = tempfile::tempdir().unwrap();
        let seen = Arc::new(Mutex::new(None));
        let seen_in_thread = Arc::clone(&seen);
        let server = start_bridge(root.path(), "bridge-1.sock", move |request| {
            *seen_in_thread.lock().unwrap() = Some(request.clone());
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "result": {
                    "content": [{"type": "text", "text": "{\"url\":\"u\"}"}],
                    "isError": false,
                },
            })
        });

        let result = SocketBridgeClient::new(root.path())
            .call("list_issues", &json!({"repo": "/x"}))
            .unwrap();
        server.join().unwrap();

        assert_eq!(result["content"][0]["text"], "{\"url\":\"u\"}");
        let request = seen.lock().unwrap().clone().unwrap();
        assert_eq!(request["method"], "tools/call");
        assert_eq!(request["params"]["name"], "list_issues");
        assert_eq!(request["params"]["arguments"], json!({"repo": "/x"}));
    }

    #[test]
    fn not_exported_falls_through_to_the_next_bridge() {
        let root = tempfile::tempdir().unwrap();
        let first_hits = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&first_hits);
        let first = start_bridge(root.path(), "a.sock", move |request| {
            hits.fetch_add(1, Ordering::SeqCst);
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "error": {
                    "code": -32000,
                    "message": "not a live skybox export",
                    "data": {"skybox": "not-exported"},
                },
            })
        });
        let second = start_bridge(root.path(), "b.sock", |request| success_response(&request));

        let result = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap();
        first.join().unwrap();
        second.join().unwrap();

        assert_eq!(result["content"][0]["text"], "ok");
        assert_eq!(first_hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn all_not_exported_means_not_a_live_export() {
        let root = tempfile::tempdir().unwrap();
        let server = start_bridge(root.path(), "bridge-1.sock", |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "error": {
                    "code": -32000,
                    "message": "not a live skybox export",
                    "data": {"skybox": "not-exported"},
                },
            })
        });

        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), NOT_EXPORTED);
    }

    #[test]
    fn a_worktree_hint_from_a_bridge_reaches_the_caller() {
        let root = tempfile::tempdir().unwrap();
        let hint = "not a live skybox export: /var/lib/opencode-agent/coding/worktrees/wt \
                    — this is a git worktree, not an export; pass the exported main checkout \
                    /var/lib/opencode-agent/coding/skybox as `repo` and the worktree's branch \
                    name as `branch`";
        let server = start_bridge(root.path(), "bridge-1.sock", move |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "error": {
                    "code": -32000,
                    "message": hint,
                    "data": {"skybox": "not-exported"},
                },
            })
        });

        let err = SocketBridgeClient::new(root.path())
            .call(
                "open_pr",
                &json!({"repo": "/var/lib/opencode-agent/coding/worktrees/wt"}),
            )
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), hint);
    }

    #[test]
    fn no_sockets_is_the_no_bridge_error() {
        let root = tempfile::tempdir().unwrap();
        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);

        let missing = root.path().join("missing");
        let err = SocketBridgeClient::new(missing)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);
    }

    #[test]
    fn an_unavailable_socket_is_skipped() {
        let root = tempfile::tempdir().unwrap();
        let dead = user_dir(root.path()).join("a.sock");
        let listener = UnixListener::bind(&dead).unwrap();
        drop(listener);
        let server = start_bridge(root.path(), "b.sock", |request| success_response(&request));

        let result = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap();
        server.join().unwrap();

        assert_eq!(result["content"][0]["text"], "ok");
    }

    #[test]
    fn all_unavailable_is_the_no_running_bridge_error() {
        let root = tempfile::tempdir().unwrap();
        let path = user_dir(root.path()).join("bridge-1.sock");
        let listener = UnixListener::bind(&path).unwrap();
        drop(listener);

        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_RUNNING_BRIDGE);
    }

    #[test]
    fn a_bridge_that_never_answers_times_out_as_unavailable() {
        let root = tempfile::tempdir().unwrap();
        let path = user_dir(root.path()).join("bridge-1.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let Ok((stream, _address)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(&stream);
            let mut line = Vec::new();
            let _ = reader.read_until(b'\n', &mut line);
            thread::sleep(Duration::from_millis(200));
        });

        let err = SocketBridgeClient::new(root.path())
            .with_read_timeout(Duration::from_millis(50))
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), NO_RUNNING_BRIDGE);
    }

    #[test]
    fn oversized_bridge_responses_are_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let server = start_bridge(root.path(), "bridge-1.sock", |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "result": {"padding": "x".repeat(256)},
            })
        });

        let err = SocketBridgeClient::new(root.path())
            .with_response_cap(64)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge response is too large");
    }

    #[test]
    fn a_bridge_is_error_result_becomes_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let server = start_bridge(root.path(), "bridge-1.sock", |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "result": {
                    "content": [{"type": "text", "text": "branch is bad"}],
                    "isError": true,
                },
            })
        });

        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "branch is bad");
    }

    #[test]
    fn a_bridge_json_rpc_error_is_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let server = start_bridge(root.path(), "bridge-1.sock", |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "error": {"code": -32000, "message": "refused"},
            })
        });

        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "refused");
    }

    #[test]
    fn invalid_bridge_json_is_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let server = start_raw_bridge(root.path(), "bridge-1.sock", |_request| {
            b"not json\n".to_vec()
        });

        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge sent invalid JSON");
    }

    #[test]
    fn a_non_object_bridge_response_is_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let server = start_bridge(root.path(), "bridge-1.sock", |_request| json!(["nope"]));

        let err = SocketBridgeClient::new(root.path())
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge sent an invalid response");
    }

    #[test]
    fn discovers_direct_and_nested_sockets_only() {
        let root = tempfile::tempdir().unwrap();
        let direct_path = root.path().join("bridge-root.sock");
        let nested_path = user_dir(root.path()).join("bridge-1.sock");
        let direct = UnixListener::bind(&direct_path).unwrap();
        let nested = UnixListener::bind(&nested_path).unwrap();
        fs::write(root.path().join("regular.sock"), b"").unwrap();
        fs::create_dir(root.path().join("directory.sock")).unwrap();
        std::os::unix::fs::symlink(&direct_path, root.path().join("link.sock")).unwrap();

        let paths = bridge_sockets(root.path());

        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&direct_path));
        assert!(paths.contains(&nested_path));
        let mut sorted = paths.clone();
        sorted.sort();
        assert_eq!(paths, sorted);
        drop(direct);
        drop(nested);
    }
}
