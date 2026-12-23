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

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use skybox_proto::{
    error, parse_frame, read_frame, result, tool_failure, write_frame, DEFAULT_PROTOCOL,
    SUPPORTED_PROTOCOLS,
};
use skybox_types::session::{self, ContainerfileSuggestion, ExportEntry, ImageDescriptor};
use skybox_types::{limits, CAPABILITIES};

// The product version is inherited from the workspace Cargo.toml (D17).
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const EXPORTS_URI: &str = "skybox://exports";
const CONTAINERFILE_URI: &str = "skybox://containerfile";
const RESOURCE_MIME: &str = "application/json";
const MAX_RESPONSE: usize = 1_048_576;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_secs(600);

const NO_BRIDGE: &str =
    "no skybox bridge for this session — run `skybox --bridge` from the project to expose it";
const NO_RUNNING_BRIDGE: &str =
    "no running skybox bridge for this session — run `skybox --bridge` from the project";
const NOT_EXPORTED: &str =
    "this repository is not an exported skybox project; run `skybox` from the project checkout";

/// A tool-level failure shown to the model. Transport failures are
/// [`RpcFailure::Unavailable`] instead, so the fixed session socket can be
/// reported as not running.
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
    /// The socket could not be reached or answered.
    Unavailable(String),
    /// The bridge answered, but not with a usable result.
    Tool(String),
}

/// Read-only view of the session's exported projects.
///
/// The launcher passes the export descriptor through `SKYBOX_EXPORTS`; the
/// shim never asks a bridge and never writes anything.
pub struct ExportSource {
    descriptor: Option<String>,
}

impl ExportSource {
    pub fn from_env() -> Self {
        match std::env::var(session::EXPORTS_ENV) {
            Ok(value) if !value.is_empty() => Self::from_descriptor(value),
            _ => Self { descriptor: None },
        }
    }

    pub fn from_descriptor(text: impl Into<String>) -> Self {
        Self {
            descriptor: Some(text.into()),
        }
    }

    fn entries(&self) -> Result<Vec<ExportEntry>, String> {
        match self.descriptor.as_deref() {
            None | Some("") => Ok(Vec::new()),
            Some(text) => session::parse_exports_descriptor(text)
                .map_err(|err| format!("invalid {} descriptor: {err}", session::EXPORTS_ENV)),
        }
    }

    fn payload(&self) -> Result<Value, String> {
        let entries = self.entries()?;
        Ok(session::exports_descriptor(&entries))
    }
}

fn exports_resource() -> Value {
    json!({
        "uri": EXPORTS_URI,
        "name": "exports",
        "title": "Session skybox exports",
        "description": "Read-only list of the session's exported projects: project name, path visible in the container, and host source. Session worktrees are not exports.",
        "mimeType": RESOURCE_MIME,
    })
}

fn containerfile_resource() -> Value {
    json!({
        "uri": CONTAINERFILE_URI,
        "name": "containerfile",
        "title": "Session image definition",
        "description": "Read-only snapshot of the effective sandbox image definition: image name, reference, kind, build context, ordered base-profile and top-level Containerfiles, snapshot digest, and optional session suggestion location. Prebuilt images have no local Containerfile.",
        "mimeType": RESOURCE_MIME,
    })
}

/// Read-only view of the session's effective image definition.
///
/// The launcher passes the descriptor through `SKYBOX_IMAGE`; the shim never
/// asks a bridge and never reads host image files.
pub struct ImageSource {
    descriptor: Option<String>,
}

impl ImageSource {
    pub fn from_env() -> Self {
        match std::env::var(session::IMAGE_ENV) {
            Ok(value) if !value.is_empty() => Self::from_descriptor(value),
            _ => Self { descriptor: None },
        }
    }

    pub fn from_descriptor(text: impl Into<String>) -> Self {
        Self {
            descriptor: Some(text.into()),
        }
    }

    fn descriptor(&self) -> Result<ImageDescriptor, String> {
        match self.descriptor.as_deref() {
            None | Some("") => Err(format!(
                "missing {} image descriptor from the launcher",
                session::IMAGE_ENV
            )),
            Some(text) => session::parse_image_descriptor(text)
                .map_err(|err| format!("invalid {} image descriptor: {err}", session::IMAGE_ENV)),
        }
    }

    fn payload(&self) -> Result<Value, String> {
        let descriptor = self.descriptor()?;
        Ok(session::image_descriptor_to_json(&descriptor))
    }
}

