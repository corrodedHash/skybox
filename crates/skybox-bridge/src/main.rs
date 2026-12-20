//! `skybox-bridge` — the human-owned half of the agent capability bridge.
//!
//! The agent can edit an exported project but must not hold a credential that
//! can push it. This process runs as *you*, listens on the session's bridge
//! socket exposed to the container, and exposes a deliberately small verb set.
//! The sandbox side (`skybox-mcp`) is untrusted transport: it contains no
//! policy and no credential.
//!
//! The allowlist comes from the launcher's host-only session state:
//!
//! * `record.json` names the session's exported project(s); it is re-read on
//!   every capability call, so removing or changing it revokes immediately;
//! * the recorded project paths are the allowlist (subdirectories accepted,
//!   paths outside and session worktrees refused);
//! * the Git remote is snapshotted when `skybox` records the export, because
//!   `.git/config` is writable by the agent and therefore cannot pin the
//!   remote by itself;
//! * the state directory (record, origin snapshots, audit log, pid file) stays
//!   host-only and is never mounted into the container.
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
use rustix::fs::{fchmod, mkdirat, openat, unlinkat, AtFlags, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::geteuid;
use serde_json::{json, Map, Value};
use skybox_egress::{EgressError, Output, GIT_TIMEOUT};
use skybox_policy::{
    branch_name_is_safe, check_git_identity, check_title, find_issue_url, is_pull_request_url,
    normalize_path, parse_config_pairs, parse_github_remote, parse_issue_limit, parse_issue_number,
    parse_issue_state, parse_pr_number, pull_request_number, reject_local_url_rewrites,
    require_edit_field, resolve_export, text_value, validate_base_with_ref_check,
    validate_branch_with_ref_check, validate_granted_branch, CreateIssuePlan, GetIssuePlan,
    GithubSshRemote, IssueListPlan, OpenPrPlan, Refusal, UpdatePrPlan, MAX_BODY, MAX_BRANCH,
    MAX_REPO, MAX_TITLE, MAX_URL,
};
use skybox_proto::{
    error, parse_frame, read_frame, result, tool_failure, tool_success, write_frame,
};
use skybox_state::{PrRecord, PushRecord, State};
use skybox_types::limits::MAX_REQUEST;

const SOCKET_NAME: &str = "bridge.sock";
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const CHECK_REF_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_SLEEP: Duration = Duration::from_millis(200);

const RECORD_VERSION: u64 = 1;
const RECORD_MISSING: &str = "session record is missing; re-run `skybox` from the project";
const RECORD_CORRUPT: &str = "session record is corrupt; re-run `skybox` from the project";

const USAGE: &str = "usage: skybox-bridge --socket <path> --state-dir <path> \
[--provenance-dir <path>] [--parent-pid <pid>]";

// ---------------------------------------------------------------------------
// Command line

/// The parsed command line. Hand-rolled: there are three options, and the
/// binary should not grow a dependency for them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Args {
    socket: PathBuf,
    state_dir: PathBuf,
    provenance_dir: Option<PathBuf>,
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
    let mut state_dir: Option<PathBuf> = None;
    let mut provenance_dir: Option<PathBuf> = None;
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
            "--state-dir" => {
                state_dir = Some(PathBuf::from(take_value(&name, inline, argv, &mut index)?));
            }
            "--provenance-dir" => {
                provenance_dir = Some(PathBuf::from(take_value(&name, inline, argv, &mut index)?));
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
        state_dir: state_dir
            .ok_or_else(|| "the following argument is required: --state-dir".to_owned())?,
        provenance_dir,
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

// ---------------------------------------------------------------------------
// Server state

/// What one capability decision needs. The audit log and stderr log are passed
/// separately so a test can inject fakes without a socket.
struct Context {
    state_dir: OwnedFd,
    origins_fd: OwnedFd,
    /// Human-owned provenance and grants. `None` disables branch updates and
    /// `edit_pr`; new-branch `open_pr` and the issue verbs still work.
    provenance: Option<State>,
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
// Startup and directory/socket validation

fn serve(args: &Args) -> Result<(), String> {
    let bridge_uid = geteuid().as_raw();
    let (socket_path, _socket_dir) = validate_socket_path(&args.socket, bridge_uid)?;
    let state_dir = absolute_path(&args.state_dir)?;
    let (state_fd, origins_fd, audit_file) = open_state(&state_dir)?;
    let provenance = match args
        .provenance_dir
        .clone()
        .or_else(skybox_state::default_dir)
    {
        Some(path) => match State::open_or_create(&path) {
            Ok(state) => Some(state),
            Err(err) => {
                let _ = writeln!(
                    io::stderr(),
                    "skybox-bridge: provenance state unavailable ({err}); \
                     branch updates and edit_pr disabled"
                );
                None
            }
        },
        None => {
            let _ = writeln!(
                io::stderr(),
                "skybox-bridge: no provenance state directory; \
                 branch updates and edit_pr disabled"
            );
            None
        }
    };

    let context = Context {
        state_dir: state_fd,
        origins_fd,
        provenance,
    };
    let mut audit = Audit::new(audit_file);
    let mut log = io::stderr();

    run_server(
        &context,
        &mut audit,
        &mut log,
        &socket_path,
        args.parent_pid,
    )?;
    Ok(())
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(normalize_path(path))
    } else {
        let cwd = env::current_dir().map_err(|err| err.to_string())?;
        Ok(normalize_path(&cwd.join(path)))
    }
}

/// Resolve the socket path and check the socket directory's identity.
///
/// The socket must be named `bridge.sock`; its directory must be a real
/// directory owned by the bridge user with no group or other permissions. A
/// path the agent could replace is not a trustworthy place for the socket.
fn validate_socket_path(socket: &Path, owner_uid: u32) -> Result<(PathBuf, PathBuf), String> {
    let socket_path = absolute_path(socket)?;
    let valid_name = socket_path.file_name().and_then(OsStr::to_str) == Some(SOCKET_NAME);
    if !valid_name {
        return Err(format!("socket must be named {SOCKET_NAME}"));
    }

    let socket_dir = socket_path
        .parent()
        .ok_or_else(|| format!("socket must be named {SOCKET_NAME}"))?
        .to_path_buf();
    validate_directory(&socket_dir, "socket directory", owner_uid)?;
    Ok((socket_path, socket_dir))
}

fn validate_directory(path: &Path, label: &str, owner_uid: u32) -> Result<fs::Metadata, String> {
    let metadata = fs::symlink_metadata(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => format!("{label} is missing: {}", path.display()),
        _ => format!("could not inspect {label} {}: {err}", path.display()),
    })?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{label} must not be a symlink: {}", path.display()));
    }
    if !metadata.is_dir() {
        return Err(format!("{label} is not a directory: {}", path.display()));
    }
    if metadata.uid() != owner_uid {
        return Err(format!("{label} is not owned by the bridge user"));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(format!("{label} must have no group or other permissions"));
    }
    Ok(metadata)
}

fn validate_state_directory(state_dir: &Path, owner_uid: u32) -> Result<fs::Metadata, String> {
    validate_directory(state_dir, "state directory", owner_uid)
}

