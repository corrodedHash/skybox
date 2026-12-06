//! `skybox-bridge` — the human-owned half of the agent capability bridge.
//!
//! The agent can edit an exported repository but must not hold a credential
//! that can push it. This process runs as *you*, listens on a Unix socket in
//! the shared coding root, and exposes a deliberately small verb set. The
//! sandbox side (`skybox-mcp`) is untrusted transport: it contains no policy
//! and no credential.
//!
//! The allowlist is derived from the kernel, not from a state file:
//!
//! * a repository is allowed only if it is under a live, idmapped bind mount
//!   below the coding root (mounting needs root; the agent has no
//!   capabilities);
//! * the mount's source must be owned by the expected uid (the export);
//! * the Git remote is snapshotted when `skybox` records the export, because
//!   `.git/config` is writable by the agent and therefore cannot pin the
//!   remote by itself.
//!
//! The verb set is `open_pr`, `edit_pr`, `list_issues`, `get_issue` and
//! `create_issue`.
//! Do not add `gh_api(args)` or `git(args)`: the agent already has arbitrary
//! execution *inside* the sandbox, and this process must not lend it arbitrary
//! execution *outside* it. Every string received here is untrusted: pass it as
//! argv, never through a shell, and cap its length.
//!
//! The wire protocol is newline-delimited JSON-RPC 2.0 over the socket; the
//! agent-side shim answers MCP `initialize`/`tools/list` itself and forwards
//! only `tools/call`.
//!
//! It replaces the earlier Python bridge; the messages are kept where a test or
//! a model may match on them. See `docs/architecture.md` and D12/D14.

#![forbid(unsafe_code)]

use std::any::Any;
use std::collections::BTreeSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fd::OwnedFd;
use rustix::fs::{mkdirat, openat, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{geteuid, Gid};
use serde_json::{json, Map, Value};
use skybox_egress::{EgressError, Output, GIT_TIMEOUT};
use skybox_policy::{
    branch_name_is_safe, check_git_identity, check_title, find_export_mount, find_issue_url,
    is_pull_request_url, normalize_path, parse_config_pairs, parse_github_remote,
    parse_issue_limit, parse_issue_number, parse_issue_state, parse_pr_number, pull_request_number,
    read_mountinfo, reject_local_url_rewrites, require_edit_field, resolve_export, text_value,
    validate_base_with_ref_check, validate_branch_with_ref_check, validate_granted_branch,
    CreateIssuePlan, GetIssuePlan, GithubSshRemote, IssueListPlan, Mount, OpenPrPlan, Refusal,
    UpdatePrPlan, MAX_BODY, MAX_BRANCH, MAX_REPO, MAX_TITLE, MAX_URL,
};
use skybox_proto::{
    error, parse_frame, read_frame, result, tool_failure, tool_success, write_frame,
};
use skybox_state::{PrRecord, PushRecord, State};
use skybox_types::limits::MAX_REQUEST;

const SOCKET_PREFIX: &str = "bridge-";
const SOCKET_SUFFIX: &str = ".sock";
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CHECK_REF_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_SLEEP: Duration = Duration::from_millis(200);

const USAGE: &str = "usage: skybox-bridge --socket <path> --allow-uid <uid> --allow-gid <gid> \
[--projects-root <path>] [--state-dir <path>] [--parent-pid <pid>]";

// ---------------------------------------------------------------------------
// Command line

/// The parsed command line. Hand-rolled: there are five options, and the
/// binary should not grow a dependency for them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Args {
    socket: PathBuf,
    allow_uid: u32,
    allow_gid: u32,
    projects_root: PathBuf,
    state_dir: Option<PathBuf>,
    parent_pid: i64,
}

fn main() -> std::process::ExitCode {
    let argv: Vec<OsString> = env::args_os().skip(1).collect();
    if argv.iter().any(|argument| {
        argument.as_os_str() == OsStr::new("-h") || argument.as_os_str() == OsStr::new("--help")
    }) {
        println!("{USAGE}");
        return std::process::ExitCode::SUCCESS;
    }
    match parse_args(&argv) {
        Ok(args) => match serve(&args) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("skybox-bridge: {message}");
                std::process::ExitCode::FAILURE
            }
        },
        Err(message) => {
            eprintln!("skybox-bridge: {message}");
            eprintln!("{USAGE}");
            std::process::ExitCode::from(2)
        }
    }
}

fn parse_args(argv: &[OsString]) -> Result<Args, String> {
    let mut socket: Option<PathBuf> = None;
    let mut allow_uid: Option<u32> = None;
    let mut allow_gid: Option<u32> = None;
    let mut projects_root: Option<PathBuf> = None;
    let mut state_dir: Option<PathBuf> = None;
    let mut parent_pid: i64 = 0;

    let mut index = 0;
    while index < argv.len() {
        let argument = &argv[index];
        // `--name=value` is accepted for UTF-8 options; a non-UTF-8 value can
        // still be passed as the next argument.
        let (name, inline) = match argument.to_str() {
            Some(text) if text.starts_with("--") && text.contains('=') => {
                let (name, value) = text.split_once('=').expect("contains '='");
                (name.to_owned(), Some(OsString::from(value)))
            }
            _ => (argument.to_string_lossy().into_owned(), None),
        };

        match name.as_str() {
            "--socket" => {
                socket = Some(PathBuf::from(take_value(&name, inline, argv, &mut index)?));
            }
            "--allow-uid" => {
                allow_uid = Some(parse_id(
                    &name,
                    &take_value(&name, inline, argv, &mut index)?,
                )?);
            }
            "--allow-gid" => {
                allow_gid = Some(parse_id(
                    &name,
                    &take_value(&name, inline, argv, &mut index)?,
                )?);
            }
            "--projects-root" => {
                projects_root = Some(PathBuf::from(take_value(&name, inline, argv, &mut index)?));
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(take_value(&name, inline, argv, &mut index)?));
            }
            "--parent-pid" => {
                let value = take_value(&name, inline, argv, &mut index)?;
                parent_pid = value
                    .to_str()
                    .ok_or_else(|| "argument --parent-pid: not a number".to_owned())?
                    .parse::<i64>()
                    .map_err(|_| "argument --parent-pid: not a number".to_owned())?;
            }
            other => return Err(format!("unrecognized argument: {other}")),
        }
        index += 1;
    }

    Ok(Args {
        socket: socket.ok_or_else(|| "the following argument is required: --socket".to_owned())?,
        allow_uid: allow_uid
            .ok_or_else(|| "the following argument is required: --allow-uid".to_owned())?,
        allow_gid: allow_gid
            .ok_or_else(|| "the following argument is required: --allow-gid".to_owned())?,
        projects_root: projects_root
            .unwrap_or_else(|| PathBuf::from(skybox_policy::DEFAULT_PROJECTS_ROOT)),
        state_dir,
        parent_pid,
    })
}

fn take_value(
    name: &str,
    inline: Option<OsString>,
    argv: &[OsString],
    index: &mut usize,
) -> Result<OsString, String> {
    if let Some(value) = inline {
        return Ok(value);
    }
    *index += 1;
    argv.get(*index)
        .cloned()
        .ok_or_else(|| format!("argument {name}: expected a value"))
}

fn parse_id(name: &str, value: &OsStr) -> Result<u32, String> {
    value
        .to_str()
        .ok_or_else(|| format!("argument {name}: not a number"))?
        .parse::<u32>()
        .map_err(|_| format!("argument {name}: not a number"))
}

// ---------------------------------------------------------------------------
// Server state

/// What one `open_pr` decision needs. The audit log and stderr log are passed
/// separately so a test can inject fakes without a socket or a mount table.
struct Context {
    projects_root: PathBuf,
    /// The agent uid (`--allow-uid`), used only for the `SO_PEERCRED` check.
    peer_uid: u32,
    /// The bridge's own uid, used for the export-source ownership check
    /// (D12: "filtered to sources owned by the bridge's uid").
    source_uid: u32,
    origins_fd: OwnedFd,
    mountinfo: PathBuf,
    /// Human-owned provenance and grants. `None` disables branch updates and
    /// `edit_pr`; `open_pr` and the issue verbs still work.
    state: Option<State>,
}

struct Audit {
    file: Option<File>,
}

impl Audit {
    fn new(file: File) -> Self {
        Self { file: Some(file) }
    }

    /// Append one JSON line. An audit write failure must never fail a call:
    /// the log is the human's record, not a second policy input.
    fn write(&mut self, record: Value) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let Value::Object(mut map) = record else {
            return;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        map.entry("time").or_insert_with(|| json!(now));
        let Ok(mut bytes) = serde_json::to_vec(&Value::Object(map)) else {
            return;
        };
        bytes.push(b'\n');
        let _ = file.write_all(&bytes);
    }
}

// ---------------------------------------------------------------------------
// Startup and socket validation

fn serve(args: &Args) -> Result<(), String> {
    let bridge_uid = geteuid().as_raw();
    let (socket_path, bridge_dir) = validate_socket_path(&args.socket, bridge_uid, args.allow_gid)?;
    let (dir_fd, origins_fd, audit_file) = open_state(&bridge_dir)?;

    let state = match args.state_dir.clone().or_else(skybox_state::default_dir) {
        Some(path) => match State::open_or_create(&path) {
            Ok(state) => Some(state),
            Err(err) => {
                let _ = writeln!(
                    io::stderr(),
                    "skybox-bridge: state directory unavailable ({err}); branch updates and edit_pr disabled"
                );
                None
            }
        },
        None => {
            let _ = writeln!(
                io::stderr(),
                "skybox-bridge: no state directory; branch updates and edit_pr disabled"
            );
            None
        }
    };

    let context = Context {
        projects_root: normalize_path(&args.projects_root),
        peer_uid: args.allow_uid,
        source_uid: bridge_uid,
        origins_fd,
        mountinfo: PathBuf::from(skybox_policy::mountinfo::DEFAULT_MOUNTINFO),
        state,
    };
    let mut audit = Audit::new(audit_file);
    let mut log = io::stderr();

    run_server(
        &context,
        &mut audit,
        &mut log,
        &socket_path,
        args.allow_uid,
        args.allow_gid,
        args.parent_pid,
    )?;

    // Keep the descriptor alive for the process lifetime, as the Python
    // bridge does: the origins directory is opened once at startup.
    drop(dir_fd);
    Ok(())
}

/// Resolve the socket path and check the bridge directory's identity.
///
/// The directory checks are the Python ones: a real directory, owned by the
/// bridge user, group `--allow-gid`, mode exactly 0750. A path the agent could
/// replace is not a trustworthy place for the socket or the origin records.
fn validate_socket_path(
    socket: &Path,
    bridge_uid: u32,
    allow_gid: u32,
) -> Result<(PathBuf, PathBuf), String> {
    let socket_path = if socket.is_absolute() {
        normalize_path(socket)
    } else {
        let cwd = env::current_dir().map_err(|err| err.to_string())?;
        normalize_path(&cwd.join(socket))
    };

    let name = socket_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    let pid = name
        .strip_prefix(SOCKET_PREFIX)
        .and_then(|rest| rest.strip_suffix(SOCKET_SUFFIX));
    let valid_name =
        pid.is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()));
    if !valid_name {
        return Err("socket must be named bridge-<pid>.sock".to_owned());
    }

    let bridge_dir = socket_path
        .parent()
        .ok_or_else(|| "socket must be named bridge-<pid>.sock".to_owned())?
        .to_path_buf();
    let metadata = fs::metadata(&bridge_dir)
        .map_err(|_| format!("bridge directory is missing: {}", bridge_dir.display()))?;
    if !metadata.is_dir() {
        return Err(format!(
            "bridge path is not a directory: {}",
            bridge_dir.display()
        ));
    }
    if metadata.uid() != bridge_uid {
        return Err("bridge directory is not owned by the bridge user".to_owned());
    }
    if metadata.gid() != allow_gid {
        return Err(
            "bridge directory must be group-owned by the agent's effective group".to_owned(),
        );
    }
    if metadata.mode() & 0o7777 != 0o750 {
        return Err("bridge directory must have mode 0750".to_owned());
    }

    Ok((socket_path, bridge_dir))
}