/// Connects to the fixed session bridge socket, lazily, on every call.
pub struct SocketBridgeClient {
    socket: PathBuf,
    max_response: usize,
    connect_timeout: Duration,
    read_timeout: Duration,
}

impl SocketBridgeClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            max_response: MAX_RESPONSE,
            connect_timeout: CONNECT_TIMEOUT,
            read_timeout: READ_TIMEOUT,
        }
    }

    pub fn from_env() -> Self {
        let socket = std::env::var_os(session::BRIDGE_SOCKET_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(session::BRIDGE_SOCKET_PATH));
        Self::new(socket)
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
        match fs::symlink_metadata(&self.socket) {
            Ok(metadata) if metadata.file_type().is_socket() => {}
            _ => return Err(ToolError::new(NO_BRIDGE)),
        }

        let response = match self.rpc(&self.socket, name, arguments) {
            Ok(response) => response,
            Err(RpcFailure::Unavailable(_reason)) => return Err(ToolError::new(NO_RUNNING_BRIDGE)),
            Err(RpcFailure::Tool(message)) => return Err(ToolError::new(message)),
        };

        if let Some(bridge_error) = response.get("error") {
            if bridge_error.is_object() {
                if is_not_exported(bridge_error) {
                    let message = python_str(bridge_error.get("message"));
                    return Err(ToolError::new(not_exported_message(&message)));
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
        Ok(tool_result.clone())
    }
}

/// Keep the generic guidance for an ordinary refusal, but surface a bridge's
/// worktree hint: it names the exported checkout the caller must pass instead.
fn not_exported_message(message: &str) -> String {
    if message.contains("git worktree") {
        message.to_owned()
    } else {
        NOT_EXPORTED.to_owned()
    }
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

fn validate_suggestion_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "session suggestion path {} must be absolute",
            path.display()
        ));
    }
    if path.file_name().and_then(|name| name.to_str()) != Some(session::SUGGESTION_FILE_NAME) {
        return Err(format!(
            "session suggestion path {} must name {}",
            path.display(),
            session::SUGGESTION_FILE_NAME
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("session suggestion path {} has no parent", path.display()))?;
    if parent.file_name().and_then(|name| name.to_str()) != Some(session::SUGGESTION_DIR_NAME) {
        return Err(format!(
            "session suggestion path {} must be inside the session's `{}` directory",
            path.display(),
            session::SUGGESTION_DIR_NAME
        ));
    }
    let parent_metadata = fs::symlink_metadata(parent).map_err(|error| {
        format!(
            "session suggestion directory {} is unavailable: {error}",
            parent.display()
        )
    })?;
    if parent_metadata.file_type().is_symlink() {
        return Err(format!(
            "session suggestion directory {} must not be a symlink",
            parent.display()
        ));
    }
    if !parent_metadata.is_dir() {
        return Err(format!(
            "session suggestion directory {} is not a directory",
            parent.display()
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "pending suggestion {} must not be a symlink",
                    path.display()
                ));
            }
            if !metadata.is_file() {
                return Err(format!(
                    "pending suggestion {} is not a regular file",
                    path.display()
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    }
    Ok(())
}

fn write_suggestion_file(
    path: &Path,
    suggestion: &ContainerfileSuggestion,
) -> Result<(), String> {
    validate_suggestion_path(path)?;
    let mut text = session::format_containerfile_suggestion(suggestion);
    text.push('\n');
    if text.len() > session::MAX_SUGGESTION_BYTES {
        return Err(format!(
            "suggestion file would exceed {} bytes",
            session::MAX_SUGGESTION_BYTES
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("session suggestion path {} has no parent", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("session suggestion path {} has no UTF-8 name", path.display()))?;
    let temporary = parent.join(format!(".{file_name}.skybox-tmp-{}", std::process::id()));
    match fs::symlink_metadata(&temporary) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("{} must not be a symlink", temporary.display()))
        }
        Ok(metadata) if metadata.is_file() => {
            fs::remove_file(&temporary).map_err(|error| {
                format!("could not remove stale {}: {error}", temporary.display())
            })?;
        }
        Ok(_) => {
            return Err(format!(
                "{} is not a regular file",
                temporary.display()
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("could not stat {}: {error}", temporary.display()))
        }
    }
    let write = || -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not write pending suggestion {}: {error}",
            path.display()
        ));
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "could not publish pending suggestion {}: {error}",
            path.display()
        ));
    }
    Ok(())
}