/// Open the host-only state directory and its `origins/` (created 0700) and
/// `audit.log` (0600, append), both relative to the state directory with
/// `O_NOFOLLOW`.
fn open_state(state_dir: &Path) -> Result<(OwnedFd, OwnedFd, File), String> {
    let owner_uid = geteuid().as_raw();
    let metadata = validate_state_directory(state_dir, owner_uid)?;
    let dir_fd = rustix::fs::open(
        state_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| format!("could not open the state directory: {err}"))?;

    // Re-check the opened directory so a swap between validation and open
    // cannot change its identity, owner, or mode.
    let opened = rustix::fs::fstat(&dir_fd)
        .map_err(|err| format!("could not inspect the state directory: {err}"))?;
    if opened.st_dev as u64 != metadata.dev()
        || opened.st_ino as u64 != metadata.ino()
        || opened.st_uid != owner_uid
        || opened.st_mode & 0o077 != 0
    {
        return Err("state directory changed while opening it".to_owned());
    }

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

    if let Err(err) = fchmod(&origins_fd, Mode::from_bits_truncate(0o700)) {
        return Err(format!("could not secure bridge state: {err}"));
    }

    let audit_fd = openat(
        &dir_fd,
        "audit.log",
        OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(|err| format!("could not open bridge state: {err}"))?;
    if let Err(err) = fchmod(&audit_fd, Mode::from_bits_truncate(0o600)) {
        return Err(format!("could not secure bridge state: {err}"));
    }

    Ok((dir_fd, origins_fd, File::from(audit_fd)))
}

fn run_server(
    context: &Context,
    audit: &mut Audit,
    log: &mut dyn Write,
    socket_path: &Path,
    parent_pid: i64,
) -> Result<(), String> {
    let stop = Arc::new(AtomicBool::new(false));
    register_signals(&stop)?;

    let (listener, bound_inode) = bind_socket(socket_path)?;
    if let Err(err) = listener.set_nonblocking(true) {
        drop(listener);
        remove_if_same(socket_path, bound_inode);
        return Err(err.to_string());
    }
    let pid = std::process::id();
    if let Err(err) = write_pid_file(&context.state_dir, pid) {
        remove_pid_file_if_ours(&context.state_dir, pid);
        drop(listener);
        remove_if_same(socket_path, bound_inode);
        return Err(err);
    }
    let _ = writeln!(log, "listening on {} (pid {pid})", socket_path.display());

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
    remove_pid_file_if_ours(&context.state_dir, pid);
    Ok(())
}

fn bind_socket(socket_path: &Path) -> Result<(UnixListener, u64), String> {
    match fs::remove_file(socket_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("could not remove the stale socket: {err}")),
    }

    let listener = UnixListener::bind(socket_path).map_err(|err| err.to_string())?;
    let inode = match fs::symlink_metadata(socket_path) {
        Ok(metadata) => metadata.ino(),
        Err(err) => {
            drop(listener);
            let _ = fs::remove_file(socket_path);
            return Err(err.to_string());
        }
    };
    if let Err(err) = fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)) {
        drop(listener);
        let _ = fs::remove_file(socket_path);
        return Err(err.to_string());
    }
    Ok((listener, inode))
}

/// Unlink the socket on exit only if the path still names the inode we bound.
fn remove_if_same(socket_path: &Path, inode: u64) {
    if fs::symlink_metadata(socket_path)
        .map(|metadata| metadata.ino() == inode)
        .unwrap_or(false)
    {
        let _ = fs::remove_file(socket_path);
    }
}