/// Open `origins/` (created 0700) and `audit.log` (0600, append) relative to
/// the bridge directory, both with `O_NOFOLLOW`.
fn open_state(bridge_dir: &Path) -> Result<(OwnedFd, OwnedFd, File), String> {
    let dir_fd = rustix::fs::open(
        bridge_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| format!("could not open the bridge directory: {err}"))?;

    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let origins_fd = match openat(&dir_fd, "origins", directory_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => {
            match mkdirat(&dir_fd, "origins", Mode::from_bits_truncate(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(err) => return Err(format!("could not open bridge state: {err}")),
            }
            openat(&dir_fd, "origins", directory_flags, Mode::empty())
                .map_err(|err| format!("could not open bridge state: {err}"))?
        }
        Err(err) => return Err(format!("could not open bridge state: {err}")),
    };

    let audit_fd = openat(
        &dir_fd,
        "audit.log",
        OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(|err| format!("could not open bridge state: {err}"))?;

    Ok((dir_fd, origins_fd, File::from(audit_fd)))
}

fn run_server(
    context: &Context,
    audit: &mut Audit,
    log: &mut dyn Write,
    socket_path: &Path,
    allow_uid: u32,
    allow_gid: u32,
    parent_pid: i64,
) -> Result<(), String> {
    let stop = Arc::new(AtomicBool::new(false));
    register_signals(&stop)?;

    let (listener, bound_inode) = bind_socket(socket_path, allow_gid)?;
    if let Err(err) = listener.set_nonblocking(true) {
        drop(listener);
        remove_if_same(socket_path, bound_inode);
        return Err(err.to_string());
    }
    let _ = writeln!(
        log,
        "listening on {} (uid {allow_uid})",
        socket_path.display()
    );

    accept_loop(
        &listener,
        context,
        audit,
        log,
        parent_pid,
        &stop,
        socket_path,
    );

    drop(listener);
    remove_if_same(socket_path, bound_inode);
    Ok(())
}

fn bind_socket(socket_path: &Path, allow_gid: u32) -> Result<(UnixListener, u64), String> {
    match fs::remove_file(socket_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("could not remove the stale socket: {err}")),
    }

    let listener = UnixListener::bind(socket_path).map_err(|err| err.to_string())?;
    let inode = match fs::metadata(socket_path) {
        Ok(metadata) => metadata.ino(),
        Err(err) => {
            drop(listener);
            let _ = fs::remove_file(socket_path);
            return Err(err.to_string());
        }
    };
    if let Err(err) = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o660)) {
        drop(listener);
        let _ = fs::remove_file(socket_path);
        return Err(err.to_string());
    }
    if let Err(err) = rustix::fs::chown(socket_path, None, Some(Gid::from_raw(allow_gid))) {
        drop(listener);
        let _ = fs::remove_file(socket_path);
        return Err(err.to_string());
    }
    Ok((listener, inode))
}

/// Unlink the socket on exit only if the path still names the inode we bound.
fn remove_if_same(socket_path: &Path, inode: u64) {
    if fs::metadata(socket_path)
        .map(|metadata| metadata.ino() == inode)
        .unwrap_or(false)
    {
        let _ = fs::remove_file(socket_path);
    }
}

fn register_signals(stop: &Arc<AtomicBool>) -> Result<(), String> {
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(stop))
            .map_err(|err| format!("could not install a signal handler: {err}"))?;
    }
    Ok(())
}

fn accept_loop(
    listener: &UnixListener,
    context: &Context,
    audit: &mut Audit,
    log: &mut dyn Write,
    parent_pid: i64,
    stop: &AtomicBool,
    socket_path: &Path,
) {
    while !stop.load(Ordering::Relaxed) {
        if !parent_alive(parent_pid) {
            let _ = writeln!(log, "skybox client exited; stopping");
            break;
        }
        match listener.accept() {
            Ok((stream, _address)) => {
                let served = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    serve_connection(context, audit, log, stream)
                }));
                match served {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        if !is_normal_disconnect(&err) {
                            let _ = writeln!(log, "connection error: {err}");
                        }
                    }
                    Err(payload) => {
                        let _ = writeln!(
                            log,
                            "connection error:\n{}",
                            panic_message(payload.as_ref())
                        );
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => thread::sleep(ACCEPT_SLEEP),
            Err(err) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = writeln!(log, "accept error: {err}");
                thread::sleep(ACCEPT_SLEEP);
            }
        }
    }
    if stop.load(Ordering::Relaxed) {
        let _ = writeln!(log, "signal received; stopping ({})", socket_path.display());
    }
}

fn is_normal_disconnect(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock
    )
}

/// True while the `skybox` client that started this bridge is alive.
///
/// The bridge is started with `setsid`, so it is reparented to init and cannot
/// use `getppid()`. Watching the recorded PID keeps the default lifetime
/// session-bound; `--parent-pid 0` disables the check for a systemd user unit.
fn parent_alive(pid: i64) -> bool {
    if pid <= 1 {
        return true;
    }
    fs::metadata(Path::new("/proc").join(pid.to_string())).is_ok()
}

// ---------------------------------------------------------------------------
// One connection

fn serve_connection(
    context: &Context,
    audit: &mut Audit,
    log: &mut dyn Write,
    stream: UnixStream,
) -> io::Result<()> {
    let peer = match rustix::net::sockopt::socket_peercred(&stream) {
        Ok(peer) => peer,
        Err(err) => {
            let _ = writeln!(
                log,
                "rejected peer uid None; expected {} ({err})",
                context.peer_uid
            );
            return Ok(());
        }
    };
    if peer.uid.as_raw() != context.peer_uid {
        let _ = writeln!(
            log,
            "rejected peer uid {}; expected {}",
            peer.uid.as_raw(),
            context.peer_uid
        );
        return Ok(());
    }

    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(READ_TIMEOUT))?;

    let frame = {
        let mut reader = BufReader::new(&stream);
        read_frame(&mut reader, MAX_REQUEST)?
    };

    let response = match decode_frame(frame.as_deref()) {
        Ok(request) => handle_request(context, audit, log, &request),
        Err(response) => Some(response),
    };

    if let Some(response) = response {
        let mut writer = &stream;
        write_frame(&mut writer, &response)?;
    }
    Ok(())
}

/// Turn one frame into a request or the JSON-RPC error the Python bridge
/// sends for it. Kept separate from dispatch so the framing rules are testable
/// without a socket.
fn decode_frame(frame: Option<&[u8]>) -> Result<Value, Value> {
    match frame {
        Some(frame) if frame.len() > MAX_REQUEST => {
            Err(error(None, -32600, "request too large", None))
        }
        Some(frame) => parse_frame(frame).map_err(|_| error(None, -32700, "parse error", None)),
        None => Err(error(None, -32700, "parse error", None)),
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC and the capability call

/// A refused capability call, or a bug in the bridge. The distinction matters
/// only for the audit record and the message shown to the agent.
enum CapabilityError {
    Refused(Refusal),
    Internal { kind: &'static str, detail: String },
}

impl CapabilityError {
    fn internal(kind: &'static str, detail: impl Into<String>) -> Self {
        Self::Internal {
            kind,
            detail: detail.into(),
        }
    }
}

impl From<Refusal> for CapabilityError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// Answer one JSON-RPC message. `None` means "notification: no response".
fn handle_request(
    context: &Context,
    audit: &mut Audit,
    log: &mut dyn Write,
    request: &Value,
) -> Option<Value> {
    let mut call = |name: &str, arguments: &Value| {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| match name {
            "open_pr" => open_pr(context, arguments),
            "edit_pr" => edit_pr(context, arguments),
            "list_issues" => list_issues(context, arguments),
            "get_issue" => get_issue(context, arguments),
            "create_issue" => create_issue(context, arguments),
            _ => Err(Refusal::refused("capability is not implemented").into()),
        }));
        match result {
            Ok(result) => result,
            Err(payload) => Err(CapabilityError::internal(
                "panic",
                panic_message(payload.as_ref()),
            )),
        }
    };
    handle_request_with(request, audit, log, &mut call)
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic".to_owned()
    }
}

/// The dispatch half, with the capability implementation injected.
fn handle_request_with(
    request: &Value,
    audit: &mut Audit,
    log: &mut dyn Write,
    call: &mut dyn FnMut(&str, &Value) -> Result<Value, CapabilityError>,
) -> Option<Value> {
    let Some(request) = request.as_object() else {
        return Some(error(None, -32600, "invalid request", None));
    };
    if !request.contains_key("id") {
        // Notification: initialized/cancelled/progress need no answer.
        return None;
    }
    let id = request.get("id");
    let method = request.get("method");

    match method.and_then(Value::as_str) {
        Some("ping") => return Some(result(id, json!({}))),
        Some("tools/call") => {}
        _ => {
            return Some(error(
                id,
                -32601,
                &format!("method not found: {}", method_label(method)),
                None,
            ));
        }
    }

    let Some(params) = request.get("params").and_then(Value::as_object) else {
        return Some(error(id, -32602, "params must be an object", None));
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Some(error(id, -32602, "unknown tool", None));
    };
    if skybox_types::find(name).is_none() {
        return Some(error(id, -32602, "unknown tool", None));
    }
    let Some(arguments) = params.get("arguments").filter(|value| value.is_object()) else {
        return Some(error(id, -32602, "arguments must be an object", None));
    };

    match call(name, arguments) {
        Ok(payload) => {
            audit.write(audit_success(name, arguments, &payload));
            Some(tool_success(id, &payload))
        }
        Err(CapabilityError::Refused(refusal)) => {
            audit.write(audit_refusal(name, arguments, &refusal));
            if refusal.is_not_exported() {
                // The shim understands this marker and tries the next bridge:
                // another session may own the requested repository.
                Some(error(
                    id,
                    -32000,
                    &refusal.message,
                    Some(json!({"skybox": "not-exported"})),
                ))
            } else {
                Some(tool_failure(id, &refusal.message))
            }
        }
        Err(CapabilityError::Internal { kind, detail }) => {
            audit.write(audit_internal(name, kind));
            let _ = writeln!(log, "unexpected error:\n{detail}");
            Some(tool_failure(
                id,
                "skybox bridge internal error; see the bridge log",
            ))
        }
    }
}

/// Audit fields copied (bounded) from the request. The body is deliberately
/// absent: it can be large, and the title identifies the call.
const AUDIT_ARGUMENTS: &[(&str, usize)] = &[
    ("repo", MAX_REPO),
    ("branch", MAX_BRANCH),
    ("base", MAX_BRANCH),
    ("title", MAX_TITLE),
    ("state", 16),
];