fn suggest_containerfile(arguments: &Value, image: &ImageSource) -> Result<Value, String> {
    let descriptor = image.descriptor()?;
    let Some(object) = arguments.as_object() else {
        return Err("arguments must be an object".to_owned());
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "containerfile" | "summary") {
            return Err(format!("unexpected argument `{key}`"));
        }
    }
    let Some(containerfile) = object.get("containerfile").and_then(Value::as_str) else {
        return Err("missing string argument `containerfile`".to_owned());
    };
    let Some(summary) = object.get("summary").and_then(Value::as_str) else {
        return Err("missing string argument `summary`".to_owned());
    };
    let suggestion =
        session::containerfile_suggestion_from_descriptor(&descriptor, containerfile, summary)?;
    let Some(suggestion_path) = descriptor.suggestion_path.as_deref() else {
        return Err(
            "suggestions are unavailable in this container because it has no known skybox session"
                .to_owned(),
        );
    };
    write_suggestion_file(Path::new(suggestion_path), &suggestion)?;
    let suggestion_json = session::containerfile_suggestion_to_json(&suggestion);
    Ok(json!({
        "status": "pending_human_approval",
        "message": concat!(
            "Suggestion recorded in this session's data directory; host image configuration ",
            "is unchanged. A human must review it with `skybox image diff` and apply it with ",
            "`skybox image approve` (or discard it with `skybox image reject`) on the host. ",
            "Approval does not build or start anything; the next `skybox` launch rebuilds the ",
            "image and recreates the container if needed."
        ),
        "target": suggestion_json["target"].clone(),
        "summary": suggestion.summary,
        "digest": suggestion.digest,
    }))
}

fn local_tool_success(payload: &Value) -> Value {
    json!({
        "content": [{"type": "text", "text": payload.to_string()}],
        "isError": false,
    })
}

/// Answer one JSON-RPC message. `None` means "notification: no response".
pub fn handle_request(request: &Value, client: &dyn BridgeClient) -> Option<Value> {
    handle_request_full(
        request,
        client,
        &ExportSource::from_env(),
        &ImageSource::from_env(),
    )
}

fn handle_request_with(
    request: &Value,
    client: &dyn BridgeClient,
    exports: &ExportSource,
) -> Option<Value> {
    handle_request_full(request, client, exports, &ImageSource::from_env())
}

fn handle_request_with_image(
    request: &Value,
    client: &dyn BridgeClient,
    exports: &ExportSource,
    image: &ImageSource,
) -> Option<Value> {
    handle_request_full(request, client, exports, image)
}