fn write_pid_file(state_dir: &OwnedFd, pid: u32) -> Result<(), String> {
    let fd = openat(
        state_dir,
        "bridge.pid",
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(|err| format!("could not write the bridge pid file: {err}"))?;
    if let Err(err) = fchmod(&fd, Mode::from_bits_truncate(0o600)) {
        return Err(format!("could not secure the bridge pid file: {err}"));
    }
    let mut file = File::from(fd);
    file.write_all(format!("{pid}\n").as_bytes())
        .map_err(|err| format!("could not write the bridge pid file: {err}"))
}

fn remove_pid_file_if_ours(state_dir: &OwnedFd, pid: u32) {
    let Ok(fd) = openat(
        state_dir,
        "bridge.pid",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return;
    };
    let mut contents = String::new();
    if File::from(fd).read_to_string(&mut contents).is_err() {
        return;
    }
    if contents.trim() == pid.to_string() {
        let _ = unlinkat(state_dir, "bridge.pid", AtFlags::empty());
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
// Session record and origins

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionExport {
    name: String,
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionRecord {
    projects: Vec<PathBuf>,
    exports: Vec<SessionExport>,
}

fn parse_session_record(value: &Value) -> Option<SessionRecord> {
    let object = value.as_object()?;
    if object.get("version").and_then(Value::as_u64) != Some(RECORD_VERSION) {
        return None;
    }

    let projects_value = object.get("projects")?.as_array()?;
    if projects_value.is_empty() {
        return None;
    }
    let mut projects = Vec::with_capacity(projects_value.len());
    for project in projects_value {
        let text = project.as_str()?;
        if text.is_empty() || text.contains('\0') || !Path::new(text).is_absolute() {
            return None;
        }
        projects.push(PathBuf::from(text));
    }

    let exports_value = object.get("exports")?.as_array()?;
    if exports_value.is_empty() {
        return None;
    }
    let mut exports = Vec::with_capacity(exports_value.len());
    for export in exports_value {
        let export = export.as_object()?;
        let name = export.get("name")?.as_str()?;
        let path = export.get("path")?.as_str()?;
        let source = export.get("source")?.as_str()?;
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\0')
            || path.contains('\0')
            || !Path::new(path).is_absolute()
            || source.contains('\0')
            || !Path::new(source).is_absolute()
        {
            return None;
        }
        exports.push(SessionExport {
            name: name.to_owned(),
            path: PathBuf::from(path),
        });
    }

    Some(SessionRecord { projects, exports })
}

/// Read the launcher's session record fresh on every capability call, relative
/// to the state directory and without following symlinks.
fn read_session_record(state_dir: &OwnedFd) -> Result<SessionRecord, Refusal> {
    let fd = openat(
        state_dir,
        "record.json",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|err| match err {
        Errno::NOENT => Refusal::refused(RECORD_MISSING),
        _ => Refusal::refused(RECORD_CORRUPT),
    })?;

    let mut file = File::from(fd);
    let metadata = file
        .metadata()
        .map_err(|_| Refusal::refused(RECORD_CORRUPT))?;
    if !metadata.is_file() {
        return Err(Refusal::refused(RECORD_CORRUPT));
    }
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)
        .map_err(|_| Refusal::refused(RECORD_CORRUPT))?;
    let value: Value =
        serde_json::from_slice(&contents).map_err(|_| Refusal::refused(RECORD_CORRUPT))?;
    parse_session_record(&value).ok_or_else(|| Refusal::refused(RECORD_CORRUPT))
}

fn read_recorded_origin(
    origins: &OwnedFd,
    key: &str,
    source_root: &Path,
) -> Result<String, Refusal> {
    if key.is_empty() || key.contains('/') || key.contains('\0') || key == "." || key == ".." {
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
        return Err(Refusal::refused("the session project has no origin remote"));
    }
    Ok(remote.to_owned())
}

/// `os.path.realpath` for a path that should exist: resolve symlinks, and fall
/// back to lexical normalization when it does not.
fn realpath(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_path(path))
}

fn paths_match(left: &Path, right: &Path) -> bool {
    normalize_path(left) == normalize_path(right) || realpath(left) == realpath(right)
}

// ---------------------------------------------------------------------------
// One connection

fn serve_connection(
    context: &Context,
    audit: &mut Audit,
    log: &mut dyn Write,
    stream: UnixStream,
) -> io::Result<()> {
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
#[derive(Debug)]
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
                // Preserve the shim's routing marker on the wire; another
                // session may own the requested repository.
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
        return Err(Refusal::refused("repo must be an absolute path"));
    }
    Ok(repo)
}

/// The host paths behind a session export and the remote `skybox` recorded
/// for it.
struct ResolvedExport {
    allowed: Vec<PathBuf>,
    source_root: PathBuf,
    source: PathBuf,
    recorded: String,
}

/// Read the current session record, resolve the requested path against its
/// exported project(s), and read the recorded origin. The record is read
/// fresh on every call so removing or changing it revokes immediately; the
/// recorded value, not `.git/config`, is the remote every capability uses.
fn resolve_recorded(context: &Context, repo: &str) -> Result<ResolvedExport, CapabilityError> {
    let record = read_session_record(&context.state_dir)?;
    let allowed = record.projects;
    let resolved = resolve_export(Path::new(repo), &allowed)?;
    let export = record
        .exports
        .iter()
        .find(|export| paths_match(&export.path, &resolved.root))
        .ok_or_else(|| {
            Refusal::refused(
                "no recorded export for this project; re-run `skybox` from the project",
            )
        })?;
    let recorded = read_recorded_origin(&context.origins_fd, &export.name, &resolved.root)?;
    Ok(ResolvedExport {
        allowed,
        source_root: resolved.root,
        source: resolved.path,
        recorded,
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

    let ResolvedExport {
        allowed,
        source_root,
        source,
        recorded,
    } = resolve_recorded(context, &repo)?;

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
        &allowed,
    )?;

    // The remote is snapshotted at session launch. `.git/config` is inside
    // the project, so the agent can edit it; the record is in a host-only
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
            "remote.origin.url changed since the session was launched; re-run `skybox`",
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
        .provenance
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
    // provenance state an existing remote branch cannot be proven to be ours,
    // so only a new branch is allowed.
    let _push_lock = match context.provenance.as_ref() {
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
            .provenance
            .as_ref()
            .and_then(|state| state.read_push(&plan.remote.owner, &plan.remote.repo, &plan.branch))
            .is_some_and(|record| record.sha == sha)
    });
    // Re-read the grant under the lock: a revocation between the early probe
    // and the push must stop the push.
    let grant_matches = grant.as_ref().is_some_and(|grant| {
        context.provenance.as_ref().is_some_and(|state| {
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
    let Some(state) = context.provenance.as_ref() else {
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
    let Some(state) = context.provenance.as_ref() else {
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
    let Some(state) = context.provenance.as_ref() else {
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
        &resolved.allowed,
    )?;
    // Reject a repo-local `url.*` rewrite so the `ls-remote` probe cannot be
    // pointed somewhere else.
    reject_local_url_rewrites(&trusted_url_rewrites(&top)?, &effective_url_rewrites(&top)?)?;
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
    if urls[0] != resolved.recorded {
        return Err(Refusal::refused(
            "remote.origin.url changed since the session was launched; re-run `skybox`",
        )
        .into());
    }
    let Some(state) = context.provenance.as_ref() else {
        return Err(Refusal::refused(
            "the capability provenance state is unavailable; restart `skybox --bridge`",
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
        if remote_head(&listing, base).is_none() {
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
// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs::OpenOptions;

    // ------------------------------------------------------------------
    // Command line

    #[test]
    fn parses_required_and_optional_arguments() {
        let argv: Vec<OsString> = [
            "--socket",
            "/run/skybox/bridge.sock",
            "--state-dir",
            "/state/session",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            parse_args(&argv).unwrap(),
            Args {
                socket: PathBuf::from("/run/skybox/bridge.sock"),
                state_dir: PathBuf::from("/state/session"),
                provenance_dir: None,
                parent_pid: 0,
            }
        );

        let argv: Vec<OsString> = [
            "--socket=/run/skybox/bridge.sock",
            "--state-dir=/state/session",
            "--provenance-dir=/state/provenance",
            "--parent-pid=123",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(
            parse_args(&argv).unwrap(),
            Args {
                socket: PathBuf::from("/run/skybox/bridge.sock"),
                state_dir: PathBuf::from("/state/session"),
                provenance_dir: Some(PathBuf::from("/state/provenance")),
                parent_pid: 123,
            }
        );
    }

    #[test]
    fn rejects_missing_or_unknown_arguments() {
        let parse = |arguments: &[&str]| -> Result<Args, String> {
            let argv: Vec<OsString> = arguments.iter().map(OsString::from).collect();
            parse_args(&argv)
        };
        assert_eq!(
            parse(&["--state-dir", "/state"]).unwrap_err(),
            "the following argument is required: --socket"
        );
        assert_eq!(
            parse(&["--socket", "/run/bridge.sock"]).unwrap_err(),
            "the following argument is required: --state-dir"
        );
        assert_eq!(
            parse(&["--bogus", "1000"]).unwrap_err(),
            "unrecognized argument: --bogus"
        );
        assert_eq!(
            parse(&[
                "--socket",
                "/run/bridge.sock",
                "--state-dir",
                "/state",
                "--parent-pid",
                "x"
            ])
            .unwrap_err(),
            "argument --parent-pid: not a number"
        );
    }

    // ------------------------------------------------------------------
    // Socket and state directory validation

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn private_dir(path: &Path) {
        fs::create_dir(path).unwrap();
        set_mode(path, 0o700);
    }

    #[test]
    fn socket_name_must_be_bridge_sock() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("run");
        private_dir(&directory);
        let uid = geteuid().as_raw();
        for name in [
            "other.sock",
            "bridge-1.sock",
            "abridge.sock",
            "bridge.sock.tmp",
            "bridge",
        ] {
            let socket = directory.join(name);
            let error = validate_socket_path(&socket, uid).unwrap_err();
            assert_eq!(
                error,
                format!("socket must be named {SOCKET_NAME}"),
                "{name}"
            );
        }

        let socket = directory.join("bridge.sock");
        assert_eq!(
            validate_socket_path(&socket, uid).unwrap(),
            (socket.clone(), directory.clone())
        );
    }

    #[test]
    fn socket_directory_must_exist_be_a_directory_and_match_owner_and_mode() {
        let temp = tempfile::tempdir().unwrap();
        let uid = geteuid().as_raw();

        let missing = temp.path().join("missing/bridge.sock");
        let error = validate_socket_path(&missing, uid).unwrap_err();
        assert!(error.starts_with("socket directory is missing:"), "{error}");

        let file = temp.path().join("not-a-dir");
        fs::write(&file, b"").unwrap();
        assert_eq!(
            validate_socket_path(&file.join("bridge.sock"), uid).unwrap_err(),
            format!("socket directory is not a directory: {}", file.display())
        );

        let directory = temp.path().join("run");
        private_dir(&directory);
        let socket = directory.join("bridge.sock");
        assert_eq!(
            validate_socket_path(&socket, uid.wrapping_add(1)).unwrap_err(),
            "socket directory is not owned by the bridge user"
        );
        assert_eq!(
            validate_socket_path(&socket, uid).unwrap(),
            (socket.clone(), directory.clone())
        );

        let loose = temp.path().join("loose");
        fs::create_dir(&loose).unwrap();
        set_mode(&loose, 0o755);
        assert_eq!(
            validate_socket_path(&loose.join("bridge.sock"), uid).unwrap_err(),
            "socket directory must have no group or other permissions"
        );

        let group_only = temp.path().join("group-only");
        fs::create_dir(&group_only).unwrap();
        set_mode(&group_only, 0o750);
        assert_eq!(
            validate_socket_path(&group_only.join("bridge.sock"), uid).unwrap_err(),
            "socket directory must have no group or other permissions"
        );

        let real = temp.path().join("real-run");
        private_dir(&real);
        let link = temp.path().join("link-run");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            validate_socket_path(&link.join("bridge.sock"), uid).unwrap_err(),
            format!("socket directory must not be a symlink: {}", link.display())
        );
    }

    #[test]
    fn socket_paths_are_made_absolute_and_normalized() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("run");
        private_dir(&directory);
        let uid = geteuid().as_raw();
        let unnormalized = directory
            .join("..")
            .join(directory.file_name().expect("socket dir has a name"))
            .join("bridge.sock");
        let (socket, found) = validate_socket_path(&unnormalized, uid).unwrap();
        assert_eq!(socket, normalize_path(&unnormalized));
        assert_eq!(found, normalize_path(&directory));
    }

    #[test]
    fn state_directory_must_exist_be_a_directory_and_match_owner_and_mode() {
        let temp = tempfile::tempdir().unwrap();
        let uid = geteuid().as_raw();

        let missing = temp.path().join("missing");
        let error = validate_state_directory(&missing, uid).unwrap_err();
        assert!(error.starts_with("state directory is missing:"), "{error}");

        let file = temp.path().join("not-a-dir");
        fs::write(&file, b"").unwrap();
        assert_eq!(
            validate_state_directory(&file, uid).unwrap_err(),
            format!("state directory is not a directory: {}", file.display())
        );

        let directory = temp.path().join("state");
        private_dir(&directory);
        assert_eq!(
            validate_state_directory(&directory, uid.wrapping_add(1)).unwrap_err(),
            "state directory is not owned by the bridge user"
        );
        assert!(validate_state_directory(&directory, uid).is_ok());

        let loose = temp.path().join("loose-state");
        fs::create_dir(&loose).unwrap();
        set_mode(&loose, 0o755);
        assert_eq!(
            validate_state_directory(&loose, uid).unwrap_err(),
            "state directory must have no group or other permissions"
        );

        let link = temp.path().join("link-state");
        std::os::unix::fs::symlink(&directory, &link).unwrap();
        assert_eq!(
            validate_state_directory(&link, uid).unwrap_err(),
            format!("state directory must not be a symlink: {}", link.display())
        );
        assert!(open_state(&link).is_err());
    }

    #[test]
    fn open_state_creates_private_origins_and_audit_log() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        private_dir(&state);
        let (_state_fd, _origins_fd, _audit) = open_state(&state).unwrap();

        let origins = fs::symlink_metadata(state.join("origins")).unwrap();
        assert!(origins.is_dir());
        assert_eq!(origins.mode() & 0o777, 0o700);
        let audit = fs::symlink_metadata(state.join("audit.log")).unwrap();
        assert!(audit.is_file());
        assert_eq!(audit.mode() & 0o777, 0o600);

        // Existing state files are tightened to the same private modes.
        set_mode(&state.join("origins"), 0o755);
        set_mode(&state.join("audit.log"), 0o644);
        let (_state_fd, _origins_fd, _audit) = open_state(&state).unwrap();
        assert_eq!(
            fs::symlink_metadata(state.join("origins")).unwrap().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(state.join("audit.log"))
                .unwrap()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn open_state_refuses_symlinked_origins_or_audit_log() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        fs::create_dir(&target).unwrap();
        let state = temp.path().join("state");
        private_dir(&state);
        std::os::unix::fs::symlink(&target, state.join("origins")).unwrap();
        assert!(open_state(&state).is_err());

        let state = temp.path().join("state-audit");
        private_dir(&state);
        let target_file = temp.path().join("target.log");
        fs::write(&target_file, b"").unwrap();
        fs::create_dir(state.join("origins")).unwrap();
        set_mode(&state.join("origins"), 0o700);
        std::os::unix::fs::symlink(&target_file, state.join("audit.log")).unwrap();
        assert!(open_state(&state).is_err());
    }

    #[test]
    fn bind_socket_removes_a_stale_socket_and_sets_private_mode() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("run");
        private_dir(&directory);
        let socket_path = directory.join("bridge.sock");

        let stale = UnixListener::bind(&socket_path).unwrap();
        drop(stale);
        assert!(socket_path.exists());

        let (listener, inode) = bind_socket(&socket_path).unwrap();
        let metadata = fs::symlink_metadata(&socket_path).unwrap();
        assert_eq!(metadata.ino(), inode);
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), geteuid().as_raw());
        drop(listener);
    }

    #[test]
    fn pid_file_is_private_and_only_removed_while_it_holds_our_pid() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        private_dir(&state);
        let (state_fd, _origins_fd, _audit) = open_state(&state).unwrap();
        let pid_path = state.join("bridge.pid");

        write_pid_file(&state_fd, 4242).unwrap();
        assert_eq!(fs::read_to_string(&pid_path).unwrap(), "4242\n");
        let metadata = fs::symlink_metadata(&pid_path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), geteuid().as_raw());

        fs::write(&pid_path, "9999\n").unwrap();
        remove_pid_file_if_ours(&state_fd, 4242);
        assert!(pid_path.exists(), "another bridge's pid file is kept");

        fs::write(&pid_path, "4242\n").unwrap();
        remove_pid_file_if_ours(&state_fd, 4242);
        assert!(!pid_path.exists());

        remove_pid_file_if_ours(&state_fd, 4242);
    }

    #[test]
    fn write_pid_file_refuses_a_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        private_dir(&state);
        let (state_fd, _origins_fd, _audit) = open_state(&state).unwrap();
        let target = temp.path().join("elsewhere");
        fs::write(&target, "9999\n").unwrap();
        std::os::unix::fs::symlink(&target, state.join("bridge.pid")).unwrap();
        assert!(write_pid_file(&state_fd, 4242).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "9999\n");
    }

    // ------------------------------------------------------------------
    // Session record and origins

    const FAKE_REMOTE: &str = "git@github.com:owner/repo.git";

    fn open_test_state(state: &Path) -> (Context, File) {
        let (state_fd, origins_fd, audit_file) = open_state(state).unwrap();
        (
            Context {
                state_dir: state_fd,
                origins_fd,
                provenance: None,
            },
            audit_file,
        )
    }

    fn make_project(parent: &Path, name: &str) -> PathBuf {
        let project = parent.join(name);
        fs::create_dir_all(project.join(".git/objects/info")).unwrap();
        fs::create_dir_all(project.join(".git/refs/heads")).unwrap();
        fs::write(project.join(".git/config"), "").unwrap();
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::canonicalize(project).unwrap()
    }

    fn make_plain_project(parent: &Path, name: &str) -> PathBuf {
        let project = parent.join(name);
        fs::create_dir(&project).unwrap();
        fs::canonicalize(project).unwrap()
    }

    fn record_json(projects: &[&Path], exports: &[(&str, &Path)]) -> Value {
        let projects: Vec<Value> = projects
            .iter()
            .map(|project| json!(project.to_string_lossy()))
            .collect();
        let exports: Vec<Value> = exports
            .iter()
            .map(|(name, path)| {
                let path = path.to_string_lossy();
                json!({
                    "name": name,
                    "path": path,
                    "source": path,
                })
            })
            .collect();
        json!({
            "version": 1,
            "session_id": "project-0123456789ab",
            "projects": projects,
            "exports": exports,
            "image_override": null,
            "container_name": "skybox-project-0123456789ab",
            "bridge": null,
        })
    }

    fn write_json(path: &Path, value: &Value) {
        fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn write_record(state: &Path, value: &Value) {
        write_json(&state.join("record.json"), value);
    }

    fn write_origin(state: &Path, name: &str, source: &Path, remote: &str) {
        let origins = state.join("origins");
        if !origins.exists() {
            fs::create_dir(&origins).unwrap();
            set_mode(&origins, 0o700);
        }
        write_json(
            &origins.join(name),
            &json!({"source": source.to_string_lossy(), "remote": remote}),
        );
    }

    struct BridgeFixture {
        _temp: tempfile::TempDir,
        base: PathBuf,
        project: PathBuf,
        state: PathBuf,
        context: Context,
        audit_path: PathBuf,
        audit: Audit,
    }

    impl BridgeFixture {
        fn new(with_git: bool) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().to_path_buf();
            let project = if with_git {
                make_project(&base, "project")
            } else {
                make_plain_project(&base, "project")
            };
            let state = base.join("state");
            fs::create_dir(&state).unwrap();
            set_mode(&state, 0o700);
            let (context, audit_file) = open_test_state(&state);
            let audit_path = state.join("audit.log");
            let audit = Audit::new(audit_file);
            Self {
                _temp: temp,
                base,
                project,
                state,
                context,
                audit_path,
                audit,
            }
        }

        fn write_default_record(&self) -> Value {
            let record = record_json(&[&self.project], &[("project", &self.project)]);
            write_record(&self.state, &record);
            record
        }

        fn ready(with_git: bool) -> Self {
            let fixture = Self::new(with_git);
            fixture.write_default_record();
            write_origin(&fixture.state, "project", &fixture.project, FAKE_REMOTE);
            fixture
        }

        fn audit_records(&self) -> Vec<Value> {
            fs::read_to_string(&self.audit_path)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
    }

    fn path_text(path: &Path) -> String {
        path.to_str().expect("test path is UTF-8").to_owned()
    }

    fn refusal_of(result: Result<ResolvedExport, CapabilityError>) -> Refusal {
        match result {
            Err(CapabilityError::Refused(refusal)) => refusal,
            Err(CapabilityError::Internal { kind, detail }) => {
                panic!("unexpected internal error {kind}: {detail}")
            }
            Ok(_) => panic!("expected a refusal"),
        }
    }

    #[test]
    fn missing_record_is_refused_and_removing_it_after_context_creation_refuses_the_next_call() {
        let fixture = BridgeFixture::new(false);
        let repo = path_text(&fixture.project);

        let refusal = refusal_of(resolve_recorded(&fixture.context, &repo));
        assert_eq!(refusal.message, RECORD_MISSING);
        assert!(!refusal.is_not_exported());

        // The context holds only directory descriptors, so a record written
        // after context creation is seen immediately.
        fixture.write_default_record();
        write_origin(&fixture.state, "project", &fixture.project, FAKE_REMOTE);
        assert!(resolve_recorded(&fixture.context, &repo).is_ok());

        fs::remove_file(fixture.state.join("record.json")).unwrap();
        let mut fixture = fixture;
        let mut log = Vec::new();
        let request = tool_call("list_issues", json!({"repo": repo}));
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(response["result"]["content"][0]["text"], RECORD_MISSING);
        let audit = fixture.audit_records();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["kind"], "error");
        assert_eq!(audit[0]["error"], RECORD_MISSING);
    }

    #[test]
    fn corrupt_invalid_and_symlinked_records_are_refused() {
        let fixture = BridgeFixture::new(false);
        let record_path = fixture.state.join("record.json");

        let write_raw = |contents: &[u8]| {
            match fs::remove_file(&record_path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => panic!("could not reset record: {err}"),
            }
            fs::write(&record_path, contents).unwrap();
        };
        let assert_corrupt = |label: &str| {
            let error = read_session_record(&fixture.context.state_dir).unwrap_err();
            assert_eq!(error.message, RECORD_CORRUPT, "{label}");
            assert!(!error.is_not_exported(), "{label}");
        };

        write_raw(b"{not json");
        assert_corrupt("not JSON");

        write_raw(b"[1,2,3]");
        assert_corrupt("not an object");

        let project = path_text(&fixture.project);
        let base_record = record_json(&[&fixture.project], &[("project", &fixture.project)]);
        let mut cases: Vec<(&str, Value)> = Vec::new();
        for (label, mutate) in [
            ("missing version", 0),
            ("wrong version", 1),
            ("string version", 2),
            ("float version", 3),
            ("missing projects", 4),
            ("empty projects", 5),
            ("relative project", 6),
            ("non-string project", 7),
            ("missing exports", 8),
            ("non-array exports", 9),
            ("export missing source", 10),
            ("export non-string name", 11),
            ("export non-string path", 12),
            ("export non-string source", 13),
            ("empty exports", 14),
            ("relative export path", 15),
            ("relative export source", 16),
            ("empty export name", 17),
            ("dotdot export name", 18),
            ("slash export name", 19),
        ] {
            let mut record = base_record.clone();
            let object = record.as_object_mut().unwrap();
            match mutate {
                0 => {
                    object.remove("version");
                }
                1 => {
                    object.insert("version".to_owned(), json!(2));
                }
                2 => {
                    object.insert("version".to_owned(), json!("1"));
                }
                3 => {
                    object.insert("version".to_owned(), json!(1.0));
                }
                4 => {
                    object.remove("projects");
                }
                5 => {
                    object.insert("projects".to_owned(), json!([]));
                }
                6 => {
                    object.insert("projects".to_owned(), json!(["relative/project"]));
                }
                7 => {
                    object.insert("projects".to_owned(), json!([7]));
                }
                8 => {
                    object.remove("exports");
                }
                9 => {
                    object.insert("exports".to_owned(), json!({}));
                }
                10 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "project", "path": project}]),
                    );
                }
                11 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": 7, "path": project, "source": project}]),
                    );
                }
                12 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "project", "path": 7, "source": project}]),
                    );
                }
                13 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "project", "path": project, "source": 7}]),
                    );
                }
                14 => {
                    object.insert("exports".to_owned(), json!([]));
                }
                15 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "project", "path": "relative/path", "source": project}]),
                    );
                }
                16 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "project", "path": project, "source": "relative/source"}]),
                    );
                }
                17 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "", "path": project, "source": project}]),
                    );
                }
                18 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "..", "path": project, "source": project}]),
                    );
                }
                19 => {
                    object.insert(
                        "exports".to_owned(),
                        json!([{"name": "a/b", "path": project, "source": project}]),
                    );
                }
                _ => unreachable!(),
            }
            cases.push((label, record));
        }
        for (label, record) in cases {
            write_raw(&serde_json::to_vec(&record).unwrap());
            assert_corrupt(label);
        }

        // Missing projects/exports fields on the base shape are also tested
        // above; an empty projects array is invalid because there must be at
        // least one exported project.
        write_raw(b"{\"version\":1,\"projects\":[],\"exports\":[]}");
        assert_corrupt("empty projects array");

        // A symlinked record is not one we wrote.
        let target = fixture.base.join("elsewhere-record.json");
        write_json(
            &target,
            &record_json(&[&fixture.project], &[("project", &fixture.project)]),
        );
        fs::remove_file(&record_path).unwrap();
        std::os::unix::fs::symlink(&target, &record_path).unwrap();
        assert_corrupt("symlinked record");

        // A directory named record.json is not a regular file.
        fs::remove_file(&record_path).unwrap();
        fs::create_dir(&record_path).unwrap();
        assert_corrupt("directory record");

        // Extra fields are ignored.
        fs::remove_dir(&record_path).unwrap();
        let mut record = record_json(&[&fixture.project], &[("project", &fixture.project)]);
        record
            .as_object_mut()
            .unwrap()
            .insert("future_field".to_owned(), json!({"anything": true}));
        write_json(&record_path, &record);
        let parsed = read_session_record(&fixture.context.state_dir).unwrap();
        assert_eq!(parsed.projects, vec![fixture.project.clone()]);
        assert_eq!(parsed.exports.len(), 1);
        assert_eq!(parsed.exports[0].name, "project");
    }

    #[test]
    fn record_allowlist_and_exports_are_reread_on_every_call() {
        let fixture = BridgeFixture::ready(false);
        let other = make_plain_project(&fixture.base, "other");
        assert!(resolve_recorded(&fixture.context, &path_text(&fixture.project)).is_ok());

        write_record(
            &fixture.state,
            &record_json(&[&other], &[("other", &other)]),
        );
        write_origin(&fixture.state, "other", &other, FAKE_REMOTE);

        let refusal = refusal_of(resolve_recorded(
            &fixture.context,
            &path_text(&fixture.project),
        ));
        assert!(refusal.is_not_exported());
        let resolved = resolve_recorded(&fixture.context, &path_text(&other)).unwrap();
        assert_eq!(resolved.source_root, other);
        assert_eq!(resolved.recorded, FAKE_REMOTE);
    }

    #[test]
    fn export_without_a_matching_record_entry_is_refused() {
        let fixture = BridgeFixture::new(false);
        let other = make_plain_project(&fixture.base, "other");
        write_record(
            &fixture.state,
            &record_json(&[&fixture.project], &[("other", &other)]),
        );
        write_origin(&fixture.state, "other", &other, FAKE_REMOTE);

        let refusal = refusal_of(resolve_recorded(
            &fixture.context,
            &path_text(&fixture.project),
        ));
        assert_eq!(
            refusal.message,
            "no recorded export for this project; re-run `skybox` from the project"
        );
        assert!(!refusal.is_not_exported());
    }

    #[test]
    fn accepts_the_exported_project_root_and_subdirectories() {
        let fixture = BridgeFixture::ready(false);
        let subdirectory = fixture.project.join("src/deep");
        fs::create_dir_all(&subdirectory).unwrap();

        let resolved = resolve_recorded(&fixture.context, &path_text(&fixture.project)).unwrap();
        assert_eq!(resolved.allowed, vec![fixture.project.clone()]);
        assert_eq!(resolved.source_root, fixture.project);
        assert_eq!(resolved.source, fixture.project);
        assert_eq!(resolved.recorded, FAKE_REMOTE);

        let resolved = resolve_recorded(&fixture.context, &path_text(&subdirectory)).unwrap();
        assert_eq!(resolved.source_root, fixture.project);
        assert_eq!(resolved.source, subdirectory);
        assert_eq!(resolved.recorded, FAKE_REMOTE);

        // Record path spelling is normalized before matching the export key.
        let odd_spelling = fixture.project.join("src/..");
        write_record(
            &fixture.state,
            &record_json(&[&fixture.project], &[("project", &odd_spelling)]),
        );
        let resolved = resolve_recorded(&fixture.context, &path_text(&fixture.project)).unwrap();
        assert_eq!(resolved.source_root, fixture.project);
    }

    #[test]
    fn rejects_paths_outside_the_exported_project() {
        let fixture = BridgeFixture::ready(false);
        let outside = make_plain_project(&fixture.base, "outside");
        let refusal = refusal_of(resolve_recorded(&fixture.context, &path_text(&outside)));
        assert!(refusal.is_not_exported(), "{refusal:?}");

        let traversal = fixture.project.join("..").join("outside");
        let refusal = refusal_of(resolve_recorded(&fixture.context, &path_text(&traversal)));
        assert!(refusal.is_not_exported(), "{refusal:?}");
    }

    #[test]
    fn rejects_a_symlink_escaping_the_exported_project() {
        let fixture = BridgeFixture::ready(false);
        let secret = make_plain_project(&fixture.base, "secret");
        let escape = fixture.project.join("escape");
        std::os::unix::fs::symlink(&secret, &escape).unwrap();

        let refusal = refusal_of(resolve_recorded(&fixture.context, &path_text(&escape)));
        assert!(refusal.is_not_exported(), "{refusal:?}");
        assert!(
            refusal.message.contains("escape"),
            "unexpected refusal: {}",
            refusal.message
        );
    }

    #[test]
    fn a_session_worktree_refusal_carries_the_worktree_hint() {
        let fixture = BridgeFixture::ready(true);
        let worktree = fixture
            .base
            .join("sessions")
            .join("project-0123456789ab")
            .join("worktrees")
            .join("feature");
        fs::create_dir_all(&worktree).unwrap();
        fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}/.git/worktrees/feature\n",
                fixture.project.display()
            ),
        )
        .unwrap();

        let refusal = refusal_of(resolve_recorded(&fixture.context, &path_text(&worktree)));
        assert!(refusal.is_not_exported(), "{refusal:?}");
        assert!(
            refusal
                .message
                .contains("this is a git worktree, not an exported project"),
            "worktree hint missing: {}",
            refusal.message
        );
        assert!(
            refusal.message.contains("pass the exported project"),
            "worktree guidance missing: {}",
            refusal.message
        );
    }

    #[test]
    fn origin_errors_are_reported_clearly() {
        let fixture = BridgeFixture::ready(false);
        let repo = path_text(&fixture.project);
        let origin_path = fixture.state.join("origins/project");

        fs::remove_file(&origin_path).unwrap();
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "no recorded origin for this export; re-run `skybox` from the project"
        );

        fs::write(&origin_path, b"{not json").unwrap();
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "recorded origin is corrupt; re-run `skybox`"
        );

        write_json(&origin_path, &json!([1, 2, 3]));
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "recorded origin is corrupt; re-run `skybox`"
        );

        write_json(&origin_path, &json!({"source": 7, "remote": "x"}));
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "recorded origin is corrupt; re-run `skybox`"
        );

        write_json(
            &origin_path,
            &json!({"source": fixture.project.to_string_lossy(), "remote": 7}),
        );
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "recorded origin is corrupt; re-run `skybox`"
        );

        let other = make_plain_project(&fixture.base, "other");
        write_origin(&fixture.state, "project", &other, FAKE_REMOTE);
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "the export changed since the remote was recorded; re-run `skybox`"
        );

        write_origin(&fixture.state, "project", &fixture.project, "");
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "the session project has no origin remote"
        );

        // A symlinked origin record is corrupt.
        let target = fixture.base.join("elsewhere-origin");
        write_json(
            &target,
            &json!({"source": fixture.project.to_string_lossy(), "remote": FAKE_REMOTE}),
        );
        fs::remove_file(&origin_path).unwrap();
        std::os::unix::fs::symlink(&target, &origin_path).unwrap();
        assert_eq!(
            refusal_of(resolve_recorded(&fixture.context, &repo)).message,
            "recorded origin is corrupt; re-run `skybox`"
        );
    }

    #[test]
    fn reads_a_valid_origin_record_and_rejects_invalid_names() {
        let temp = tempfile::tempdir().unwrap();
        let source = make_plain_project(temp.path(), "project");
        let state = temp.path().join("state");
        private_dir(&state);
        let (state_fd, origins_fd, _audit) = open_state(&state).unwrap();
        write_origin(&state, "project", &source, FAKE_REMOTE);
        assert_eq!(
            read_recorded_origin(&origins_fd, "project", &source).unwrap(),
            FAKE_REMOTE
        );

        for key in ["", ".", "..", "a/b"] {
            assert_eq!(
                read_recorded_origin(&origins_fd, key, &source)
                    .unwrap_err()
                    .message,
                "invalid export name; re-run `skybox`"
            );
        }

        // An invalid export name in the record is refused as a corrupt record
        // before opening the origin.
        let record = record_json(&[&source], &[("..", &source)]);
        write_record(&state, &record);
        let context = Context {
            state_dir: state_fd,
            origins_fd,
            provenance: None,
        };
        assert_eq!(
            refusal_of(resolve_recorded(&context, &path_text(&source))).message,
            RECORD_CORRUPT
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
    fn a_not_exported_refusal_keeps_the_protocol_marker() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| -> Result<Value, CapabilityError> {
            Err(Refusal::not_exported("not an exported skybox project: /x").into())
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
        assert_eq!(
            response["error"]["message"],
            "not an exported skybox project: /x"
        );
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
    fn batch_requests_are_rejected_as_invalid_requests() {
        let mut fixture = AuditFixture::new();
        let mut open = |_arguments: &Value| Ok(json!({}));
        let batch = json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]);
        let (response, _) = call(&batch, &mut fixture.audit, &mut open);
        let response = response.unwrap();
        assert_eq!(response["error"]["code"], -32600);
        assert_eq!(response["error"]["message"], "invalid request");
        assert!(response["id"].is_null());
        assert!(fixture.lines().is_empty());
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

    const FAKE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const FAKE_URL: &str = "https://github.com/owner/repo/pull/42";

    /// Fake programs that answer the bridge's probes. The bridge itself never
    /// uses a shell; the test double may.
    const FAKE_TOOLS: &str = r#"#!/bin/sh
program=$(basename "$0")
args="$*"
if [ -n "${FAKE_BRIDGE_ARGV_LOG:-}" ]; then
    {
        printf '%s' "$program"
        for argument in "$@"; do
            printf ' %s' "$argument"
        done
        printf '\n'
    } >> "$FAKE_BRIDGE_ARGV_LOG"
fi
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
                *"--symref"*) printf 'ref: refs/heads/%s\tHEAD\n' "${FAKE_BRIDGE_DEFAULT:-main}" ;;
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

    // Close each file before renaming so it is never executable while open for writing.
    fn write_fake_tools(bin: &Path) {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir(bin).unwrap();
        for name in ["git", "gh"] {
            let path = bin.join(name);
            let temporary = bin.join(format!(
                ".{name}.{}.{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)
                    .unwrap();
                file.write_all(FAKE_TOOLS.as_bytes()).unwrap();
                file.set_permissions(fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            fs::rename(&temporary, &path).unwrap();
        }
    }

    fn fake_git_env(fixture: &BridgeFixture) -> Vec<(&'static str, OsString)> {
        vec![
            ("FAKE_BRIDGE_TOP", fixture.project.clone().into_os_string()),
            (
                "FAKE_BRIDGE_GITDIR",
                fixture.project.join(".git").into_os_string(),
            ),
            ("FAKE_BRIDGE_REMOTE", OsString::from(FAKE_REMOTE)),
            ("FAKE_BRIDGE_COMMIT", OsString::from(FAKE_COMMIT)),
            ("FAKE_BRIDGE_URL", OsString::from(FAKE_URL)),
        ]
    }

    #[test]
    fn open_pr_runs_the_whole_flow_against_fake_tools() {
        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);
        let fake = FakePath::install(&bin, fake_git_env(&fixture));
        let mut log = Vec::new();
        let repo = path_text(&fixture.project);
        let request = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "open_pr",
                "arguments": {
                    "repo": repo,
                    "branch": "feat/thing",
                    "title": "A title",
                    "body": "A body\n",
                },
            },
        });

        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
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

        let audit = fixture.audit_records();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], true);
        assert_eq!(audit[0]["url"], FAKE_URL);
        assert_eq!(audit[0]["branch"], "feat/thing");
        assert_eq!(
            audit[0]["repo"], repo,
            "the audit keeps the path the agent passed"
        );
        assert!(audit[0]["time"].is_u64());
    }

    #[test]
    fn an_explicit_base_must_exist_on_the_remote() {
        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);
        let fake = FakePath::install(&bin, fake_git_env(&fixture));
        let mut log = Vec::new();
        let repo = path_text(&fixture.project);
        let request = |id: u64| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": "open_pr",
                    "arguments": {
                        "repo": repo,
                        "branch": "feat/thing",
                        "base": "feat/parent",
                        "title": "A title",
                        "body": "A body\n",
                    },
                },
            })
        };

        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request(12)).unwrap();
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            "base branch does not exist on the remote: feat/parent"
        );

        // The parent branch is pushed (here: made visible on the fake remote).
        env::set_var("FAKE_BRIDGE_BASE", "feat/parent");
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request(13)).unwrap();
        env::remove_var("FAKE_BRIDGE_BASE");
        drop(fake);

        assert_eq!(response["result"]["isError"], false, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("{{\"url\":\"{FAKE_URL}\"}}")
        );

        let audit = fixture.audit_records();
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[0]["ok"], false);
        assert_eq!(audit[0]["base"], "feat/parent");
        assert_eq!(audit[1]["ok"], true);
        assert_eq!(audit[1]["base"], "feat/parent");
        assert_eq!(audit[1]["url"], FAKE_URL);
    }

    #[test]
    fn issue_verbs_run_the_whole_flow_against_fake_tools() {
        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);

        let list_payload = concat!(
            r#"[{"number":7,"title":"An issue","state":"OPEN","#,
            r#""url":"https://github.com/owner/repo/issues/7","#,
            r#""author":{"login":"someone"},"labels":[],"#,
            r#""createdAt":"2026-01-01T00:00:00Z"}]"#
        );
        let issue_payload = concat!(
            r#"{"number":7,"title":"An issue","#,
            r#""url":"https://github.com/owner/repo/issues/7","#,
            r#""body":"The body","comments":[{"#,
            r#""author":{"login":"reviewer"},"body":"A comment","#,
            r#""createdAt":"2026-01-01T00:01:00Z","#,
            r#""url":"https://github.com/owner/repo/issues/7#issuecomment-1"}]}"#
        );
        let created_url = "https://github.com/owner/repo/issues/9";
        let argv_log = fixture.base.join("argv.log");

        let fake = FakePath::install(
            &bin,
            vec![
                ("FAKE_BRIDGE_ISSUES", OsString::from(list_payload)),
                ("FAKE_BRIDGE_ISSUE", OsString::from(issue_payload)),
                ("FAKE_BRIDGE_ISSUE_URL", OsString::from(created_url)),
                ("FAKE_BRIDGE_ARGV_LOG", argv_log.clone().into_os_string()),
            ],
        );
        let mut log = Vec::new();
        let repo = path_text(&fixture.project);

        let list = handle_request(
            &fixture.context,
            &mut fixture.audit,
            &mut log,
            &tool_call(
                "list_issues",
                json!({"repo": repo, "state": "all", "limit": 5}),
            ),
        )
        .unwrap();
        assert_eq!(list["result"]["isError"], false, "{list}");
        let payload: Value =
            serde_json::from_str(list["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["issues"][0]["number"], 7);

        let get = handle_request(
            &fixture.context,
            &mut fixture.audit,
            &mut log,
            &tool_call("get_issue", json!({"repo": repo, "number": 7})),
        )
        .unwrap();
        assert_eq!(get["result"]["isError"], false, "{get}");
        let payload: Value =
            serde_json::from_str(get["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["issue"]["body"], "The body");
        assert_eq!(
            payload["issue"]["comments"][0]["author"]["login"],
            "reviewer"
        );
        assert_eq!(payload["issue"]["comments"][0]["body"], "A comment");
        assert_eq!(
            payload["issue"]["comments"][0]["createdAt"],
            "2026-01-01T00:01:00Z"
        );

        let created = handle_request(
            &fixture.context,
            &mut fixture.audit,
            &mut log,
            &tool_call(
                "create_issue",
                json!({"repo": repo, "title": "New issue", "body": "Details\n"}),
            ),
        )
        .unwrap();
        assert_eq!(created["result"]["isError"], false, "{created}");
        assert_eq!(
            created["result"]["content"][0]["text"],
            format!("{{\"url\":\"{created_url}\"}}")
        );

        drop(fake);

        let invocations = fs::read_to_string(&argv_log).unwrap();
        let issue_views: Vec<&str> = invocations
            .lines()
            .filter(|line| line.starts_with("gh issue view "))
            .collect();
        assert_eq!(issue_views.len(), 1, "{invocations}");
        assert_eq!(
            issue_views[0],
            "gh issue view --repo owner/repo 7 --json number,title,state,url,author,body,labels,createdAt,updatedAt,comments"
        );
        assert!(
            !issue_views[0].contains(" --comments"),
            "gh rejects --comments combined with --json: {issue_views:?}"
        );

        let audit = fixture.audit_records();
        assert_eq!(audit.len(), 3);
        assert_eq!(audit[0]["tool"], "list_issues");
        assert_eq!(audit[0]["state"], "all");
        assert_eq!(audit[0]["limit"], 5);
        assert_eq!(audit[0]["ok"], true);
        assert_eq!(audit[1]["tool"], "get_issue");
        assert_eq!(audit[1]["number"], 7);
        assert_eq!(audit[1]["ok"], true);
        assert_eq!(audit[2]["tool"], "create_issue");
        assert_eq!(audit[2]["url"], created_url);
        assert_eq!(audit[2]["title"], "New issue");
        assert_eq!(audit[2]["ok"], true);
    }

    #[test]
    fn default_branch_comes_from_the_recorded_remote() {
        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);
        let mut values = fake_git_env(&fixture);
        values.push(("FAKE_BRIDGE_DEFAULT", OsString::from("main")));
        let fake = FakePath::install(&bin, values);
        let mut log = Vec::new();
        let request = tool_call(
            "open_pr",
            json!({
                "repo": path_text(&fixture.project),
                "branch": "main",
                "title": "A title",
                "body": "A body\n",
            }),
        );
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        drop(fake);
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            "refusing to push to the default branch"
        );
    }

    #[test]
    fn edit_pr_edits_a_recorded_pr_and_refuses_an_unrecorded_one() {
        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);
        let state = State::open_or_create(&fixture.base.join("provenance")).unwrap();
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
        fixture.context.provenance = Some(state);
        let view = json!({
            "number": 42,
            "url": FAKE_URL,
            "state": "OPEN",
            "headRefName": "feat/thing",
            "baseRefName": "main",
            "isCrossRepository": false,
        });
        let mut values = fake_git_env(&fixture);
        values.push(("FAKE_BRIDGE_PR_VIEW", OsString::from(view.to_string())));
        let fake = FakePath::install(&bin, values);
        let mut log = Vec::new();
        let repo = path_text(&fixture.project);

        let request = tool_call(
            "edit_pr",
            json!({"repo": repo, "number": 42, "title": "A new title"}),
        );
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        assert_eq!(response["result"]["isError"], false, "{response}");
        let payload: Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["number"], 42);
        assert_eq!(payload["url"], FAKE_URL);

        let request = tool_call(
            "edit_pr",
            json!({"repo": repo, "number": 43, "title": "A new title"}),
        );
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        drop(fake);
        assert_eq!(response["result"]["isError"], true, "{response}");
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("skybox allow-pr 43"), "{text}");
    }

    #[test]
    fn a_granted_human_branch_is_updated_without_becoming_bridge_owned() {
        const REMOTE_SHA: &str = "1111111111111111111111111111111111111111";
        const LOCAL_SHA: &str = "2222222222222222222222222222222222222222";

        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);
        let state_path = fixture.base.join("provenance");
        let state = State::open_or_create(&state_path).unwrap();
        state
            .write_allow(&skybox_state::AllowRecord {
                owner: "owner".to_owned(),
                repo: "repo".to_owned(),
                number: 42,
            })
            .unwrap();
        fixture.context.provenance = Some(state);
        let observer = State::open_or_create(&state_path).unwrap();

        let pushed_marker = fixture.base.join("pushed");
        let granted = json!([{
            "number": 42,
            "headRefName": "topic/thing",
            "baseRefName": "main",
            "isCrossRepository": false,
        }]);
        let open = json!([{ "url": FAKE_URL }]);
        let mut values = fake_git_env(&fixture);
        values.extend([
            ("FAKE_BRIDGE_COMMIT", OsString::from(LOCAL_SHA)),
            ("FAKE_BRIDGE_REMOTE_COMMIT", OsString::from(REMOTE_SHA)),
            ("FAKE_BRIDGE_BASE", OsString::from("topic/thing")),
            ("FAKE_BRIDGE_PR_LIST_HEAD", OsString::from(granted.to_string())),
            ("FAKE_BRIDGE_PR_LIST_OPEN", OsString::from(open.to_string())),
            ("FAKE_BRIDGE_PUSHED", pushed_marker.clone().into_os_string()),
        ]);
        let fake = FakePath::install(&bin, values);
        let mut log = Vec::new();
        let request = tool_call(
            "open_pr",
            json!({
                "repo": path_text(&fixture.project),
                "branch": "topic/thing",
                "title": "A title",
                "body": "A body\n",
            }),
        );
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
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

        observer.remove_allow("owner", "repo", 42).unwrap();
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        drop(fake);
        assert_eq!(response["result"]["isError"], true, "{response}");
    }

    #[test]
    fn a_bridge_owned_branch_fast_forwards_and_refuses_a_moved_remote() {
        const REMOTE_SHA: &str = "1111111111111111111111111111111111111111";
        const LOCAL_SHA: &str = "2222222222222222222222222222222222222222";

        let mut fixture = BridgeFixture::ready(true);
        let bin = fixture.base.join("bin");
        write_fake_tools(&bin);
        let state_path = fixture.base.join("provenance");
        let state = State::open_or_create(&state_path).unwrap();
        state
            .write_push(&PushRecord {
                owner: "owner".to_owned(),
                repo: "repo".to_owned(),
                branch: "feat/thing".to_owned(),
                sha: REMOTE_SHA.to_owned(),
                number: None,
                base: None,
                url: None,
            })
            .unwrap();
        fixture.context.provenance = Some(state);
        let observer = State::open_or_create(&state_path).unwrap();

        let pushed_marker = fixture.base.join("pushed");
        let open = json!([{ "url": FAKE_URL }]);
        let mut values = fake_git_env(&fixture);
        values.extend([
            ("FAKE_BRIDGE_COMMIT", OsString::from(LOCAL_SHA)),
            ("FAKE_BRIDGE_REMOTE_COMMIT", OsString::from(REMOTE_SHA)),
            ("FAKE_BRIDGE_BASE", OsString::from("feat/thing")),
            ("FAKE_BRIDGE_PR_LIST_OPEN", OsString::from(open.to_string())),
            ("FAKE_BRIDGE_PUSHED", pushed_marker.clone().into_os_string()),
        ]);
        let fake = FakePath::install(&bin, values);
        let mut log = Vec::new();
        let request = tool_call(
            "open_pr",
            json!({
                "repo": path_text(&fixture.project),
                "branch": "feat/thing",
                "title": "A title",
                "body": "A body\n",
            }),
        );
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        assert_eq!(response["result"]["isError"], false, "{response}");
        assert_eq!(
            response["result"]["content"][0]["text"],
            format!("{{\"url\":\"{FAKE_URL}\"}}")
        );
        assert!(pushed_marker.exists(), "the owned branch was not pushed");
        let push = observer.read_push("owner", "repo", "feat/thing").unwrap();
        assert_eq!(push.sha, LOCAL_SHA);
        assert_eq!(push.url.as_deref(), Some(FAKE_URL));

        // The fake remote still points at the old recorded commit while the
        // record now names the local commit, so the next call is unproven.
        let response =
            handle_request(&fixture.context, &mut fixture.audit, &mut log, &request).unwrap();
        drop(fake);
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert!(response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("different commit"));
    }
}