fn audit_record(ok: bool, tool: &str, arguments: &Value) -> Map<String, Value> {
    let mut record = Map::new();
    record.insert("ok".to_owned(), json!(ok));
    record.insert("tool".to_owned(), json!(tool));
    for (key, limit) in AUDIT_ARGUMENTS {
        if let Some(value) = arguments.get(*key) {
            record.insert((*key).to_owned(), json!(audit_field(Some(value), *limit)));
        }
    }
    for key in ["limit", "number"] {
        if let Some(value) = arguments.get(key) {
            match value.as_u64() {
                Some(number) => {
                    record.insert(key.to_owned(), json!(number));
                }
                None => {
                    record.insert(key.to_owned(), json!(audit_field(Some(value), 32)));
                }
            }
        }
    }
    record
}

fn audit_success(tool: &str, arguments: &Value, payload: &Value) -> Value {
    let mut record = audit_record(true, tool, arguments);
    if let Some(url) = payload.get("url") {
        record.insert("url".to_owned(), json!(audit_field(Some(url), MAX_URL)));
    }
    Value::Object(record)
}

fn audit_refusal(tool: &str, arguments: &Value, refusal: &Refusal) -> Value {
    let kind = if refusal.is_not_exported() {
        "not-exported"
    } else {
        "error"
    };
    let mut record = audit_record(false, tool, arguments);
    record.insert("kind".to_owned(), json!(kind));
    record.insert(
        "error".to_owned(),
        json!(truncate_chars(&refusal.message, 500)),
    );
    Value::Object(record)
}

fn audit_internal(tool: &str, kind: &'static str) -> Value {
    json!({"ok": false, "tool": tool, "kind": "internal", "error": kind})
}

/// Python's `repr` of the `method` field, as used in `method not found: ...`.
fn method_label(method: Option<&Value>) -> String {
    match method {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(text)) => format!("'{text}'"),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => other.to_string(),
    }
}

/// Python's `str(...)` for an audit field, bounded by characters.
fn audit_field(value: Option<&Value>, limit: usize) -> String {
    let text = match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => other.to_string(),
    };
    truncate_chars(&text, limit)
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// ---------------------------------------------------------------------------
// `open_pr`

fn reject_unknown(arguments: &Map<String, Value>, known: &[&str]) -> Result<(), Refusal> {
    let unknown: BTreeSet<&str> = arguments
        .keys()
        .map(String::as_str)
        .filter(|key| !known.contains(key))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = unknown.into_iter().collect();
    Err(Refusal::refused(format!(
        "unknown argument(s): {}",
        names.join(", ")
    )))
}

fn repo_argument(arguments: &Map<String, Value>) -> Result<String, Refusal> {
    let repo = text_value(
        arguments.get("repo").unwrap_or(&Value::Null),
        "repo",
        MAX_REPO,
    )?;
    if !repo.starts_with('/') {
        return Err(Refusal::refused("repo must be an absolute agent-side path"));
    }
    Ok(repo)
}

/// The host paths behind an export and the remote `skybox` recorded for it.
struct ResolvedExport {
    source_root: PathBuf,
    source: PathBuf,
    recorded: String,
    mounts: Vec<Mount>,
}

/// Resolve the agent-side path through the live mount table and read the
/// recorded origin. The recorded value, not `.git/config`, is the remote every
/// capability uses.
fn resolve_recorded(context: &Context, repo: &str) -> Result<ResolvedExport, CapabilityError> {
    let mounts = read_mountinfo(&context.mountinfo)
        .map_err(|err| CapabilityError::internal("OSError", err.to_string()))?;
    let repo_path = Path::new(repo);
    let (source_root, source) = resolve_export(
        repo_path,
        &context.projects_root,
        &mounts,
        context.source_uid,
    )?;
    let mount = find_export_mount(repo_path, &context.projects_root, &mounts)?;
    let key = mount
        .mountpoint
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    let recorded = read_recorded_origin(&context.origins_fd, key, &source_root)?;
    Ok(ResolvedExport {
        source_root,
        source,
        recorded,
        mounts,
    })
}

fn open_pr(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "branch", "base", "title", "body"])?;

    let repo = repo_argument(arguments)?;
    let branch = text_value(
        arguments.get("branch").unwrap_or(&Value::Null),
        "branch",
        MAX_BRANCH,
    )?;
    let requested_base = match arguments.get("base") {
        Some(value) => Some(text_value(value, "base", MAX_BRANCH)?),
        None => None,
    };
    let title = text_value(
        arguments.get("title").unwrap_or(&Value::Null),
        "title",
        MAX_TITLE,
    )?;
    let body = text_value(
        arguments.get("body").unwrap_or(&Value::Null),
        "body",
        MAX_BODY,
    )?;
    check_title(&title)?;

    let resolved = resolve_recorded(context, &repo)?;
    let source_root = resolved.source_root;
    let source = resolved.source;
    let recorded = resolved.recorded;
    let mounts = resolved.mounts;

    let top_raw = git_out(&source, &["rev-parse", "--show-toplevel"])?;
    let top_path = Path::new(&top_raw);
    let common_raw = git_out(
        top_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let gitdir_raw = git_out(
        top_path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    let top = check_git_identity(
        top_path,
        Path::new(&common_raw),
        Path::new(&gitdir_raw),
        &source_root,
        &context.projects_root,
        &mounts,
        context.source_uid,
    )?;

    // The remote is snapshotted at export time. `.git/config` is inside the
    // export, so the agent can edit it; the record is in a human-owned
    // directory the agent cannot write.
    let current = git_capture(&top, &["config", "--get-all", "remote.origin.url"])?;
    if !current.success() {
        return Err(Refusal::refused("the repository has no origin remote").into());
    }
    let urls: Vec<&str> = current
        .stdout
        .lines()
        .filter(|line| !line.is_empty())
        .collect();
    if urls.len() != 1 {
        return Err(Refusal::refused("the repository has more than one origin URL").into());
    }
    if urls[0] != recorded {
        return Err(Refusal::refused(
            "remote.origin.url changed since the export; re-run `skybox`",
        )
        .into());
    }
    reject_local_url_rewrites(&trusted_url_rewrites(&top)?, &effective_url_rewrites(&top)?)?;

    let expanded = git_capture(&top, &["remote", "get-url", "origin"])?;
    if !expanded.success() {
        return Err(
            Refusal::refused(format!("could not resolve origin: {}", expanded.detail())).into(),
        );
    }
    let remote = parse_github_remote(expanded.stdout.trim())?;

    // Check for a working gh credential before the push, so a successful push
    // is not left without a pull request.
    match skybox_egress::auth_status() {
        Ok(output) if output.success() => {}
        Ok(_) => {
            return Err(Refusal::refused(
                "gh is not authenticated for github.com; run `gh auth login` as yourself",
            )
            .into());
        }
        Err(EgressError::GhMissing) => {
            return Err(Refusal::refused(
                "gh is not installed; install github-cli to use GitHub capabilities",
            )
            .into());
        }
        Err(err) => return Err(Refusal::refused(err.to_string()).into()),
    }

    let default = remote_default_branch(&top, &remote)?;
    // Reject a malformed ref before any remote probe uses it. The prefix rule
    // is applied later, after a grant can exempt the branch from it.
    let ref_check = match skybox_egress::git(
        &top,
        &["check-ref-format", "--branch", branch.as_str()],
        None,
        CHECK_REF_TIMEOUT,
    ) {
        Ok(output) => output.success(),
        Err(err) => return Err(Refusal::refused(err.to_string()).into()),
    };
    if !ref_check {
        return Err(Refusal::refused(format!("invalid branch name: {branch:?}")).into());
    }
    if branch == default {
        return Err(Refusal::refused("refusing to push to the default branch").into());
    }

    // Is the branch already on the remote? A new branch is the bridge's to
    // create. An existing one is an update, allowed only when its head is the
    // commit the bridge last pushed or when the human granted its PR. This
    // probe comes before validation so a granted branch can skip the agent
    // prefix rule; the push decision is re-read under the lock below.
    let head_listing = skybox_egress::ls_remote_branch_at(&top, &remote, &branch)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !head_listing.success() {
        return Err(Refusal::refused(format!(
            "could not read the remote: {}",
            head_listing.detail()
        ))
        .into());
    }
    let head_sha = remote_head(&head_listing, &branch);
    let recorded_push = context
        .state
        .as_ref()
        .and_then(|state| state.read_push(&remote.owner, &remote.repo, &branch));
    let bridge_owned_early = head_sha.as_deref().is_some_and(|sha| {
        recorded_push
            .as_ref()
            .is_some_and(|record| record.sha == sha)
    });
    let grant = if head_sha.is_some() && !bridge_owned_early {
        granted_pr(context, &remote, &branch, requested_base.as_deref())?
    } else {
        None
    };

    let base = match &requested_base {
        Some(base) => {
            if let Some(grant) = &grant {
                if grant.base != *base {
                    return Err(Refusal::refused(format!(
                        "the granted pull request targets {}; pass base {}",
                        grant.base, grant.base
                    ))
                    .into());
                }
            }
            let ref_check = match skybox_egress::git(
                &top,
                &["check-ref-format", "--branch", base.as_str()],
                None,
                CHECK_REF_TIMEOUT,
            ) {
                Ok(output) => output.success(),
                Err(err) => return Err(Refusal::refused(err.to_string()).into()),
            };
            validate_base_with_ref_check(base, &branch, ref_check)?;
            base.clone()
        }
        None => match &grant {
            Some(grant) => {
                // The base came from `gh`, but keep it a safe argv element and
                // reject a PR whose base equals its head.
                validate_base_with_ref_check(&grant.base, &branch, true)?;
                grant.base.clone()
            }
            None => default.clone(),
        },
    };
    if grant.is_some() {
        validate_granted_branch(&branch, &base, &default, true)?;
    } else {
        validate_branch_with_ref_check(&branch, &base, true)?;
    }

    let commit = git_out(
        &top,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )?;

    let plan = OpenPrPlan {
        source_root,
        source,
        top,
        remote,
        branch,
        base,
        commit,
        title,
        body,
    };

    // A base is only a target: it is never pushed. An explicit one must
    // already exist on the recorded remote, so a typo or a stack whose parent
    // was not pushed yet fails before the head branch leaves the machine.
    if requested_base.is_some() {
        let listing = skybox_egress::ls_remote_branch(&plan, &plan.base)
            .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
        if !listing.success() {
            return Err(Refusal::refused(format!(
                "could not read the remote: {}",
                listing.detail()
            ))
            .into());
        }
        if remote_head(&listing, &plan.base).is_none() {
            return Err(Refusal::refused(format!(
                "base branch does not exist on the remote: {}",
                plan.base
            ))
            .into());
        }
    }

    // Serialize the read-push-write sequence for this branch. Without the
    // state directory an existing remote branch cannot be proven to be ours,
    // so only a new branch is allowed.
    let _push_lock = match context.state.as_ref() {
        Some(state) => Some(
            state
                .lock_push(&plan.remote.owner, &plan.remote.repo, &plan.branch)
                .map_err(|err| CapabilityError::internal("state", err.to_string()))?,
        ),
        None => None,
    };

    let listing = skybox_egress::ls_remote(&plan)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !listing.success() {
        return Err(
            Refusal::refused(format!("could not read the remote: {}", listing.detail())).into(),
        );
    }
    let remote_sha = remote_head(&listing, &plan.branch);
    let record_matches = remote_sha.as_deref().is_some_and(|sha| {
        context
            .state
            .as_ref()
            .and_then(|state| state.read_push(&plan.remote.owner, &plan.remote.repo, &plan.branch))
            .is_some_and(|record| record.sha == sha)
    });
    // Re-read the grant under the lock: a revocation between the early probe
    // and the push must stop the push.
    let grant_matches = grant.as_ref().is_some_and(|grant| {
        context.state.as_ref().is_some_and(|state| {
            state.is_allowed(&plan.remote.owner, &plan.remote.repo, grant.number)
        })
    });
    // A branch the bridge created is ours to update and record. A granted
    // human branch is not: the grant stays the only gate, so revoking it stops
    // future pushes.
    let bridge_owned = record_matches || remote_sha.is_none();

    let mut pushed = false;
    if let Some(remote_sha) = &remote_sha {
        if *remote_sha != plan.commit {
            if !record_matches && !grant_matches {
                return Err(Refusal::refused(
                    "branch already exists on the remote at a different commit; \
                     the bridge only updates branches it pushed or you granted",
                )
                .into());
            }
            let update = skybox_egress::push(&plan)
                .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
            if !update.success() {
                return Err(
                    Refusal::refused(format!("git push failed: {}", update.detail())).into(),
                );
            }
            pushed = true;
        }
    } else {
        let create = skybox_egress::push(&plan)
            .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
        if !create.success() {
            return Err(Refusal::refused(format!("git push failed: {}", create.detail())).into());
        }
        pushed = true;
    }

    if pushed && bridge_owned {
        write_push_record(context, &plan);
    }
    let ours = bridge_owned;

    if let Ok(existing) = skybox_egress::pr_list(&plan) {
        if existing.success() {
            let rows: Value =
                serde_json::from_str(&existing.stdout).unwrap_or_else(|_| Value::Array(Vec::new()));
            if let Some(url) = rows
                .get(0)
                .and_then(|row| row.get("url"))
                .and_then(Value::as_str)
            {
                if is_pull_request_url(url) {
                    if ours {
                        record_pr(context, &plan, url);
                    }
                    return Ok(json!({"url": url}));
                }
            }
        }
    }

    // A granted branch already has its PR. If it is no longer open (a race, or
    // it was closed between the grant probe and here), do not create a second
    // PR from the human's branch.
    if grant.is_some() && !ours {
        return Err(Refusal::refused(
            "the granted pull request is not open; reopen it or grant another PR",
        )
        .into());
    }

    let created = skybox_egress::pr_create(&plan)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !created.success() {
        return Err(Refusal::refused(format!("gh pr create failed: {}", created.detail())).into());
    }
    let combined = format!("{}\n{}", created.stdout, created.stderr);
    let url = combined
        .lines()
        .rev()
        .find_map(skybox_policy::find_pull_request_url);
    match url {
        Some(url) => {
            record_pr(context, &plan, &url);
            Ok(json!({"url": url}))
        }
        None => Err(Refusal::refused("gh pr create did not print a pull-request URL").into()),
    }
}

/// The SHA of `branch` in a `git ls-remote --heads` listing, if present.
fn remote_head(listing: &Output, branch: &str) -> Option<String> {
    let reference = format!("refs/heads/{branch}");
    listing.stdout.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name == reference).then(|| sha.trim().to_owned())
    })
}