fn handle_request_full(
    request: &Value,
    client: &dyn BridgeClient,
    exports: &ExportSource,
    image: &ImageSource,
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
            let mut tools: Vec<Value> = CAPABILITIES
                .iter()
                .map(|capability| capability.tool_json())
                .collect();
            tools.push(session::suggest_containerfile_tool_json());
            Some(result(Some(id), json!({"tools": tools})))
        }
        Some("tools/call") => {
            let Some(params) = request.get("params").and_then(Value::as_object) else {
                return Some(error(Some(id), -32602, "params must be an object", None));
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error(Some(id), -32602, "unknown tool", None));
            };
            let local = name == session::SUGGEST_CONTAINERFILE_TOOL;
            if !local && skybox_types::find(name).is_none() {
                return Some(error(Some(id), -32602, "unknown tool", None));
            }
            let Some(arguments) = params.get("arguments").filter(|value| value.is_object()) else {
                return Some(error(Some(id), -32602, "arguments must be an object", None));
            };
            if local {
                return match suggest_containerfile(arguments, image) {
                    Ok(payload) => Some(result(Some(id), local_tool_success(&payload))),
                    Err(message) => Some(tool_failure(Some(id), &message)),
                };
            }
            match client.call(name, arguments) {
                Ok(tool_result) if tool_result.is_object() => Some(result(Some(id), tool_result)),
                Ok(_) => Some(tool_failure(
                    Some(id),
                    "skybox bridge returned an invalid result",
                )),
                Err(err) => Some(tool_failure(Some(id), err.message())),
            }
        }
        Some("resources/list") => Some(result(
            Some(id),
            json!({"resources": [exports_resource(), containerfile_resource()]}),
        )),
        Some("resources/read") => {
            let uri = request
                .get("params")
                .and_then(Value::as_object)
                .and_then(|params| params.get("uri"))
                .and_then(Value::as_str);
            match uri {
                Some(uri) if uri == EXPORTS_URI => match exports.payload() {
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
                },
                Some(uri) if uri == CONTAINERFILE_URI => match image.payload() {
                    Ok(payload) => Some(result(
                        Some(id),
                        json!({
                            "contents": [{
                                "uri": CONTAINERFILE_URI,
                                "mimeType": RESOURCE_MIME,
                                "text": payload.to_string(),
                            }]
                        }),
                    )),
                    Err(message) => Some(error(Some(id), -32603, &message, None)),
                },
                _ => Some(error(Some(id), -32602, "unknown resource", None)),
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
    handle_message_full(
        message,
        client,
        &ExportSource::from_env(),
        &ImageSource::from_env(),
    )
}

fn handle_message_full(
    message: Value,
    client: &dyn BridgeClient,
    exports: &ExportSource,
    image: &ImageSource,
) -> Option<Value> {
    match message {
        Value::Array(items) => {
            let responses: Vec<Value> = items
                .iter()
                .filter_map(|item| handle_request_full(item, client, exports, image))
                .collect();
            if responses.is_empty() {
                None
            } else {
                Some(Value::Array(responses))
            }
        }
        single => handle_request_full(&single, client, exports, image),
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
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct EnvVar {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVar {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let original = std::env::var_os(key);
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
            Self { key, original }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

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
        let client = SocketBridgeClient::new(root.path().join("bridge.sock"));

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
        let mut expected: Vec<Value> = skybox_types::CAPABILITIES
            .iter()
            .map(|capability| capability.tool_json())
            .collect();
        expected.push(session::suggest_containerfile_tool_json());
        assert_eq!(response["result"]["tools"], json!(expected));
        assert_eq!(
            response["result"]["tools"][4]["name"],
            session::SUGGEST_CONTAINERFILE_TOOL
        );
    }

    #[test]
    fn every_manifest_tool_name_is_forwarded() {
        for capability in skybox_types::CAPABILITIES {
            let name = capability.name;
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
        let resources = handle_request(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
            &client,
        )
        .unwrap()["result"]["resources"]
            .clone();
        assert_eq!(resources.as_array().unwrap().len(), 2);
        assert_eq!(resources[0]["uri"], EXPORTS_URI);
        assert_eq!(resources[0]["mimeType"], RESOURCE_MIME);
        assert_eq!(resources[0]["title"], "Session skybox exports");
        assert_eq!(
            resources[0]["description"],
            "Read-only list of the session's exported projects: project name, path visible in the container, and host source. Session worktrees are not exports."
        );
        assert_eq!(resources[1]["uri"], CONTAINERFILE_URI);
        assert_eq!(resources[1]["name"], "containerfile");
        assert_eq!(resources[1]["mimeType"], RESOURCE_MIME);
        assert_eq!(resources[1]["title"], "Session image definition");
        assert!(resources[1]["description"]
            .as_str()
            .unwrap()
            .contains("Prebuilt images have no local Containerfile"));
        assert_eq!(
            handle_request(
                &json!({"jsonrpc": "2.0", "id": 3, "method": "prompts/list"}),
                &client
            )
            .unwrap()["result"],
            json!({"prompts": []})
        );
    }

    fn read_exports(client: &dyn BridgeClient, source: &ExportSource) -> Value {
        handle_request_with(
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "resources/read",
                "params": {"uri": EXPORTS_URI},
            }),
            client,
            source,
        )
        .unwrap()
    }

    #[test]
    fn exports_resource_lists_the_sessions_exported_projects() {
        let entries = vec![
            ExportEntry {
                name: "project".to_owned(),
                path: "/work/project".to_owned(),
                source: "/home/user/project".to_owned(),
            },
            ExportEntry {
                name: "other".to_owned(),
                path: "/work/other".to_owned(),
                source: "/home/user/other".to_owned(),
            },
        ];
        let descriptor = session::exports_descriptor(&entries).to_string();
        let source = ExportSource::from_descriptor(descriptor);
        let client = FakeClient::err("resources/read must not call the bridge");
        let response = read_exports(&client, &source);

        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["contents"][0]["uri"], EXPORTS_URI);
        assert_eq!(response["result"]["contents"][0]["mimeType"], RESOURCE_MIME);
        let text = response["result"]["contents"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            payload,
            json!({
                "exports": [
                    {"name": "project", "path": "/work/project", "source": "/home/user/project"},
                    {"name": "other", "path": "/work/other", "source": "/home/user/other"},
                ]
            })
        );
        assert!(client.seen().is_none());
    }

    #[test]
    fn exports_resource_is_empty_when_the_env_is_missing_or_empty() {
        let _guard = env_lock();
        let _env = EnvVar::set(session::EXPORTS_ENV, None);
        let response = read_exports(&FakeClient::err("unused"), &ExportSource::from_env());
        let text = response["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"exports": []})
        );

        drop(_env);
        let _env = EnvVar::set(session::EXPORTS_ENV, Some(""));
        let response = read_exports(&FakeClient::err("unused"), &ExportSource::from_env());
        let text = response["result"]["contents"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"exports": []})
        );
    }

    #[test]
    fn invalid_exports_descriptor_is_a_resource_error() {
        for descriptor in [
            "not json",
            "[]",
            r#"{"exports":{}}"#,
            r#"{"exports":[{"name":"x"}]}"#,
        ] {
            let source = ExportSource::from_descriptor(descriptor);
            let response = read_exports(&FakeClient::err("unused"), &source);
            assert_eq!(response["error"]["code"], -32603, "{descriptor}");
            let message = response["error"]["message"].as_str().unwrap();
            assert!(message.contains("SKYBOX_EXPORTS"), "{message}");
            assert!(message.contains("descriptor"), "{message}");
        }
    }

    #[test]
    fn reading_an_unknown_resource_is_invalid_params() {
        let source = ExportSource::from_descriptor(r#"{"exports":[]}"#);
        let response = handle_request_with(
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "resources/read",
                "params": {"uri": "skybox://other"},
            }),
            &FakeClient::err("unused"),
            &source,
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "unknown resource");

        let response = handle_request_with(
            &json!({"jsonrpc": "2.0", "id": 11, "method": "resources/read"}),
            &FakeClient::err("unused"),
            &source,
        )
        .unwrap();
        assert_eq!(response["error"]["code"], -32602);
    }

    fn sample_image_descriptor(
        suggestion_path: Option<&Path>,
        kind: session::ImageKind,
    ) -> ImageDescriptor {
        let digest =
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned();
        match kind {
            session::ImageKind::Prebuilt => ImageDescriptor {
                name: "node".to_owned(),
                reference: "docker.io/library/node:24".to_owned(),
                kind,
                context: None,
                containerfiles: Vec::new(),
                digest,
                suggestion_path: suggestion_path.map(|path| path.display().to_string()),
            },
            _ => ImageDescriptor {
                name: "rust".to_owned(),
                reference: "localhost/skybox/rust:1.2.3".to_owned(),
                kind,
                context: Some("/config/skybox/images/rust".to_owned()),
                containerfiles: vec![
                    session::ImageContainerfile {
                        role: session::ContainerfileRole::Base,
                        profile: Some("arch-1".to_owned()),
                        path: "/usr/share/skybox/images/bases/arch-1/Containerfile".to_owned(),
                        content: Some("FROM scratch\n".to_owned()),
                        editable: false,
                    },
                    session::ImageContainerfile {
                        role: session::ContainerfileRole::Image,
                        profile: None,
                        path: "/config/skybox/images/rust/Containerfile".to_owned(),
                        content: Some(
                            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n"
                                .to_owned(),
                        ),
                        editable: true,
                    },
                ],
                digest,
                suggestion_path: suggestion_path.map(|path| path.display().to_string()),
            },
        }
    }

    fn empty_exports() -> ExportSource {
        ExportSource::from_descriptor(r#"{"exports":[]}"#)
    }

    fn read_containerfile(
        client: &dyn BridgeClient,
        image: &ImageSource,
    ) -> Value {
        handle_request_with_image(
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "resources/read",
                "params": {"uri": CONTAINERFILE_URI},
            }),
            client,
            &empty_exports(),
            image,
        )
        .unwrap()
    }

    fn call_suggest(
        client: &dyn BridgeClient,
        image: &ImageSource,
        arguments: Value,
    ) -> Value {
        handle_request_with_image(
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {"name": session::SUGGEST_CONTAINERFILE_TOOL, "arguments": arguments},
            }),
            client,
            &empty_exports(),
            image,
        )
        .unwrap()
    }

    #[test]
    fn containerfile_resource_reads_local_chain_and_prebuilt_without_a_bridge() {
        let client = FakeClient::err("resources/read must not call the bridge");
        let descriptor = sample_image_descriptor(None, session::ImageKind::Containerfile);
        let image =
            ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
        let response = read_containerfile(&client, &image);
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["contents"][0]["uri"], CONTAINERFILE_URI);
        assert_eq!(
            response["result"]["contents"][0]["mimeType"],
            RESOURCE_MIME
        );
        let payload: Value =
            serde_json::from_str(response["result"]["contents"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["name"], "rust");
        assert_eq!(payload["reference"], "localhost/skybox/rust:1.2.3");
        assert_eq!(payload["kind"], "containerfile");
        assert_eq!(payload["context"], "/config/skybox/images/rust");
        assert_eq!(payload["containerfiles"].as_array().unwrap().len(), 2);
        assert_eq!(payload["containerfiles"][0]["role"], "base");
        assert_eq!(payload["containerfiles"][0]["profile"], "arch-1");
        assert_eq!(payload["containerfiles"][1]["role"], "image");
        assert_eq!(payload["containerfiles"][1]["editable"], true);
        assert!(payload["suggestion_path"].is_null());
        assert!(client.seen().is_none());

        let prebuilt = sample_image_descriptor(None, session::ImageKind::Prebuilt);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&prebuilt));
        let response = read_containerfile(&client, &image);
        let payload: Value =
            serde_json::from_str(response["result"]["contents"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["kind"], "prebuilt");
        assert_eq!(payload["reference"], "docker.io/library/node:24");
        assert_eq!(payload["containerfiles"], json!([]));
        assert!(payload["context"].is_null());
        assert!(client.seen().is_none());
    }

    #[test]
    fn containerfile_resource_reports_missing_or_invalid_descriptor() {
        let client = FakeClient::err("must not call the bridge");
        let missing = read_containerfile(&client, &ImageSource::from_descriptor(""));
        assert_eq!(missing["error"]["code"], -32603);
        let message = missing["error"]["message"].as_str().unwrap();
        assert!(message.contains(session::IMAGE_ENV), "{message}");
        assert!(message.contains("missing"), "{message}");

        for bad in ["not json", "{}", r#"{"version":1}"#] {
            let invalid = read_containerfile(&client, &ImageSource::from_descriptor(bad));
            assert_eq!(invalid["error"]["code"], -32603, "{bad}");
            let message = invalid["error"]["message"].as_str().unwrap();
            assert!(message.contains(session::IMAGE_ENV), "{message}");
            assert!(message.contains("descriptor"), "{message}");
        }
        assert!(client.seen().is_none());
    }

    #[test]
    fn suggest_containerfile_writes_a_pending_suggestion_without_a_bridge() {
        let temp = tempfile::tempdir().unwrap();
        let suggestions_dir = temp.path().join("suggestions");
        fs::create_dir_all(&suggestions_dir).unwrap();
        let path = suggestions_dir.join(session::SUGGESTION_FILE_NAME);
        let descriptor = sample_image_descriptor(Some(&path), session::ImageKind::Containerfile);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
        let client = FakeClient::err("suggest_containerfile must not call the bridge");

        let proposed = "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN true\n";
        let response = call_suggest(
            &client,
            &image,
            json!({"containerfile": proposed, "summary": "add a build step"}),
        );
        assert_eq!(response["result"]["isError"], false, "{response}");
        let payload: Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["status"], "pending_human_approval");
        assert!(
            payload["message"]
                .as_str()
                .unwrap()
                .contains("skybox image approve"),
            "{payload}"
        );
        assert_eq!(payload["target"]["name"], "rust");
        assert_eq!(payload["summary"], "add a build step");
        assert!(client.seen().is_none());

        let text = fs::read_to_string(&path).unwrap();
        let stored = session::parse_containerfile_suggestion(&text).unwrap();
        assert_eq!(stored.target.name, "rust");
        assert_eq!(
            stored.target.reference,
            "localhost/skybox/rust:1.2.3"
        );
        assert_eq!(stored.target.kind, session::ImageKind::Containerfile);
        assert_eq!(
            stored.target.source.as_deref(),
            Some("/config/skybox/images/rust/Containerfile")
        );
        assert_eq!(stored.digest, descriptor.digest);
        assert_eq!(stored.summary, "add a build step");
        assert_eq!(stored.containerfile, proposed);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn suggest_containerfile_rejects_invalid_input_and_keeps_prior_suggestion() {
        let temp = tempfile::tempdir().unwrap();
        let suggestions_dir = temp.path().join("suggestions");
        fs::create_dir_all(&suggestions_dir).unwrap();
        let path = suggestions_dir.join(session::SUGGESTION_FILE_NAME);
        let descriptor = sample_image_descriptor(Some(&path), session::ImageKind::Containerfile);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
        let client = FakeClient::err("unused");

        let first = call_suggest(
            &client,
            &image,
            json!({"containerfile": "FROM scratch\n", "summary": "first"}),
        );
        assert_eq!(first["result"]["isError"], false);
        let before = fs::read_to_string(&path).unwrap();

        let cases = [
            json!({"containerfile": "", "summary": "empty"}),
            json!({"containerfile": "  \n", "summary": "blank"}),
            json!({"containerfile": "FROM scratch\n", "summary": ""}),
            json!({"containerfile": "FROM scratch\n", "summary": "x".repeat(session::MAX_SUMMARY_BYTES + 1)}),
            json!({"containerfile": "x".repeat(session::MAX_CONTAINERFILE_BYTES + 1), "summary": "big"}),
            json!({"containerfile": "FROM scratch\n"}),
            json!({"summary": "missing file"}),
            json!({"containerfile": "FROM scratch\n", "summary": "ok", "extra": true}),
        ];
        for arguments in cases {
            let response = call_suggest(&client, &image, arguments);
            assert_eq!(response["result"]["isError"], true, "{response}");
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                before,
                "invalid input must leave the prior suggestion intact"
            );
        }
        assert!(client.seen().is_none());
    }

    #[test]
    fn suggest_containerfile_requires_a_known_session_and_safe_path() {
        let temp = tempfile::tempdir().unwrap();
        let client = FakeClient::err("unused");

        let no_session =
            sample_image_descriptor(None, session::ImageKind::Containerfile);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&no_session));
        let response = call_suggest(
            &client,
            &image,
            json!({"containerfile": "FROM scratch\n", "summary": "no session"}),
        );
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("no known skybox session"),
            "{response}"
        );

        // Symlinked suggestion directory is refused.
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let link = temp.path().join("suggestions");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let path = link.join(session::SUGGESTION_FILE_NAME);
        let descriptor = sample_image_descriptor(Some(&path), session::ImageKind::Containerfile);
        let image = ImageSource::from_descriptor(session::format_image_descriptor(&descriptor));
        let response = call_suggest(
            &client,
            &image,
            json!({"containerfile": "FROM scratch\n", "summary": "escape"}),
        );
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("symlink"),
            "{response}"
        );
        assert!(!elsewhere.join(session::SUGGESTION_FILE_NAME).exists());

        // A missing/invalid launcher descriptor is a tool error, not a write.
        let missing = call_suggest(
            &client,
            &ImageSource::from_descriptor(""),
            json!({"containerfile": "FROM scratch\n", "summary": "x"}),
        );
        assert_eq!(missing["result"]["isError"], true);
        assert!(missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(session::IMAGE_ENV));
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

    /// Serve exactly one connection. The handler receives the parsed request
    /// line and returns the raw bytes to write back (including any newline).
    fn start_raw_bridge<F>(path: &Path, handler: F) -> JoinHandle<()>
    where
        F: FnOnce(Value) -> Vec<u8> + Send + 'static,
    {
        let listener = UnixListener::bind(path).unwrap();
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

    fn start_bridge<F>(path: &Path, handler: F) -> JoinHandle<()>
    where
        F: FnOnce(Value) -> Value + Send + 'static,
    {
        start_raw_bridge(path, move |request| {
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
    fn forwards_tools_call_to_the_session_bridge_socket() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let seen = Arc::new(Mutex::new(None));
        let seen_in_thread = Arc::clone(&seen);
        let server = start_bridge(&path, move |request| {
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

        let result = SocketBridgeClient::new(path.clone())
            .call("list_issues", &json!({"repo": "/x"}))
            .unwrap();
        server.join().unwrap();

        assert_eq!(result["content"][0]["text"], "{\"url\":\"u\"}");
        let request = seen.lock().unwrap().clone().unwrap();
        assert_eq!(
            request,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "list_issues", "arguments": {"repo": "/x"}},
            })
        );
    }

    #[test]
    fn missing_or_non_socket_paths_are_the_no_bridge_error() {
        let root = tempfile::tempdir().unwrap();

        let missing = root.path().join("missing.sock");
        let err = SocketBridgeClient::new(missing)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);

        let missing_dir = root.path().join("missing-dir").join("bridge.sock");
        let err = SocketBridgeClient::new(missing_dir)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);

        let regular = root.path().join("regular.sock");
        fs::write(&regular, b"").unwrap();
        let err = SocketBridgeClient::new(regular)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);

        let target = root.path().join("target.sock");
        let listener = UnixListener::bind(&target).unwrap();
        let link = root.path().join("link.sock");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = SocketBridgeClient::new(link)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);
        drop(listener);

        let directory = root.path().join("directory.sock");
        fs::create_dir(&directory).unwrap();
        let err = SocketBridgeClient::new(directory)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_BRIDGE);
    }

    #[test]
    fn bridge_socket_defaults_to_the_session_path_and_honors_the_env_override() {
        let _guard = env_lock();
        {
            let _env = EnvVar::set(session::BRIDGE_SOCKET_ENV, None);
            let client = SocketBridgeClient::from_env();
            assert_eq!(client.socket, PathBuf::from(session::BRIDGE_SOCKET_PATH));
        }
        {
            let _env = EnvVar::set(session::BRIDGE_SOCKET_ENV, Some(""));
            let client = SocketBridgeClient::from_env();
            assert_eq!(client.socket, PathBuf::from(session::BRIDGE_SOCKET_PATH));
        }
        {
            let _env = EnvVar::set(session::BRIDGE_SOCKET_ENV, Some("/tmp/session-bridge.sock"));
            let client = SocketBridgeClient::from_env();
            assert_eq!(client.socket, PathBuf::from("/tmp/session-bridge.sock"));
        }
    }

    #[test]
    fn not_exported_without_a_worktree_hint_uses_the_generic_message() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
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

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), NOT_EXPORTED);
    }

    #[test]
    fn a_worktree_hint_from_a_bridge_reaches_the_caller() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let hint = "not an exported skybox project: /home/user/.local/share/skybox/sessions/project-abc/worktrees/wt \
                    — this is a git worktree, not an export; pass the exported project \
                    /home/user/project as `repo` and the worktree's branch name as `branch`";
        let server = start_bridge(&path, move |request| {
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

        let err = SocketBridgeClient::new(path)
            .call(
                "open_pr",
                &json!({"repo": "/home/user/.local/share/skybox/sessions/project-abc/worktrees/wt"}),
            )
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), hint);
    }

    #[test]
    fn a_dead_socket_is_the_no_running_bridge_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let listener = UnixListener::bind(&path).unwrap();
        drop(listener);

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        assert_eq!(err.message(), NO_RUNNING_BRIDGE);
    }

    #[test]
    fn a_bridge_that_never_answers_times_out_as_not_running() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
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

        let err = SocketBridgeClient::new(path)
            .with_read_timeout(Duration::from_millis(50))
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), NO_RUNNING_BRIDGE);
    }

    #[test]
    fn oversized_bridge_responses_are_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "result": {"padding": "x".repeat(256)},
            })
        });

        let err = SocketBridgeClient::new(path)
            .with_response_cap(64)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge response is too large");
    }

    #[test]
    fn a_bridge_is_error_result_becomes_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "result": {
                    "content": [{"type": "text", "text": "branch is bad"}],
                    "isError": true,
                },
            })
        });

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "branch is bad");
    }

    #[test]
    fn an_empty_is_error_result_uses_the_generic_failure() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "result": {
                    "content": [],
                    "isError": true,
                },
            })
        });

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge failed");
    }

    #[test]
    fn a_bridge_json_rpc_error_is_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "error": {"code": -32000, "message": "refused"},
            })
        });

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "refused");
    }

    #[test]
    fn a_json_rpc_error_without_a_message_uses_a_generic_message() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
                "error": {"code": -32000},
            })
        });

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge error");
    }

    #[test]
    fn invalid_bridge_json_is_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_raw_bridge(&path, |_request| b"not json\n".to_vec());

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge sent invalid JSON");
    }

    #[test]
    fn a_non_object_bridge_response_is_a_tool_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |_request| json!(["nope"]));

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge sent an invalid response");
    }

    #[test]
    fn a_missing_bridge_result_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"].clone(),
            })
        });

        let err = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap_err();
        server.join().unwrap();

        assert_eq!(err.message(), "skybox bridge returned no result");
    }

    #[test]
    fn success_response_round_trips_without_extra_bridges() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bridge.sock");
        let server = start_bridge(&path, |request| success_response(&request));

        let result = SocketBridgeClient::new(path)
            .call("open_pr", &json!({"repo": "/x"}))
            .unwrap();
        server.join().unwrap();

        assert_eq!(result["content"][0]["text"], "ok");
    }
}