/// An open PR whose head is the requested branch and whose number the human
/// granted.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GrantedPr {
    number: u64,
    base: String,
}

/// Resolve a branch to a granted open PR. The PR's base is authoritative when
/// the caller omitted `base`; if the caller named one, it must match.
fn granted_pr(
    context: &Context,
    remote: &GithubSshRemote,
    branch: &str,
    requested_base: Option<&str>,
) -> Result<Option<GrantedPr>, CapabilityError> {
    let Some(state) = context.state.as_ref() else {
        return Ok(None);
    };
    let output = skybox_egress::pr_list_head(remote, branch)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !output.success() {
        return Err(Refusal::refused(format!(
            "could not read the pull requests for this branch: {}",
            output.detail()
        ))
        .into());
    }
    let rows: Value = serde_json::from_str(&output.stdout)
        .map_err(|_| Refusal::refused("gh pr list did not return JSON"))?;
    let mut granted = Vec::new();
    for row in rows.as_array().into_iter().flatten() {
        let (Some(number), Some(base)) = (
            row.get("number").and_then(Value::as_u64),
            row.get("baseRefName").and_then(Value::as_str),
        ) else {
            continue;
        };
        if row.get("isCrossRepository").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if state.is_allowed(&remote.owner, &remote.repo, number) {
            granted.push(GrantedPr {
                number,
                base: base.to_owned(),
            });
        }
    }
    if granted.is_empty() {
        return Ok(None);
    }

    if let Some(requested) = requested_base {
        if let Some(pr) = granted.iter().find(|pr| pr.base.as_str() == requested) {
            return Ok(Some(pr.clone()));
        }
        let bases = granted
            .iter()
            .map(|pr| pr.base.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Refusal::refused(format!(
            "the granted pull request targets {bases}; pass one of those as base"
        ))
        .into());
    }

    let mut bases: Vec<&str> = granted.iter().map(|pr| pr.base.as_str()).collect();
    bases.sort_unstable();
    bases.dedup();
    if bases.len() == 1 {
        Ok(Some(granted.remove(0)))
    } else {
        Err(Refusal::refused(format!(
            "several granted pull requests for this branch target different bases ({}); pass base",
            bases.join(", ")
        ))
        .into())
    }
}

/// Remember the commit the bridge pushed for this branch, preserving the PR
/// fields an earlier call recorded. A failed write fails safe: the next update
/// sees a stale record and refuses rather than rewriting an unproven branch.
fn write_push_record(context: &Context, plan: &OpenPrPlan) {
    let Some(state) = context.state.as_ref() else {
        return;
    };
    let existing = state.read_push(&plan.remote.owner, &plan.remote.repo, &plan.branch);
    let record = PushRecord {
        owner: plan.remote.owner.clone(),
        repo: plan.remote.repo.clone(),
        branch: plan.branch.clone(),
        sha: plan.commit.clone(),
        number: existing.as_ref().and_then(|record| record.number),
        base: Some(plan.base.clone()),
        url: existing.and_then(|record| record.url),
    };
    let _ = state.write_push(&record);
}

/// Record the PR the bridge created or found, so `edit_pr` can recognize it.
fn record_pr(context: &Context, plan: &OpenPrPlan, url: &str) {
    let Some(state) = context.state.as_ref() else {
        return;
    };
    let Some(number) = pull_request_number(url) else {
        return;
    };
    let record = PrRecord {
        owner: plan.remote.owner.clone(),
        repo: plan.remote.repo.clone(),
        number,
        head: plan.branch.clone(),
        base: plan.base.clone(),
        url: url.to_owned(),
    };
    let _ = state.write_pr(&record);

    if let Some(mut push) = state.read_push(&plan.remote.owner, &plan.remote.repo, &plan.branch) {
        push.number = Some(number);
        push.base = Some(plan.base.clone());
        push.url = Some(url.to_owned());
        let _ = state.write_push(&push);
    }
}

// ---------------------------------------------------------------------------
// `edit_pr`

fn edit_pr(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "number", "title", "body", "base"])?;

    let repo = repo_argument(arguments)?;
    let number = parse_pr_number(arguments.get("number").unwrap_or(&Value::Null))?;
    let title = match arguments.get("title") {
        Some(value) => {
            let title = text_value(value, "title", MAX_TITLE)?;
            check_title(&title)?;
            Some(title)
        }
        None => None,
    };
    let body = match arguments.get("body") {
        Some(value) => Some(text_value(value, "body", MAX_BODY)?),
        None => None,
    };
    let base = match arguments.get("base") {
        Some(value) => Some(text_value(value, "base", MAX_BRANCH)?),
        None => None,
    };
    require_edit_field(title.is_some(), body.is_some(), base.is_some())?;

    let resolved = resolve_recorded(context, &repo)?;
    let remote = parse_github_remote(&resolved.recorded)?;

    // The base probe runs `git`, so use the same git-identity checks as
    // `open_pr`: the repository storage must be inside the export. The edit
    // itself is `gh pr edit --repo <recorded slug>`, never a git write.
    let top_raw = git_out(&resolved.source, &["rev-parse", "--show-toplevel"])?;
    let top_path = Path::new(&top_raw);
    let common_raw = git_out(
        top_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let gitdir_raw = git_out(
        top_path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    )?;
    let top = check_git_identity(
        top_path,
        Path::new(&common_raw),
        Path::new(&gitdir_raw),
        &resolved.source_root,
        &context.projects_root,
        &resolved.mounts,
        context.source_uid,
    )?;
    // Reject a repo-local `url.*` rewrite so the `ls-remote` probe cannot be
    // pointed somewhere else.
    reject_local_url_rewrites(&trusted_url_rewrites(&top)?, &effective_url_rewrites(&top)?)?;
    let Some(state) = context.state.as_ref() else {
        return Err(Refusal::refused(
            "the capability state directory is unavailable; restart `skybox --bridge`",
        )
        .into());
    };

    // Provenance: a PR the bridge opened, or one the human explicitly granted.
    // The number alone is not enough; the repository comes from the recorded
    // remote, so the grant cannot be pointed at another repository.
    let record = state.read_pr(&remote.owner, &remote.repo, number);
    let allowed = state.is_allowed(&remote.owner, &remote.repo, number);
    if record.is_none() && !allowed {
        return Err(Refusal::refused(format!(
            "pull request #{number} was not opened by the bridge; the human can allow it \
             with `skybox allow-pr {number}`"
        ))
        .into());
    }

    let viewed = skybox_egress::pr_view(&remote, number)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !viewed.success() {
        return Err(Refusal::refused(format!("gh pr view failed: {}", viewed.detail())).into());
    }
    let info: Value = serde_json::from_str(&viewed.stdout)
        .map_err(|_| Refusal::refused("gh pr view did not return JSON"))?;
    let state_name = info
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if state_name != "OPEN" {
        return Err(Refusal::refused("pull request is not open").into());
    }
    if info.get("isCrossRepository").and_then(Value::as_bool) == Some(true) {
        return Err(Refusal::refused(
            "pull request comes from a fork; the bridge only edits same-repository pull requests",
        )
        .into());
    }
    let head = info
        .get("headRefName")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::refused("gh pr view did not return a head branch"))?
        .to_owned();
    let url = info
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::refused("gh pr view did not return a URL"))?;
    if !is_pull_request_url(url) {
        return Err(Refusal::refused("gh pr view returned an invalid pull-request URL").into());
    }
    if let Some(record) = &record {
        if record.head != head {
            return Err(Refusal::refused(
                "the pull request head changed since the bridge opened it",
            )
            .into());
        }
    }

    if let Some(base) = &base {
        let ref_check = match skybox_egress::git(
            &top,
            &["check-ref-format", "--branch", base.as_str()],
            None,
            CHECK_REF_TIMEOUT,
        ) {
            Ok(output) => output.success(),
            Err(err) => return Err(Refusal::refused(err.to_string()).into()),
        };
        validate_base_with_ref_check(base, &head, ref_check)?;
        let listing = skybox_egress::ls_remote_branch_at(&top, &remote, base)
            .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
        if !listing.success() {
            return Err(Refusal::refused(format!(
                "could not read the remote: {}",
                listing.detail()
            ))
            .into());
        }
        let reference = format!("refs/heads/{base}");
        let exists = listing.stdout.lines().any(|line| {
            line.split_once('\t')
                .is_some_and(|(_, name)| name.trim() == reference)
        });
        if !exists {
            return Err(Refusal::refused(format!(
                "base branch does not exist on the remote: {base}"
            ))
            .into());
        }
    }

    let plan = UpdatePrPlan {
        remote,
        number,
        title,
        body,
        base,
    };
    let edited = skybox_egress::pr_edit(&plan)
        .map_err(|err| CapabilityError::Refused(Refusal::refused(err.to_string())))?;
    if !edited.success() {
        return Err(Refusal::refused(format!("gh pr edit failed: {}", edited.detail())).into());
    }

    if let Some(mut record) = record {
        if let Some(base) = &plan.base {
            record.base = base.clone();
        }
        record.url = url.to_owned();
        let _ = state.write_pr(&record);
    }
    Ok(json!({"number": number, "url": url}))
}

// ---------------------------------------------------------------------------
// Issue reads and creation

fn list_issues(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "state", "limit"])?;

    let repo = repo_argument(arguments)?;
    let state = parse_issue_state(arguments.get("state"))?;
    let limit = parse_issue_limit(arguments.get("limit"))?;

    let resolved = resolve_recorded(context, &repo)?;
    let remote = parse_github_remote(&resolved.recorded)?;
    let plan = IssueListPlan {
        remote,
        state,
        limit,
    };
    let output =
        skybox_egress::issue_list(&plan).map_err(|err| Refusal::refused(err.to_string()))?;
    if !output.success() {
        return Err(Refusal::refused(format!("gh issue list failed: {}", output.detail())).into());
    }
    let issues: Value = serde_json::from_str(&output.stdout)
        .map_err(|_| Refusal::refused("gh issue list did not return JSON"))?;
    if !issues.is_array() {
        return Err(Refusal::refused("gh issue list did not return a JSON array").into());
    }
    Ok(json!({"issues": issues}))
}

fn get_issue(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "number"])?;

    let repo = repo_argument(arguments)?;
    let number = parse_issue_number(arguments.get("number").unwrap_or(&Value::Null))?;

    let resolved = resolve_recorded(context, &repo)?;
    let remote = parse_github_remote(&resolved.recorded)?;
    let plan = GetIssuePlan { remote, number };
    let output =
        skybox_egress::issue_view(&plan).map_err(|err| Refusal::refused(err.to_string()))?;
    if !output.success() {
        return Err(Refusal::refused(format!("gh issue view failed: {}", output.detail())).into());
    }
    let issue: Value = serde_json::from_str(&output.stdout)
        .map_err(|_| Refusal::refused("gh issue view did not return JSON"))?;
    if !issue.is_object() {
        return Err(Refusal::refused("gh issue view did not return a JSON object").into());
    }
    Ok(json!({"issue": issue}))
}

fn create_issue(context: &Context, arguments: &Value) -> Result<Value, CapabilityError> {
    let Some(arguments) = arguments.as_object() else {
        return Err(Refusal::refused("arguments must be an object").into());
    };
    reject_unknown(arguments, &["repo", "title", "body"])?;

    let repo = repo_argument(arguments)?;
    let title = text_value(
        arguments.get("title").unwrap_or(&Value::Null),
        "title",
        MAX_TITLE,
    )?;
    check_title(&title)?;
    let body = text_value(
        arguments.get("body").unwrap_or(&Value::Null),
        "body",
        MAX_BODY,
    )?;

    let resolved = resolve_recorded(context, &repo)?;
    let remote = parse_github_remote(&resolved.recorded)?;
    let plan = CreateIssuePlan {
        remote,
        title,
        body,
    };
    let output =
        skybox_egress::issue_create(&plan).map_err(|err| Refusal::refused(err.to_string()))?;
    if !output.success() {
        return Err(
            Refusal::refused(format!("gh issue create failed: {}", output.detail())).into(),
        );
    }
    let combined = format!("{}\n{}", output.stdout, output.stderr);
    match find_issue_url(&combined) {
        Some(url) => Ok(json!({"url": url})),
        None => Err(Refusal::refused("gh issue create did not print an issue URL").into()),
    }
}

/// The remote's default branch, from `git ls-remote --symref <remote> HEAD`.
/// The local `origin/HEAD` is inside the export and therefore agent-writable;
/// "never push the default branch" needs the remote's answer.
fn remote_default_branch(top: &Path, remote: &GithubSshRemote) -> Result<String, Refusal> {
    let output = skybox_egress::ls_remote_default(top, remote)
        .map_err(|err| Refusal::refused(err.to_string()))?;
    if !output.success() {
        return Err(Refusal::refused(format!(
            "could not read the remote: {}",
            output.detail()
        )));
    }
    output
        .stdout
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix("ref: refs/heads/")?;
            let (name, target) = rest.split_once('\t')?;
            (target.trim() == "HEAD" && branch_name_is_safe(name)).then(|| name.to_owned())
        })
        .ok_or_else(|| Refusal::refused("could not determine the remote default branch"))
}

fn trusted_url_rewrites(top: &Path) -> Result<Vec<(String, String)>, Refusal> {
    let mut pairs = config_pairs(top, &["--global"])?;
    pairs.extend(config_pairs(top, &["--system"])?);
    Ok(pairs)
}

fn effective_url_rewrites(top: &Path) -> Result<Vec<(String, String)>, Refusal> {
    config_pairs(top, &[])
}

fn config_pairs(top: &Path, scope: &[&str]) -> Result<Vec<(String, String)>, Refusal> {
    let mut args: Vec<&str> = vec!["config"];
    args.extend_from_slice(scope);
    args.extend_from_slice(&["-z", "--get-regexp", r"^url\."]);
    let output = git_capture(top, &args)?;
    match output.status.code() {
        // 1 means "no such key", which is the common case.
        Some(0) | Some(1) => Ok(parse_config_pairs(&output.stdout)),
        _ => Err(Refusal::refused("could not read git url.* configuration")),
    }
}

fn git_capture(cwd: &Path, args: &[&str]) -> Result<Output, Refusal> {
    skybox_egress::git(cwd, args, None, GIT_TIMEOUT)
        .map_err(|err| Refusal::refused(err.to_string()))
}

fn git_out(cwd: &Path, args: &[&str]) -> Result<String, Refusal> {
    let output = git_capture(cwd, args)?;
    if !output.success() {
        let detail = output.detail();
        return Err(Refusal::refused(format!(
            "git {} failed: {detail}",
            args.first().copied().unwrap_or("git")
        )));
    }
    Ok(output.stdout.trim().to_owned())
}

// ---------------------------------------------------------------------------
// Recorded origins

fn read_recorded_origin(
    origins: &OwnedFd,
    key: &str,
    source_root: &Path,
) -> Result<String, Refusal> {
    if key.is_empty() || key.contains('/') || key == "." || key == ".." {
        return Err(Refusal::refused("invalid export name; re-run `skybox`"));
    }

    let fd = openat(
        origins,
        key,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| match err {
        Errno::NOENT => {
            Refusal::refused("no recorded origin for this export; re-run `skybox` from the project")
        }
        // `O_NOFOLLOW` also lands here: a symlinked record is not one we wrote.
        _ => Refusal::refused("recorded origin is corrupt; re-run `skybox`"),
    })?;

    let mut file = File::from(fd);
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)
        .map_err(|_| Refusal::refused("recorded origin is corrupt; re-run `skybox`"))?;
    let value: Value = serde_json::from_slice(&contents)
        .map_err(|_| Refusal::refused("recorded origin is corrupt; re-run `skybox`"))?;
    let Some(record) = value.as_object() else {
        return Err(Refusal::refused(
            "recorded origin is corrupt; re-run `skybox`",
        ));
    };
    let Some(recorded_source) = record.get("source").and_then(Value::as_str) else {
        return Err(Refusal::refused(
            "recorded origin is corrupt; re-run `skybox`",
        ));
    };
    let Some(remote) = record.get("remote").and_then(Value::as_str) else {
        return Err(Refusal::refused(
            "recorded origin is corrupt; re-run `skybox`",
        ));
    };

    if realpath(Path::new(recorded_source)) != realpath(source_root) {
        return Err(Refusal::refused(
            "the export changed since the remote was recorded; re-run `skybox`",
        ));
    }
    if remote.is_empty() {
        return Err(Refusal::refused("the export has no origin remote"));
    }
    Ok(remote.to_owned())
}

/// `os.path.realpath` for a path that should exist: resolve symlinks, and fall
/// back to lexical normalization when it does not.
fn realpath(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_path(path))
}

// ---------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs::OpenOptions;

    // ------------------------------------------------------------------
    // Socket path validation

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn bridge_dir(temp: &tempfile::TempDir) -> PathBuf {
        let path = temp.path().join("bridges");
        fs::create_dir(&path).unwrap();
        set_mode(&path, 0o750);
        path
    }

    #[test]
    fn socket_name_must_be_bridge_pid_sock() {
        let temp = tempfile::tempdir().unwrap();
        let uid = geteuid().as_raw();
        let gid = fs::metadata(temp.path()).unwrap().gid();
        for name in [
            "other.sock",
            "bridge-1",
            "abridge-1.sock",
            "bridge-.sock",
            "bridge-x.sock",
        ] {
            let socket = temp.path().join(name);
            let error = validate_socket_path(&socket, uid, gid).unwrap_err();
            assert_eq!(error, "socket must be named bridge-<pid>.sock", "{name}");
        }
    }

    #[test]
    fn bridge_directory_must_exist_be_a_directory_and_match_owner_group_mode() {
        let temp = tempfile::tempdir().unwrap();
        let uid = geteuid().as_raw();
        let gid = fs::metadata(temp.path()).unwrap().gid();

        let missing = temp.path().join("missing/bridge-1.sock");
        assert_eq!(
            validate_socket_path(&missing, uid, gid).unwrap_err(),
            format!(
                "bridge directory is missing: {}",
                temp.path().join("missing").display()
            )
        );

        let file = temp.path().join("not-a-dir");
        fs::write(&file, b"").unwrap();
        assert_eq!(
            validate_socket_path(&file.join("bridge-1.sock"), uid, gid).unwrap_err(),
            format!("bridge path is not a directory: {}", file.display())
        );

        let directory = bridge_dir(&temp);
        let socket = directory.join("bridge-1.sock");
        assert_eq!(
            validate_socket_path(&socket, uid.wrapping_add(1), gid).unwrap_err(),
            "bridge directory is not owned by the bridge user"
        );
        assert_eq!(
            validate_socket_path(&socket, uid, gid.wrapping_add(1)).unwrap_err(),
            "bridge directory must be group-owned by the agent's effective group"
        );

        assert_eq!(
            validate_socket_path(&socket, uid, gid).unwrap(),
            (socket.clone(), directory.clone())
        );

        let directory = temp.path().join("wrong-mode");
        fs::create_dir(&directory).unwrap();
        set_mode(&directory, 0o755);
        assert_eq!(
            validate_socket_path(&directory.join("bridge-1.sock"), uid, gid).unwrap_err(),
            "bridge directory must have mode 0750"
        );
    }

    #[test]
    fn relative_socket_paths_are_made_absolute_and_normalized() {
        let temp = tempfile::tempdir().unwrap();
        let uid = geteuid().as_raw();
        let gid = fs::metadata(temp.path()).unwrap().gid();
        let directory = bridge_dir(&temp);
        let relative = directory
            .join("..")
            .join(directory.file_name().expect("bridge dir has a name"))
            .join("bridge-1.sock");
        let (socket, found) = validate_socket_path(&relative, uid, gid).unwrap();
        assert_eq!(socket, normalize_path(&relative));
        assert_eq!(found, fs::canonicalize(&directory).unwrap());
    }

    // ------------------------------------------------------------------
    // Origin records

    fn open_dir(path: &Path) -> OwnedFd {
        rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
    }

    fn origins(temp: &tempfile::TempDir) -> (PathBuf, OwnedFd) {
        let path = temp.path().join("origins");
        fs::create_dir(&path).unwrap();
        set_mode(&path, 0o700);
        let fd = open_dir(&path);
        (path, fd)
    }

    fn write_record(path: &Path, value: &Value) {
        fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    #[test]
    fn reads_a_valid_origin_record() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("project");
        fs::create_dir(&source).unwrap();
        let source = fs::canonicalize(&source).unwrap();
        let (path, fd) = origins(&temp);
        write_record(
            &path.join("project"),
            &json!({"source": source, "remote": "git@github.com:owner/repo.git"}),
        );
        assert_eq!(
            read_recorded_origin(&fd, "project", &source).unwrap(),
            "git@github.com:owner/repo.git"
        );
    }

    #[test]
    fn rejects_a_missing_record() {
        let temp = tempfile::tempdir().unwrap();
        let (_path, fd) = origins(&temp);
        let error = read_recorded_origin(&fd, "project", temp.path()).unwrap_err();
        assert_eq!(
            error.message,
            "no recorded origin for this export; re-run `skybox` from the project"
        );
    }

    #[test]
    fn rejects_a_source_mismatch() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("project");
        let other = temp.path().join("other");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&other).unwrap();
        let (path, fd) = origins(&temp);
        write_record(
            &path.join("project"),
            &json!({"source": fs::canonicalize(&other).unwrap(), "remote": "git@github.com:o/r"}),
        );
        let error = read_recorded_origin(&fd, "project", &source).unwrap_err();
        assert_eq!(
            error.message,
            "the export changed since the remote was recorded; re-run `skybox`"
        );
    }

    #[test]
    fn rejects_corrupt_json_and_non_objects() {
        let temp = tempfile::tempdir().unwrap();
        let (path, fd) = origins(&temp);
        fs::write(path.join("project"), b"{not json").unwrap();
        assert_eq!(
            read_recorded_origin(&fd, "project", temp.path())
                .unwrap_err()
                .message,
            "recorded origin is corrupt; re-run `skybox`"
        );

        fs::write(path.join("project"), b"[1,2,3]").unwrap();
        assert_eq!(
            read_recorded_origin(&fd, "project", temp.path())
                .unwrap_err()
                .message,
            "recorded origin is corrupt; re-run `skybox`"
        );

        fs::write(path.join("project"), b"{\"source\": 7, \"remote\": \"x\"}").unwrap();
        assert_eq!(
            read_recorded_origin(&fd, "project", temp.path())
                .unwrap_err()
                .message,
            "recorded origin is corrupt; re-run `skybox`"
        );
    }

    #[test]
    fn rejects_a_symlinked_record() {
        let temp = tempfile::tempdir().unwrap();
        let source = fs::canonicalize(temp.path()).unwrap();
        let (path, fd) = origins(&temp);
        let target = temp.path().join("elsewhere");
        write_record(
            &target,
            &json!({"source": source, "remote": "git@github.com:o/r"}),
        );
        std::os::unix::fs::symlink(&target, path.join("project")).unwrap();

        let error = read_recorded_origin(&fd, "project", &source).unwrap_err();
        assert_eq!(error.message, "recorded origin is corrupt; re-run `skybox`");
    }

    #[test]
    fn rejects_invalid_export_names_and_empty_remotes() {
        let temp = tempfile::tempdir().unwrap();
        let (path, fd) = origins(&temp);
        for key in ["", ".", "..", "a/b"] {
            assert_eq!(
                read_recorded_origin(&fd, key, temp.path())
                    .unwrap_err()
                    .message,
                "invalid export name; re-run `skybox`"
            );
        }

        write_record(
            &path.join("project"),
            &json!({"source": temp.path(), "remote": ""}),
        );
        assert_eq!(
            read_recorded_origin(&fd, "project", temp.path())
                .unwrap_err()
                .message,
            "the export has no origin remote"
        );
    }

    // ------------------------------------------------------------------
    // JSON-RPC envelope

    struct AuditFixture {
        _temp: tempfile::TempDir,
        path: PathBuf,
        audit: Audit,
    }

    impl AuditFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("audit.log");
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            Self {
                _temp: temp,
                path,
                audit: Audit::new(file),
            }
        }

        fn lines(&self) -> Vec<Value> {
            fs::read_to_string(&self.path)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
    }

    fn call(
        request: &Value,
        audit: &mut Audit,
        open_pr: &mut dyn FnMut(&Value) -> Result<Value, CapabilityError>,
    ) -> (Option<Value>, String) {
        let mut dispatch = |_name: &str, arguments: &Value| open_pr(arguments);
        let mut log = Vec::new();
        let response = handle_request_with(request, audit, &mut log, &mut dispatch);
        (response, String::from_utf8_lossy(&log).into_owned())
    }

    fn call_named(
        request: &Value,
        audit: &mut Audit,
        dispatch: &mut dyn FnMut(&str, &Value) -> Result<Value, CapabilityError>,
    ) -> (Option<Value>, String) {
        let mut log = Vec::new();
        let response = handle_request_with(request, audit, &mut log, dispatch);
        (response, String::from_utf8_lossy(&log).into_owned())
    }

    fn tool_call(name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        })
    }

    fn tools_call(arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "open_pr", "arguments": arguments},
        })
    }

    #[test]
    fn ping_answers_without_calling_the_capability() {
        let mut fixture = AuditFixture::new();
        let called = Cell::new(false);
        let mut open = |_arguments: &Value| {
            called.set(true);
            Ok(json!({}))
        };
        let (response, _) = call(
            &json!({"jsonrpc": "2.0", "id": 7, "method": "ping"}),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"], json!({}));
        assert!(!called.get());
        assert!(fixture.lines().is_empty());
    }

    #[test]
    fn a_notification_has_no_response() {
        let mut fixture = AuditFixture::new();
        let called = Cell::new(false);
        let mut open = |_arguments: &Value| {
            called.set(true);
            Ok(json!({}))
        };
        let (response, _) = call(
            &json!({
                "jsonrpc": "2.0",
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": {}},
            }),
            &mut fixture.audit,
            &mut open,
        );
        assert!(response.is_none());
        assert!(!called.get());
        assert!(fixture.lines().is_empty());
    }

    #[test]
    fn unknown_methods_and_tools_are_protocol_errors() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(Refusal::refused("unused").into())
        };

        let (response, _) = call(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/execute"}),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert_eq!(response["error"]["code"], -32601);
        assert_eq!(
            response["error"]["message"],
            "method not found: 'tools/execute'"
        );

        let (response, _) = call(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "gh_api", "arguments": {}},
            }),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "unknown tool");
    }

    #[test]
    fn params_and_arguments_must_be_objects() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(Refusal::refused("unused").into())
        };

        let (response, _) = call(
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": 5}),
            &mut fixture.audit,
            &mut open,
        );
        assert_eq!(
            response.unwrap()["error"]["message"],
            "params must be an object"
        );

        let (response, _) = call(
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": 5},
            }),
            &mut fixture.audit,
            &mut open,
        );
        assert_eq!(
            response.unwrap()["error"]["message"],
            "arguments must be an object"
        );
    }

    #[test]
    fn a_not_exported_refusal_routes_to_the_next_bridge() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(Refusal::not_exported("not a live skybox export: /x").into())
        };
        let (response, _) = call(
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {"name": "open_pr", "arguments": {"repo": "/x", "branch": "feat/y"}},
            }),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert_eq!(response["id"], 8);
        assert_eq!(response["error"]["code"], -32000);
        assert_eq!(response["error"]["message"], "not a live skybox export: /x");
        assert_eq!(response["error"]["data"], json!({"skybox": "not-exported"}));
        assert!(response.get("result").is_none());

        let audit = fixture.lines();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], false);
        assert_eq!(audit[0]["kind"], "not-exported");
        assert_eq!(audit[0]["repo"], "/x");
        assert_eq!(audit[0]["branch"], "feat/y");
        assert!(audit[0]["time"].is_u64());
    }

    #[test]
    fn any_other_refusal_is_a_tool_failure_result() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(Refusal::refused("branch is too long").into())
        };
        let (response, _) = call(
            &tools_call(json!({"repo": "/repo", "branch": "feat/x"})),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert!(response.get("error").is_none());
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(
            response["result"]["content"][0]["text"],
            "branch is too long"
        );

        let audit = fixture.lines();
        assert_eq!(audit[0]["kind"], "error");
        assert_eq!(audit[0]["error"], "branch is too long");
    }

    #[test]
    fn a_successful_call_returns_the_payload_and_audits_it() {
        let mut fixture = AuditFixture::new();
        let url = "https://github.com/owner/repo/pull/7";
        let mut open = |_arguments: &Value| Ok(json!({"url": url}));
        let (response, _) = call(
            &tools_call(json!({"repo": "/repo", "branch": "feat/x", "title": "t", "body": "b"})),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert_eq!(response["result"]["isError"], false);
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("{{\"url\":\"{url}\"}}")
        );

        let audit = fixture.lines();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], true);
        assert_eq!(audit[0]["url"], url);
        assert_eq!(audit[0]["repo"], "/repo");
        assert_eq!(audit[0]["branch"], "feat/x");
        assert!(audit[0]["time"].is_u64());
    }

    #[test]
    fn tools_call_passes_the_manifest_name_to_dispatch() {
        for name in [
            "open_pr",
            "edit_pr",
            "list_issues",
            "get_issue",
            "create_issue",
        ] {
            let mut fixture = AuditFixture::new();
            let mut seen = String::new();
            let mut dispatch = |tool: &str, _arguments: &Value| {
                seen = tool.to_owned();
                Ok(json!({"ok": true}))
            };
            let (response, _) = call_named(
                &tool_call(name, json!({"repo": "/repo"})),
                &mut fixture.audit,
                &mut dispatch,
            );
            drop(dispatch);
            assert_eq!(response.unwrap()["result"]["isError"], false);
            assert_eq!(seen, name);

            let audit = fixture.lines();
            assert_eq!(audit[0]["tool"], name);
            assert_eq!(audit[0]["repo"], "/repo");
        }
    }

    #[test]
    fn an_internal_error_is_generic_and_logged() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(CapabilityError::internal(
                "TestError",
                "traceback: something broke",
            ))
        };
        let (response, log) = call(
            &tools_call(json!({"repo": "/repo", "branch": "feat/x"})),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(
            response["result"]["content"][0]["text"],
            "skybox bridge internal error; see the bridge log"
        );
        assert!(log.contains("unexpected error:\ntraceback: something broke"));

        let audit = fixture.lines();
        assert_eq!(audit[0]["ok"], false);
        assert_eq!(audit[0]["kind"], "internal");
        assert_eq!(audit[0]["error"], "TestError");
        assert!(audit[0].get("repo").is_none());
    }

    #[test]
    fn audit_error_messages_are_bounded_to_500_characters() {
        let mut fixture = AuditFixture::new();
        let message = "x".repeat(600);
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(Refusal::refused(message.clone()).into())
        };
        let (response, _) = call(&tools_call(json!({})), &mut fixture.audit, &mut open);
        // The agent sees the full message; only the audit line is bounded.
        assert_eq!(
            response.unwrap()["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            600
        );
        let audit = fixture.lines();
        assert_eq!(audit[0]["error"].as_str().unwrap().chars().count(), 500);
    }

    #[test]
    fn non_object_requests_are_invalid_and_null_ids_still_answer() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| Ok(json!({}));

        let (response, _) = call(&json!(5), &mut fixture.audit, &mut open);
        let response = response.unwrap();
        assert_eq!(response["error"]["code"], -32600);
        assert_eq!(response["error"]["message"], "invalid request");
        assert!(response["id"].is_null());

        let (response, _) = call(
            &json!({"jsonrpc": "2.0", "id": null, "method": "ping"}),
            &mut fixture.audit,
            &mut open,
        );
        let response = response.unwrap();
        assert!(response["id"].is_null());
        assert_eq!(response["result"], json!({}));
    }

    #[test]
    fn framing_errors_have_null_ids() {
        let too_large = decode_frame(Some(&vec![b'x'; MAX_REQUEST + 1])).unwrap_err();
        assert_eq!(too_large["error"]["code"], -32600);
        assert_eq!(too_large["error"]["message"], "request too large");
        assert!(too_large["id"].is_null());

        let parse = decode_frame(Some(b"not json")).unwrap_err();
        assert_eq!(parse["error"]["code"], -32700);
        assert_eq!(parse["error"]["message"], "parse error");

        let empty = decode_frame(None).unwrap_err();
        assert_eq!(empty["error"]["code"], -32700);

        assert_eq!(decode_frame(Some(b"{\"id\":1}")).unwrap(), json!({"id": 1}));
    }

    // ------------------------------------------------------------------
    // Full flow with fake git/gh

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const FAKE_REMOTE: &str = "git@github.com:owner/repo.git";
    const FAKE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const FAKE_URL: &str = "https://github.com/owner/repo/pull/42";

    /// Fake programs that answer the bridge's probes. The bridge itself never
    /// uses a shell; the test double may.
    const FAKE_TOOLS: &str = r#"#!/bin/sh
program=$(basename "$0")
args="$*"
case "$program" in
git)
    case "$args" in
        *"--show-toplevel"*) printf '%s\n' "$FAKE_BRIDGE_TOP" ;;
        *"--git-common-dir"*) printf '%s\n' "$FAKE_BRIDGE_GITDIR" ;;
        *"--git-dir"*) printf '%s\n' "$FAKE_BRIDGE_GITDIR" ;;
        *"symbolic-ref"*) printf 'origin/main\n' ;;
        *"check-ref-format"*) exit 0 ;;
        *"config --get-all remote.origin.url"*) printf '%s\n' "$FAKE_BRIDGE_REMOTE" ;;
        *"get-regexp"*) exit 1 ;;
        *"remote get-url origin"*) printf '%s\n' "$FAKE_BRIDGE_REMOTE" ;;
        *"rev-parse --verify --quiet refs/remotes/origin/main"*) exit 0 ;;
        *"rev-parse --verify --quiet"*) exit 1 ;;
        *"rev-parse --verify refs/heads/"*) printf '%s\n' "$FAKE_BRIDGE_COMMIT" ;;
        *"ls-remote"*)
            case "$args" in
                *"--symref"*) printf 'ref: refs/heads/main\tHEAD\n' ;;
                *"refs/heads/$FAKE_BRIDGE_BASE"*)
                    if [ -n "$FAKE_BRIDGE_BASE" ]; then
                        printf '%s\trefs/heads/%s\n' "${FAKE_BRIDGE_REMOTE_COMMIT:-$FAKE_BRIDGE_COMMIT}" "$FAKE_BRIDGE_BASE"
                    fi
                    ;;
            esac
            exit 0 ;;
        *"push"*)
            if [ -n "$FAKE_BRIDGE_PUSHED" ]; then touch "$FAKE_BRIDGE_PUSHED"; fi
            exit 0 ;;
        *) exit 1 ;;
    esac
    ;;
gh)
    case "$args" in
        *"auth status"*) exit 0 ;;
        *"pr list"*)
            case "$args" in
                *"isCrossRepository"*) printf '%s\n' "${FAKE_BRIDGE_PR_LIST_HEAD:-[]}" ;;
                *) printf '%s\n' "${FAKE_BRIDGE_PR_LIST_OPEN:-[]}" ;;
            esac ;;
        *"pr view"*) printf '%s\n' "${FAKE_BRIDGE_PR_VIEW:-}" ;;
        *"pr edit"*) exit 0 ;;
        *"pr create"*) printf '%s\n' "$FAKE_BRIDGE_URL" ;;
        *"issue list"*) printf '%s\n' "${FAKE_BRIDGE_ISSUES:-[]}" ;;
        *"issue view"*) printf '%s\n' "$FAKE_BRIDGE_ISSUE" ;;
        *"issue create"*) printf '%s\n' "$FAKE_BRIDGE_ISSUE_URL" ;;
        *) exit 1 ;;
    esac
    ;;
esac
"#;

    struct FakePath {
        _guard: std::sync::MutexGuard<'static, ()>,
        previous: Option<OsString>,
        values: Vec<(&'static str, OsString)>,
    }

    impl FakePath {
        fn install(bin: &Path, values: Vec<(&'static str, OsString)>) -> Self {
            let guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
            let previous = env::var_os("PATH");
            let mut paths = vec![bin.to_path_buf()];
            if let Some(existing) = &previous {
                paths.extend(env::split_paths(existing));
            }
            env::set_var("PATH", env::join_paths(paths).unwrap());
            for (name, value) in &values {
                env::set_var(name, value);
            }
            Self {
                _guard: guard,
                previous,
                values,
            }
        }
    }

    impl Drop for FakePath {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(path) => env::set_var("PATH", path),
                None => env::remove_var("PATH"),
            }
            for (name, _) in &self.values {
                env::remove_var(name);
            }
        }
    }

    fn write_fake_tools(bin: &Path) {
        fs::create_dir(bin).unwrap();
        for name in ["git", "gh"] {
            let path = bin.join(name);
            fs::write(&path, FAKE_TOOLS).unwrap();
            set_mode(&path, 0o755);
        }
    }

    #[test]
    fn open_pr_runs_the_whole_flow_against_fake_tools() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let bin = base.join("bin");
        write_fake_tools(&bin);

        let home = base.join("home");
        let project = home.join("project");
        let coding = base.join("coding");
        let target = coding.join("project");
        fs::create_dir_all(project.join(".git/objects/info")).unwrap();
        fs::create_dir_all(project.join(".git/refs/heads")).unwrap();
        fs::write(project.join(".git/config"), "").unwrap();
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(&target).unwrap();
        let source = fs::canonicalize(&project).unwrap();
        let gitdir = source.join(".git");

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

        let origins_path = base.join("origins");
        fs::create_dir(&origins_path).unwrap();
        let origins_fd = open_dir(&origins_path);
        write_record(
            &origins_path.join("project"),
            &json!({"source": source, "remote": FAKE_REMOTE}),
        );

        let fake = FakePath::install(
            &bin,
            vec![
                ("FAKE_BRIDGE_TOP", source.clone().into_os_string()),
                ("FAKE_BRIDGE_GITDIR", gitdir.clone().into_os_string()),
                ("FAKE_BRIDGE_REMOTE", OsString::from(FAKE_REMOTE)),
                ("FAKE_BRIDGE_COMMIT", OsString::from(FAKE_COMMIT)),
                ("FAKE_BRIDGE_URL", OsString::from(FAKE_URL)),
            ],
        );

        let context = Context {
            projects_root: coding.clone(),
            peer_uid: geteuid().as_raw(),
            source_uid: geteuid().as_raw(),
            origins_fd,
            mountinfo,
            state: None,
        };
        let audit_path = base.join("audit.log");
        let mut audit = Audit::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&audit_path)
                .unwrap(),
        );
        let mut log = Vec::new();
        let request = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "open_pr",
                "arguments": {
                    "repo": target,
                    "branch": "feat/thing",
                    "title": "A title",
                    "body": "A body\n",
                },
            },
        });

        let response = handle_request(&context, &mut audit, &mut log, &request).unwrap();
        drop(fake);

        assert!(
            response.get("error").is_none(),
            "unexpected protocol error: {response}"
        );
        assert_eq!(
            response["result"]["isError"], false,
            "unexpected tool failure: {response}"
        );
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("{{\"url\":\"{FAKE_URL}\"}}")
        );

        let audit = fs::read_to_string(&audit_path).unwrap();
        let record: Value = serde_json::from_str(audit.lines().next().unwrap()).unwrap();
        assert_eq!(record["ok"], true);
        assert_eq!(record["url"], FAKE_URL);
        assert_eq!(record["branch"], "feat/thing");
        assert_eq!(
            record["repo"],
            target.to_string_lossy().into_owned(),
            "the audit keeps the agent-side path"
        );
    }

    #[test]
    fn edit_pr_edits_a_recorded_pr_and_refuses_an_unrecorded_one() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let bin = base.join("bin");
        write_fake_tools(&bin);

        let home = base.join("home");
        let project = home.join("project");
        let coding = base.join("coding");
        let target = coding.join("project");
        fs::create_dir_all(project.join(".git/objects/info")).unwrap();
        fs::create_dir_all(project.join(".git/refs/heads")).unwrap();
        fs::write(project.join(".git/config"), "").unwrap();
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(&target).unwrap();
        let source = fs::canonicalize(&project).unwrap();
        let gitdir = source.join(".git");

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

        let origins_path = base.join("origins");
        fs::create_dir(&origins_path).unwrap();
        let origins_fd = open_dir(&origins_path);
        write_record(
            &origins_path.join("project"),
            &json!({"source": source, "remote": FAKE_REMOTE}),
        );

        let state = State::open_or_create(&base.join("state")).unwrap();
        state
            .write_pr(&PrRecord {
                owner: "owner".to_owned(),
                repo: "repo".to_owned(),
                number: 42,
                head: "feat/thing".to_owned(),
                base: "main".to_owned(),
                url: FAKE_URL.to_owned(),
            })
            .unwrap();

        let view = json!({
            "number": 42,
            "url": FAKE_URL,
            "state": "OPEN",
            "headRefName": "feat/thing",
            "baseRefName": "main",
            "isCrossRepository": false,
        });
        let fake = FakePath::install(
            &bin,
            vec![
                ("FAKE_BRIDGE_TOP", source.clone().into_os_string()),
                ("FAKE_BRIDGE_GITDIR", gitdir.clone().into_os_string()),
                ("FAKE_BRIDGE_REMOTE", OsString::from(FAKE_REMOTE)),
                ("FAKE_BRIDGE_COMMIT", OsString::from(FAKE_COMMIT)),
                ("FAKE_BRIDGE_URL", OsString::from(FAKE_URL)),
                ("FAKE_BRIDGE_PR_VIEW", OsString::from(view.to_string())),
            ],
        );

        let context = Context {
            projects_root: coding.clone(),
            peer_uid: geteuid().as_raw(),
            source_uid: geteuid().as_raw(),
            origins_fd,
            mountinfo,
            state: Some(state),
        };
        let audit_path = base.join("audit.log");
        let mut audit = Audit::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&audit_path)
                .unwrap(),
        );
        let mut log = Vec::new();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "edit_pr",
                "arguments": {
                    "repo": target,
                    "number": 42,
                    "title": "A new title",
                },
            },
        });
        let response = handle_request(&context, &mut audit, &mut log, &request).unwrap();
        assert_eq!(response["result"]["isError"], false, "{response}");
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["number"], 42);
        assert_eq!(payload["url"], FAKE_URL);

        // A PR that is neither recorded nor granted is refused before any
        // `gh pr view` runs.
        let request = json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "edit_pr",
                "arguments": {
                    "repo": target,
                    "number": 43,
                    "title": "A new title",
                },
            },
        });
        let response = handle_request(&context, &mut audit, &mut log, &request).unwrap();
        drop(fake);
        assert_eq!(response["result"]["isError"], true, "{response}");
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("skybox allow-pr 43"), "{text}");
    }

    #[test]
    fn a_granted_human_branch_is_updated_without_becoming_bridge_owned() {
        const REMOTE_SHA: &str = "1111111111111111111111111111111111111111";
        const LOCAL_SHA: &str = "2222222222222222222222222222222222222222";

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let bin = base.join("bin");
        write_fake_tools(&bin);

        let home = base.join("home");
        let project = home.join("project");
        let coding = base.join("coding");
        let target = coding.join("project");
        fs::create_dir_all(project.join(".git/objects/info")).unwrap();
        fs::create_dir_all(project.join(".git/refs/heads")).unwrap();
        fs::write(project.join(".git/config"), "").unwrap();
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(&target).unwrap();
        let source = fs::canonicalize(&project).unwrap();
        let gitdir = source.join(".git");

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

        let origins_path = base.join("origins");
        fs::create_dir(&origins_path).unwrap();
        let origins_fd = open_dir(&origins_path);
        write_record(
            &origins_path.join("project"),
            &json!({"source": source, "remote": FAKE_REMOTE}),
        );

        let state_path = base.join("state");
        let state = State::open_or_create(&state_path).unwrap();
        state
            .write_allow(&skybox_state::AllowRecord {
                owner: "owner".to_owned(),
                repo: "repo".to_owned(),
                number: 42,
            })
            .unwrap();
        let observer = State::open_or_create(&state_path).unwrap();

        let pushed_marker = base.join("pushed");
        let granted = json!([{
            "number": 42,
            "headRefName": "topic/thing",
            "baseRefName": "main",
            "isCrossRepository": false,
        }]);
        let open = json!([{ "url": FAKE_URL }]);
        let fake = FakePath::install(
            &bin,
            vec![
                ("FAKE_BRIDGE_TOP", source.clone().into_os_string()),
                ("FAKE_BRIDGE_GITDIR", gitdir.clone().into_os_string()),
                ("FAKE_BRIDGE_REMOTE", OsString::from(FAKE_REMOTE)),
                ("FAKE_BRIDGE_COMMIT", OsString::from(LOCAL_SHA)),
                ("FAKE_BRIDGE_REMOTE_COMMIT", OsString::from(REMOTE_SHA)),
                ("FAKE_BRIDGE_BASE", OsString::from("topic/thing")),
                ("FAKE_BRIDGE_URL", OsString::from(FAKE_URL)),
                (
                    "FAKE_BRIDGE_PR_LIST_HEAD",
                    OsString::from(granted.to_string()),
                ),
                ("FAKE_BRIDGE_PR_LIST_OPEN", OsString::from(open.to_string())),
                ("FAKE_BRIDGE_PUSHED", pushed_marker.clone().into_os_string()),
            ],
        );

        let context = Context {
            projects_root: coding.clone(),
            peer_uid: geteuid().as_raw(),
            source_uid: geteuid().as_raw(),
            origins_fd,
            mountinfo,
            state: Some(state),
        };
        let audit_path = base.join("audit.log");
        let mut audit = Audit::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&audit_path)
                .unwrap(),
        );
        let mut log = Vec::new();

        let request = json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "open_pr",
                "arguments": {
                    "repo": target,
                    "branch": "topic/thing",
                    "title": "A title",
                    "body": "A body\n",
                },
            },
        });
        let response = handle_request(&context, &mut audit, &mut log, &request).unwrap();
        assert_eq!(response["result"]["isError"], false, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("{{\"url\":\"{FAKE_URL}\"}}")
        );
        assert!(pushed_marker.exists(), "the granted branch was not pushed");
        assert!(
            observer.read_push("owner", "repo", "topic/thing").is_none(),
            "a granted human branch must not become bridge-owned"
        );

        // Revoking the grant removes the push authority.
        observer.remove_allow("owner", "repo", 42).unwrap();
        let response = handle_request(&context, &mut audit, &mut log, &request).unwrap();
        drop(fake);
        assert_eq!(response["result"]["isError"], true, "{response}");
    }

    #[test]
    fn an_explicit_base_must_exist_on_the_remote() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let bin = base.join("bin");
        write_fake_tools(&bin);

        let home = base.join("home");
        let project = home.join("project");
        let coding = base.join("coding");
        let target = coding.join("project");
        fs::create_dir_all(project.join(".git/objects/info")).unwrap();
        fs::create_dir_all(project.join(".git/refs/heads")).unwrap();
        fs::write(project.join(".git/config"), "").unwrap();
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::create_dir_all(&target).unwrap();
        let source = fs::canonicalize(&project).unwrap();
        let gitdir = source.join(".git");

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

        let origins_path = base.join("origins");
        fs::create_dir(&origins_path).unwrap();
        let origins_fd = open_dir(&origins_path);
        write_record(
            &origins_path.join("project"),
            &json!({"source": source, "remote": FAKE_REMOTE}),
        );

        let fake = FakePath::install(
            &bin,
            vec![
                ("FAKE_BRIDGE_TOP", source.clone().into_os_string()),
                ("FAKE_BRIDGE_GITDIR", gitdir.clone().into_os_string()),
                ("FAKE_BRIDGE_REMOTE", OsString::from(FAKE_REMOTE)),
                ("FAKE_BRIDGE_COMMIT", OsString::from(FAKE_COMMIT)),
                ("FAKE_BRIDGE_URL", OsString::from(FAKE_URL)),
            ],
        );

        let context = Context {
            projects_root: coding.clone(),
            peer_uid: geteuid().as_raw(),
            source_uid: geteuid().as_raw(),
            origins_fd,
            mountinfo,
            state: None,
        };
        let audit_path = base.join("audit.log");
        let mut audit = Audit::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&audit_path)
                .unwrap(),
        );
        let mut log = Vec::new();
        let request = |id: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": "open_pr",
                    "arguments": {
                        "repo": target,
                        "branch": "feat/thing",
                        "base": "feat/parent",
                        "title": "A title",
                        "body": "A body\n",
                    },
                },
            })
        };

        let response = handle_request(&context, &mut audit, &mut log, &request(12)).unwrap();
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            "base branch does not exist on the remote: feat/parent"
        );

        // The parent branch is pushed (here: made visible on the fake remote).
        env::set_var("FAKE_BRIDGE_BASE", "feat/parent");
        let response = handle_request(&context, &mut audit, &mut log, &request(13)).unwrap();
        env::remove_var("FAKE_BRIDGE_BASE");
        drop(fake);

        assert_eq!(response["result"]["isError"], false, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("{{\"url\":\"{FAKE_URL}\"}}")
        );

        let audit = fs::read_to_string(&audit_path).unwrap();
        let records: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["ok"], false);
        assert_eq!(records[0]["base"], "feat/parent");
        assert_eq!(records[1]["ok"], true);
        assert_eq!(records[1]["base"], "feat/parent");
        assert_eq!(records[1]["url"], FAKE_URL);
    }

    #[test]
    fn issue_verbs_run_the_whole_flow_against_fake_tools() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let bin = base.join("bin");
        write_fake_tools(&bin);

        let home = base.join("home");
        let project = home.join("project");
        let coding = base.join("coding");
        let target = coding.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&target).unwrap();
        let source = fs::canonicalize(&project).unwrap();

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

        let origins_path = base.join("origins");
        fs::create_dir(&origins_path).unwrap();
        let origins_fd = open_dir(&origins_path);
        write_record(
            &origins_path.join("project"),
            &json!({"source": source, "remote": FAKE_REMOTE}),
        );

        let list_payload = concat!(
            r#"[{"number":7,"title":"An issue","state":"OPEN","#,
            r#""url":"https://github.com/owner/repo/issues/7","#,
            r#""author":{"login":"someone"},"labels":[],"#,
            r#""createdAt":"2026-01-01T00:00:00Z"}]"#
        );
        let issue_payload = concat!(
            r#"{"number":7,"title":"An issue","#,
            r#""url":"https://github.com/owner/repo/issues/7","#,
            r#""body":"The body","comments":[{"body":"A comment"}]}"#
        );
        let created_url = "https://github.com/owner/repo/issues/9";

        let fake = FakePath::install(
            &bin,
            vec![
                ("FAKE_BRIDGE_ISSUES", OsString::from(list_payload)),
                ("FAKE_BRIDGE_ISSUE", OsString::from(issue_payload)),
                ("FAKE_BRIDGE_ISSUE_URL", OsString::from(created_url)),
            ],
        );

        let context = Context {
            projects_root: coding.clone(),
            peer_uid: geteuid().as_raw(),
            source_uid: geteuid().as_raw(),
            origins_fd,
            mountinfo,
            state: None,
        };
        let audit_path = base.join("audit.log");
        let mut audit = Audit::new(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&audit_path)
                .unwrap(),
        );
        let mut log = Vec::new();

        let list = handle_request(
            &context,
            &mut audit,
            &mut log,
            &tool_call(
                "list_issues",
                json!({"repo": target, "state": "all", "limit": 5}),
            ),
        )
        .unwrap();
        assert_eq!(list["result"]["isError"], false, "{list}");
        let payload: Value =
            serde_json::from_str(list["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["issues"][0]["number"], 7);

        let get = handle_request(
            &context,
            &mut audit,
            &mut log,
            &tool_call("get_issue", json!({"repo": target, "number": 7})),
        )
        .unwrap();
        assert_eq!(get["result"]["isError"], false, "{get}");
        let payload: Value =
            serde_json::from_str(get["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["issue"]["body"], "The body");
        assert_eq!(payload["issue"]["comments"][0]["body"], "A comment");

        let created = handle_request(
            &context,
            &mut audit,
            &mut log,
            &tool_call(
                "create_issue",
                json!({"repo": target, "title": "New issue", "body": "Details\n"}),
            ),
        )
        .unwrap();
        assert_eq!(created["result"]["isError"], false, "{created}");
        assert_eq!(
            created["result"]["content"][0]["text"],
            format!("{{\"url\":\"{created_url}\"}}")
        );

        drop(fake);

        let audit = fs::read_to_string(&audit_path).unwrap();
        let records: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["tool"], "list_issues");
        assert_eq!(records[0]["state"], "all");
        assert_eq!(records[0]["limit"], 5);
        assert_eq!(records[1]["tool"], "get_issue");
        assert_eq!(records[1]["number"], 7);
        assert_eq!(records[2]["tool"], "create_issue");
        assert_eq!(records[2]["url"], created_url);
        assert_eq!(records[2]["title"], "New issue");
    }
}
