//! `skybox` — host-side launcher and session manager for one rootless Podman
//! container per project session.
//!
//! `skybox` keeps its cwd in the host project and stays the terminal's
//! foreground process-group leader while the in-container OpenCode TUI runs as
//! a child. It never forwards OpenCode flags implicitly; `skybox opencode ...`
//! is the explicit agent-side CLI. Remote capability authority stays in the
//! human-owned `skybox-bridge`.

#![forbid(unsafe_code)]

mod agent;
mod bridge;
mod config;
mod paths;
mod podman;
mod preflight;
mod session;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use agent::AgentLayer;
use config::Config;
use paths::{canonical_project, session_id, validate_project_path, Paths};
use podman::{ContainerSpec, SharedLayer};
use session::{BridgeState, SessionRecord};
use skybox_types::session::{exports_descriptor, ExportEntry};

const DEFAULT_VM: &str = "/usr/bin/skybox-vm";

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(code) => code,
    };
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    if code != 0 {
        std::process::exit(code);
    }
}

fn run() -> Result<(), i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();

    if is_vm_command(&args) {
        return vm_command(&args[1..]);
    }
    if is_list_command(&args) {
        return list_command(&args[1..]);
    }
    if is_unmount_command(&args) {
        return unmount_command(&args[1..]);
    }
    if is_session_command(&args) {
        return session_command(&args[1..]);
    }
    if is_opencode_command(&args) {
        return opencode_command(&args[1..]);
    }

    let mut positional = args;
    let flags = match parse_flags(&mut positional) {
        Ok(flags) => flags,
        Err(message) => {
            eprintln!("skybox: {message}");
            return Err(2);
        }
    };
    if flags.help {
        print_usage();
        return Ok(());
    }
    if flags.version {
        println!("skybox {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if let Some(extra) = positional.first() {
        if extra.to_str() == Some("--unmount") {
            eprintln!("skybox: `--unmount` is now the `skybox unmount [project]` subcommand");
            return Err(2);
        }
        eprintln!(
            "skybox: unexpected argument `{}` — `skybox` takes only its own flags",
            extra.to_string_lossy()
        );
        eprintln!(
            "skybox: use `skybox opencode ...` to run the OpenCode CLI in the agent container"
        );
        return Err(2);
    }
    launch(&flags)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Flags {
    bridge: bool,
    image: Option<OsString>,
    help: bool,
    version: bool,
}

impl Flags {
    fn image_name(&self) -> Result<Option<String>, i32> {
        match &self.image {
            None => Ok(None),
            Some(value) => match value.to_str() {
                Some(text) if !text.is_empty() => Ok(Some(text.to_owned())),
                _ => {
                    eprintln!("skybox: `--image` requires a non-empty UTF-8 image name");
                    Err(2)
                }
            },
        }
    }
}

/// Consume `skybox`'s own leading flags. Leftovers belong to the caller and
/// are rejected; OpenCode flags must follow the explicit `skybox opencode`.
fn parse_flags(args: &mut Vec<OsString>) -> Result<Flags, String> {
    let mut flags = Flags::default();
    while let Some(first) = args.first() {
        match first.to_str() {
            Some("--bridge") => {
                flags.bridge = true;
                args.remove(0);
            }
            Some("--help") | Some("-h") => {
                flags.help = true;
                args.remove(0);
            }
            Some("--version") | Some("-V") => {
                flags.version = true;
                args.remove(0);
            }
            Some("--image") => {
                args.remove(0);
                let Some(value) = args.first().cloned() else {
                    return Err("`--image` requires a value".to_owned());
                };
                flags.image = Some(value);
                args.remove(0);
            }
            Some(text) if text.starts_with("--image=") => {
                flags.image = Some(OsString::from(&text["--image=".len()..]));
                args.remove(0);
            }
            _ => break,
        }
    }
    Ok(flags)
}

fn print_usage() {
    println!(
        "skybox — run the OpenCode agent in a rootless Podman session container\n\
         \n\
         Usage:\n\
         \x20\x20skybox [--bridge] [--image <name>]  start or attach the current project's session\n\
         \x20\x20skybox list                          list sessions (project, session id, image, state)\n\
         \x20\x20skybox unmount [project|id]          stop and remove the session container and bridge, keep state\n\
         \x20\x20skybox session delete [project|id]   delete the session container, bridge and persistent state\n\
         \x20\x20skybox opencode <...>                run the agent-side OpenCode CLI in a container\n\
         \x20\x20skybox vm <...>                      manage the disposable test VM\n\
         \x20\x20skybox --version                     print the package version\n\
         \n\
         `--bridge` opts in to the human-owned capability bridge for this session\n\
         (one bridge/socket per session). `--image <name>` overrides the configured\n\
         image for this session. Project image selection comes from\n\
         $XDG_CONFIG_HOME/skybox/config.json (default ~/.config/skybox/config.json).\n\
         \n\
         OpenCode flags are not forwarded implicitly; use `skybox opencode ...`."
    );
}

// ---------------------------------------------------------------------------
// VM dispatch (unchanged, standalone human-run VM crate)
// ---------------------------------------------------------------------------

fn is_vm_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("vm")
}

fn vm_binary_from(value: Option<OsString>) -> PathBuf {
    value
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_VM))
}

fn vm_binary_from_env(value: Option<OsString>) -> PathBuf {
    vm_binary_from(value.filter(|value| !value.is_empty()))
}

fn vm_binary() -> PathBuf {
    vm_binary_from_env(std::env::var_os("SKYBOX_VM"))
}

fn vm_command(args: &[OsString]) -> Result<(), i32> {
    use std::os::unix::process::CommandExt;
    let binary = vm_binary();
    if !podman::is_executable(&binary) {
        eprintln!(
            "skybox: {} not found — install opencode-skybox or build the dev binary with \
             `cargo build --release --manifest-path vm/Cargo.toml` and set SKYBOX_VM",
            binary.display()
        );
        return Err(127);
    }
    let mut command = Command::new(&binary);
    if args.is_empty() {
        command.arg("--help");
    } else {
        command.args(args);
    }
    let error = command.exec();
    eprintln!("skybox: could not run {}: {error}", binary.display());
    Err(if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        1
    })
}

// ---------------------------------------------------------------------------
// Session commands
// ---------------------------------------------------------------------------

fn is_list_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("list")
}

fn is_unmount_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("unmount")
}

fn is_session_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("session")
}

fn is_opencode_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("opencode")
}

fn wants_help(arg: &OsStr) -> bool {
    matches!(arg.to_str(), Some("--help") | Some("-h"))
}

fn load_paths() -> Result<Paths, i32> {
    Paths::from_env().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })
}

fn load_paths_and_config() -> Result<(Paths, Config), i32> {
    let paths = load_paths()?;
    let config = Config::load(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    Ok((paths, config))
}

fn current_directory() -> Result<PathBuf, i32> {
    std::env::current_dir().map_err(|error| {
        eprintln!("skybox: could not read the current directory: {error}");
        1
    })
}

fn record_effective_image(config: &Config, record: &SessionRecord) -> String {
    if let Some(override_name) = &record.image_override {
        return override_name.clone();
    }
    record
        .projects
        .first()
        .map(|project| config.select_project_image(project))
        .unwrap_or_else(|| config.default_image.clone())
}

fn list_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) {
            print_usage();
            return Ok(());
        }
        eprintln!("skybox: `skybox list` takes no arguments");
        return Err(2);
    }
    let (paths, config) = load_paths_and_config()?;
    let records = session::list_records(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    if records.is_empty() {
        println!("skybox: no sessions");
        return Ok(());
    }
    let podman = preflight::resolve_podman_binary();
    let rows: Vec<(String, String, String, String)> = records
        .iter()
        .map(|record| {
            let project = record
                .projects
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let image = record_effective_image(&config, record);
            let state = match &podman {
                Some(podman) => podman::container_state(podman, &record.container_name),
                None => "stopped",
            };
            (project, record.session_id.clone(), image, state.to_owned())
        })
        .collect();
    let headers = ("PROJECT", "SESSION", "IMAGE", "STATE");
    let widths = [
        rows.iter()
            .map(|row| row.0.chars().count())
            .max()
            .unwrap_or(0)
            .max(headers.0.len()),
        rows.iter()
            .map(|row| row.1.chars().count())
            .max()
            .unwrap_or(0)
            .max(headers.1.len()),
        rows.iter()
            .map(|row| row.2.chars().count())
            .max()
            .unwrap_or(0)
            .max(headers.2.len()),
        rows.iter()
            .map(|row| row.3.chars().count())
            .max()
            .unwrap_or(0)
            .max(headers.3.len()),
    ];
    println!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}",
        headers.0,
        headers.1,
        headers.2,
        headers.3,
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3]
    );
    for row in &rows {
        println!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}",
            row.0,
            row.1,
            row.2,
            row.3,
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3]
        );
    }
    println!("close one: skybox unmount <project|id>");
    Ok(())
}

fn resolve_target_record(paths: &Paths, target: Option<&OsStr>) -> Result<SessionRecord, i32> {
    let records = session::list_records(paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let cwd = current_directory()?;
    session::find_session(&records, target, &cwd).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })
}

fn podman_for_state_commands() -> Result<PathBuf, i32> {
    podman::podman_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })
}

fn unmount_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) {
            print_usage();
            return Ok(());
        }
    }
    if args.len() > 1 {
        eprintln!("skybox: `skybox unmount` takes at most one project or session id");
        return Err(2);
    }
    let paths = load_paths()?;
    let record = resolve_target_record(&paths, args.first().map(|arg| arg.as_os_str()))?;
    let podman = podman_for_state_commands()?;
    podman::remove_container(&podman, &record.container_name)?;
    let state_dir = paths.session_state_dir(&record.session_id);
    bridge::stop_session_bridge(&paths, &record.session_id, &state_dir).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    if record.bridge.is_some() {
        let mut updated = record.clone();
        updated.bridge = None;
        session::write_record(&state_dir, &updated).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
    }
    println!(
        "skybox: closed session {} for {} — state kept at {}",
        record.session_id,
        record
            .projects
            .first()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "?".to_owned()),
        paths.session_data_dir(&record.session_id).display()
    );
    Ok(())
}

fn session_command(args: &[OsString]) -> Result<(), i32> {
    if args.first().is_some_and(|arg| wants_help(arg)) {
        print_usage();
        return Ok(());
    }
    let Some(subcommand) = args.first().and_then(|arg| arg.to_str()) else {
        eprintln!("skybox: `skybox session` requires a subcommand (`delete`)");
        return Err(2);
    };
    match subcommand {
        "delete" => session_delete_command(&args[1..]),
        other => {
            eprintln!("skybox: unknown session subcommand `{other}` — use `skybox session delete [project|id]`");
            Err(2)
        }
    }
}

fn session_delete_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) {
            print_usage();
            return Ok(());
        }
    }
    if args.len() > 1 {
        eprintln!("skybox: `skybox session delete` takes at most one project or session id");
        return Err(2);
    }
    let paths = load_paths()?;
    let record = resolve_target_record(&paths, args.first().map(|arg| arg.as_os_str()))?;
    let podman = podman_for_state_commands()?;
    podman::remove_container(&podman, &record.container_name)?;
    let state_dir = paths.session_state_dir(&record.session_id);
    bridge::stop_session_bridge(&paths, &record.session_id, &state_dir).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let data_dir = paths.session_data_dir(&record.session_id);
    let runtime_dir = paths.session_runtime_dir(&record.session_id);
    for directory in [&data_dir, &state_dir, &runtime_dir] {
        session::remove_dir_leaf(directory).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
    }
    println!(
        "skybox: deleted session {} for {}",
        record.session_id,
        record
            .projects
            .first()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "?".to_owned())
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared setup
// ---------------------------------------------------------------------------

fn ensure_session_directories(
    paths: &Paths,
    session_id: &str,
    project: &Path,
) -> Result<(PathBuf, PathBuf, AgentLayer), String> {
    let data_dir = paths.session_data_dir(session_id);
    let home = data_dir.join("home");
    session::ensure_private_dir(&data_dir)?;
    session::ensure_private_dir(&data_dir.join("worktrees"))?;
    session::ensure_private_dir(&home)?;
    // Mount targets inside the path-identical session home; the actual shared
    // config/auth mounts hide these placeholders.
    session::ensure_private_dir(&home.join(".config"))?;
    session::ensure_private_dir(&home.join(".config/opencode"))?;
    session::ensure_private_dir(&home.join(".local"))?;
    session::ensure_private_dir(&home.join(".local/share"))?;
    session::ensure_private_dir(&home.join(".local/share/opencode"))?;
    session::ensure_private_file(&home.join(".local/share/opencode/auth.json"), "")?;
    // The shared V2 credential directory is bind-mounted read-only over this
    // target; keep the mount point so the nested directory mount target exists.
    session::ensure_private_dir(&home.join(".local/share/opencode/credentials"))?;
    // The shared global AGENTS.md is bind-mounted read-only over this target;
    // keep a placeholder so the mount target exists inside the session mount.
    session::ensure_private_file(&home.join(".config/opencode/AGENTS.md"), "")?;

    let layer = AgentLayer::for_paths(paths);
    layer.initialize()?;
    let _ = project;
    Ok((data_dir, home, layer))
}

fn ensure_session_runtime(paths: &Paths, session_id: &str) -> Result<PathBuf, String> {
    session::ensure_private_dir(&paths.runtime_home)?;
    session::ensure_private_dir(&paths.sessions_runtime_root())?;
    let runtime_dir = paths.session_runtime_dir(session_id);
    session::ensure_private_dir(&runtime_dir)?;
    Ok(runtime_dir)
}

fn export_entries(record: &SessionRecord) -> Vec<ExportEntry> {
    record
        .exports
        .iter()
        .map(|export| ExportEntry {
            name: export.name.clone(),
            path: export.path.to_string_lossy().into_owned(),
            source: export.source.to_string_lossy().into_owned(),
        })
        .collect()
}

fn descriptor_for(record: &SessionRecord) -> String {
    exports_descriptor(&export_entries(record)).to_string()
}

fn shared_layer(layer: &AgentLayer) -> SharedLayer {
    SharedLayer {
        config_dir: layer.config_dir.clone(),
        auth_file: layer.auth_file.clone(),
        credentials_dir: layer.credentials_dir.clone(),
        agents_md: layer.agents_md.clone(),
    }
}

fn session_spec(
    record: &SessionRecord,
    image_name: &str,
    image_ref: &str,
    data_dir: &Path,
    runtime_dir: &Path,
    layer: &AgentLayer,
) -> ContainerSpec {
    let project = record
        .projects
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/"));
    ContainerSpec {
        container_name: Some(record.container_name.clone()),
        session_id: Some(record.session_id.clone()),
        image_name: image_name.to_owned(),
        image_ref: image_ref.to_owned(),
        project: Some(project.clone()),
        session_dir: Some(data_dir.to_path_buf()),
        home: data_dir.join("home"),
        workdir: project,
        shared: shared_layer(layer),
        opencode_data_dir: None,
        runtime_dir: Some(runtime_dir.to_path_buf()),
        exports_descriptor: descriptor_for(record),
    }
}

fn ignore_terminal_interrupts() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let _ = signal_hook::flag::register(
        signal_hook::consts::SIGINT,
        Arc::new(AtomicBool::new(false)),
    );
    let _ = signal_hook::flag::register(
        signal_hook::consts::SIGQUIT,
        Arc::new(AtomicBool::new(false)),
    );
}

fn run_chat(podman: &Path, container_name: &str) -> Result<(), i32> {
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    let mut child = match podman::chat_command(podman, container_name).spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!("skybox: could not run podman exec: {error}");
            return Err(if error.kind() == io::ErrorKind::NotFound {
                127
            } else {
                1
            });
        }
    };
    ignore_terminal_interrupts();
    match child.wait() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(exit_code(status)),
        Err(error) => {
            eprintln!("skybox: could not wait for the chat client: {error}");
            Err(1)
        }
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

// ---------------------------------------------------------------------------
// Shared OpenCode credential sync
// ---------------------------------------------------------------------------

/// What an `opencode` invocation can do to provider credentials. OpenCode V2
/// stores credentials in the per-session sqlite database, so the launcher
/// pulls the shared `auth export` snapshot before invocations that can read
/// credentials and pushes the session's credentials back afterwards when the
/// invocation can change them.
struct AuthSync {
    export: bool,
}

/// Credential-affecting `opencode` invocations: `auth <subcommand>` without
/// help/version flags. Only mutating auth subcommands export back to the
/// shared layer.
fn auth_sync(args: &[OsString]) -> Option<AuthSync> {
    if args.first().and_then(|arg| arg.to_str()) != Some("auth") {
        return None;
    }
    if args
        .iter()
        .any(|arg| matches!(arg.to_str(), Some("--help" | "-h" | "--version" | "-v")))
    {
        return None;
    }
    let export = matches!(
        args.get(1).and_then(|arg| arg.to_str()),
        Some("login" | "logout" | "import" | "switch")
    );
    Some(AuthSync { export })
}

/// Where credential sync commands run: inside a running session container, or
/// in a one-off container built from `spec`.
enum CredentialTarget<'a> {
    Exec {
        podman: &'a Path,
        container: &'a str,
        workdir: &'a Path,
    },
    OneOff {
        podman: &'a Path,
        spec: &'a ContainerSpec,
    },
}

impl CredentialTarget<'_> {
    fn command(&self, args: &[OsString], tty: bool) -> Command {
        match self {
            CredentialTarget::Exec {
                podman,
                container,
                workdir,
            } => podman::exec_command(podman, container, workdir, args, tty),
            CredentialTarget::OneOff { podman, spec } => {
                podman::one_off_command(podman, spec, args, tty)
            }
        }
    }
}

/// Parse and validate the JSON array printed by `opencode auth export`.
fn parse_credentials(text: &str) -> Result<Vec<serde_json::Value>, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("is not valid JSON: {error}"))?;
    let Some(items) = value.as_array() else {
        return Err("is not a JSON array printed by `opencode auth export`".to_owned());
    };
    for (index, item) in items.iter().enumerate() {
        let has_id = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| !id.is_empty());
        let has_integration = item
            .get("integrationID")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| !id.is_empty());
        if !has_id || !has_integration {
            return Err(format!(
                "credential at index {index} has no id/integrationID"
            ));
        }
    }
    Ok(items.clone())
}

/// Read the shared snapshot. `Ok(None)` means the snapshot has never been
/// written (first use or upgrade from a layout without shared V2 creds);
/// a present snapshot, even `[]`, is authoritative.
fn read_shared_credentials(path: &Path) -> Result<Option<Vec<serde_json::Value>>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    parse_credentials(&text)
        .map(Some)
        .map_err(|error| format!("{} {error}", path.display()))
}

fn stderr_excerpt(output: &std::process::Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        format!("exit {}", output.status.code().unwrap_or(1))
    } else {
        trimmed.lines().take(4).collect::<Vec<_>>().join(" | ")
    }
}

fn run_auth_command(
    target: &CredentialTarget,
    args: &[OsString],
    label: &str,
) -> Result<std::process::Output, String> {
    let output = target
        .command(args, false)
        .output()
        .map_err(|error| format!("could not run podman: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`opencode {label}` failed: {}",
            stderr_excerpt(&output)
        ));
    }
    Ok(output)
}

fn export_session_credentials(
    target: &CredentialTarget,
) -> Result<(String, Vec<serde_json::Value>), String> {
    let args = [OsString::from("auth"), OsString::from("export")];
    let output = run_auth_command(target, &args, "auth export")?;
    let text = String::from_utf8(output.stdout)
        .map_err(|_| "`opencode auth export` output is not UTF-8".to_owned())?;
    let items =
        parse_credentials(&text).map_err(|error| format!("`opencode auth export` {error}"))?;
    Ok((text, items))
}

fn export_shared_credentials(
    target: &CredentialTarget,
    credentials_file: &Path,
) -> Result<(), String> {
    let (text, _) = export_session_credentials(target)?;
    let mut content = text.trim_end().to_owned();
    content.push('\n');
    session::replace_private_file(credentials_file, content.as_bytes())
}

/// Make the session's credential database match the shared snapshot before an
/// invocation: `auth import` only adds missing ids and skips existing ones, so
/// stale, changed, switched or logged-out session entries are removed with
/// `auth logout <integrationID> <credentialID>` first and missing/updated ones
/// are then imported. A missing snapshot is left alone so existing session
/// credentials can be exported into it on first use.
fn reconcile_shared_credentials(
    target: &CredentialTarget,
    credentials_file: &Path,
    container_home: &Path,
) -> Result<(), String> {
    let Some(shared) = read_shared_credentials(credentials_file)? else {
        return Ok(());
    };
    let (_, session) = export_session_credentials(target)?;
    for credential in &session {
        if shared.contains(credential) {
            continue;
        }
        let id = credential["id"]
            .as_str()
            .ok_or_else(|| "session credential has no id".to_owned())?;
        let integration = credential["integrationID"]
            .as_str()
            .ok_or_else(|| "session credential has no integrationID".to_owned())?;
        let args = [
            OsString::from("auth"),
            OsString::from("logout"),
            OsString::from(integration),
            OsString::from(id),
        ];
        run_auth_command(target, &args, "auth logout")?;
    }
    let needs_import = shared
        .iter()
        .any(|credential| !session.contains(credential));
    if needs_import && !shared.is_empty() {
        let container_path =
            container_home.join(".local/share/opencode/credentials/credentials.json");
        let args = [
            OsString::from("auth"),
            OsString::from("import"),
            container_path.into_os_string(),
        ];
        run_auth_command(target, &args, "auth import")?;
    }
    Ok(())
}

/// Reconcile the shared snapshot before an invocation. Returns false when the
/// sync failed, in which case the caller must not export back (that could
/// replace the shared snapshot with an un-reconciled session database).
fn sync_shared_credentials_before(
    target: &CredentialTarget,
    credentials_file: &Path,
    container_home: &Path,
) -> bool {
    match reconcile_shared_credentials(target, credentials_file, container_home) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("skybox: warning: could not sync shared OpenCode credentials: {error}");
            false
        }
    }
}

fn sync_shared_credentials_after(target: &CredentialTarget, credentials_file: &Path) {
    if let Err(error) = export_shared_credentials(target, credentials_file) {
        eprintln!(
            "skybox: warning: could not save OpenCode credentials to the shared layer: {error}"
        );
    }
}

/// Scratch `~/.local/share/opencode` for a standalone one-off credential
/// invocation: OpenCode V2's credential database must survive the import,
/// command, and export container runs, and is removed afterwards.
struct ScratchOpencodeData {
    root: PathBuf,
    opencode: PathBuf,
}

impl ScratchOpencodeData {
    fn create(paths: &Paths) -> Result<Self, String> {
        let root = paths.runtime_home.join(format!(
            "skybox/auth-{}",
            rustix::process::getpid().as_raw_pid()
        ));
        session::ensure_private_dir(&paths.runtime_home)?;
        if let Ok(metadata) = fs::symlink_metadata(&root) {
            if !metadata.is_dir() {
                return Err(format!("{} is not a directory", root.display()));
            }
            fs::remove_dir_all(&root)
                .map_err(|error| format!("could not clear {}: {error}", root.display()))?;
        }
        let opencode = root.join("opencode");
        session::ensure_private_dir(&root)?;
        session::ensure_private_dir(&opencode)?;
        // Nested shared credential mounts need targets inside the bind mount.
        session::ensure_private_file(&opencode.join("auth.json"), "")?;
        session::ensure_private_dir(&opencode.join("credentials"))?;
        Ok(Self { root, opencode })
    }
}

impl Drop for ScratchOpencodeData {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ---------------------------------------------------------------------------
// Launch
// ---------------------------------------------------------------------------

fn launch(flags: &Flags) -> Result<(), i32> {
    let flag_image = flags.image_name()?;
    let paths = Paths::from_env().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let config = Config::load(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let cwd = current_directory()?;
    let project = canonical_project(&cwd).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    validate_project_path(&paths, &project).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let session_id = session_id(&project);
    let state_dir = paths.session_state_dir(&session_id);
    let existing = session::read_record(&state_dir).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    if let Some(record) = &existing {
        if record.session_id != session_id {
            eprintln!(
                "skybox: session record at {} belongs to session `{}` — refusing to overwrite",
                session::record_path(&state_dir).display(),
                record.session_id
            );
            return Err(1);
        }
    }

    let stored_override = match &flag_image {
        Some(name) => {
            config.validate_image_name(name).map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            Some(name.clone())
        }
        None => existing
            .as_ref()
            .and_then(|record| record.image_override.clone()),
    };
    if let Some(name) = &stored_override {
        if let Err(error) = config.validate_image_name(name) {
            eprintln!("skybox: session image override `{name}` is invalid: {error}");
            return Err(1);
        }
    }
    let effective_image = match &stored_override {
        Some(name) => name.clone(),
        None => config.resolve_name(None, &project).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?,
    };

    preflight::preflight().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let podman = podman_for_state_commands()?;
    let version = env!("CARGO_PKG_VERSION");
    let images_dir = podman::images_dir();
    let image_ref =
        podman::prepare_image(&podman, &config, &effective_image, &images_dir, version)?;

    let (data_dir, _home, layer) = ensure_session_directories(&paths, &session_id, &project)
        .map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
    session::ensure_private_dir(&state_dir).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let runtime_dir = ensure_session_runtime(&paths, &session_id).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    let mut record = SessionRecord::new(&session_id, &project, stored_override);
    record.bridge = existing.as_ref().and_then(|record| record.bridge.clone());
    session::write_record(&state_dir, &record).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    for export in &record.exports {
        if let Err(error) = bridge::snapshot_origin(&state_dir, &export.name, &export.source) {
            eprintln!(
                "skybox: could not snapshot the repository remote for {}: {error} — \
                 capabilities for it will be refused",
                export.name
            );
        }
    }

    let spec = session_spec(
        &record,
        &effective_image,
        &image_ref,
        &data_dir,
        &runtime_dir,
        &layer,
    );
    podman::ensure_container(&podman, &spec)?;

    if flags.bridge {
        match bridge::start_session_bridge(&paths, &session_id, &state_dir) {
            Ok(()) => {
                record.bridge = Some(BridgeState {
                    socket: bridge::bridge_socket_path(&paths, &session_id),
                    pid_file: bridge::bridge_pid_file(&state_dir),
                });
                if let Err(error) = session::write_record(&state_dir, &record) {
                    eprintln!("skybox: warning: could not update bridged session record: {error}");
                }
            }
            Err(error) => eprintln!("skybox: {error}"),
        }
    }

    let target = CredentialTarget::Exec {
        podman: &podman,
        container: &record.container_name,
        workdir: &project,
    };
    let container_home = data_dir.join("home");
    let imported =
        sync_shared_credentials_before(&target, &layer.credentials_file, &container_home);
    let result = run_chat(&podman, &record.container_name);
    if imported {
        sync_shared_credentials_after(&target, &layer.credentials_file);
    }
    result
}

// ---------------------------------------------------------------------------
// Explicit agent-side OpenCode CLI
// ---------------------------------------------------------------------------

fn known_session<'a>(records: &'a [SessionRecord], path: &Path) -> Option<&'a SessionRecord> {
    let path = skybox_policy::normalize_path(path);
    records
        .iter()
        .filter_map(|record| {
            record
                .projects
                .iter()
                .filter(|project| {
                    let project = skybox_policy::normalize_path(project);
                    path == project || skybox_policy::path_is_under(&path, &project)
                })
                .map(|project| (project.as_os_str().len(), record))
                .max_by_key(|(length, _)| *length)
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, record)| record)
}

fn opencode_command(args: &[OsString]) -> Result<(), i32> {
    use std::os::unix::process::CommandExt;
    let (paths, config) = load_paths_and_config()?;
    let cwd = current_directory()?;
    let project = canonical_project(&cwd).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let records = session::list_records(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let known = known_session(&records, &project).cloned();

    let (effective_image, project_mount, record_opt) = match &known {
        Some(record) => {
            if let Some(project) = record.projects.first() {
                validate_project_path(&paths, project).map_err(|error| {
                    eprintln!("skybox: {error}");
                    1
                })?;
            }
            if let Some(override_name) = &record.image_override {
                config.validate_image_name(override_name).map_err(|error| {
                    eprintln!(
                        "skybox: session image override `{override_name}` is invalid: {error}"
                    );
                    1
                })?;
            }
            let image = match &record.image_override {
                Some(name) => name.clone(),
                None => config.resolve_name(None, &project).map_err(|error| {
                    eprintln!("skybox: {error}");
                    1
                })?,
            };
            (
                image,
                Some(record.projects[0].clone()),
                Some(record.clone()),
            )
        }
        None => {
            let image = config.resolve_name(None, &project).map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            (image, None, None)
        }
    };

    preflight::preflight().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let podman = podman_for_state_commands()?;
    let version = env!("CARGO_PKG_VERSION");
    let images_dir = podman::images_dir();
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let layer = AgentLayer::for_paths(&paths);

    if let Some(record) = &record_opt {
        let expected_ref = podman::plan_image(&config, &effective_image, &images_dir, version)
            .ok()
            .map(|plan| plan.reference().to_owned());
        let running_matches = podman::inspect_container(&podman, &record.container_name)
            .ok()
            .flatten()
            .is_some_and(|info| {
                info.running
                    && info.labels.get("skybox.session").map(String::as_str)
                        == Some(record.session_id.as_str())
                    && info.labels.get("skybox.image").map(String::as_str)
                        == Some(effective_image.as_str())
                    && expected_ref.as_deref()
                        == info.labels.get("skybox.image_ref").map(String::as_str)
            });
        if running_matches {
            layer.initialize().map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            let _ = io::stdout().flush();
            let _ = io::stderr().flush();
            if let Some(sync) = auth_sync(args) {
                let target = CredentialTarget::Exec {
                    podman: &podman,
                    container: &record.container_name,
                    workdir: &project,
                };
                let session_home = paths.session_data_dir(&record.session_id).join("home");
                let imported =
                    sync_shared_credentials_before(&target, &layer.credentials_file, &session_home);
                let status = match target.command(args, tty).status() {
                    Ok(status) => status,
                    Err(error) => {
                        eprintln!("skybox: could not run podman: {error}");
                        return Err(if error.kind() == io::ErrorKind::NotFound {
                            127
                        } else {
                            1
                        });
                    }
                };
                if sync.export && imported && status.success() {
                    sync_shared_credentials_after(&target, &layer.credentials_file);
                }
                return if status.success() {
                    Ok(())
                } else {
                    Err(exit_code(status).max(1))
                };
            }
            let mut command =
                podman::exec_command(&podman, &record.container_name, &project, args, tty);
            let error = command.exec();
            eprintln!("skybox: could not run podman: {error}");
            return Err(if error.kind() == io::ErrorKind::NotFound {
                127
            } else {
                1
            });
        }
    }

    let image_ref =
        podman::prepare_image(&podman, &config, &effective_image, &images_dir, version)?;

    layer.initialize().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    let known_record = record_opt.is_some();
    let spec = match record_opt {
        Some(record) => {
            let data_dir = ensure_session_directories(&paths, &record.session_id, &project)
                .map_err(|error| {
                    eprintln!("skybox: {error}");
                    1
                })?
                .0;
            let runtime_dir =
                ensure_session_runtime(&paths, &record.session_id).map_err(|error| {
                    eprintln!("skybox: {error}");
                    1
                })?;
            let project_mount = project_mount.expect("known session has project");
            let home = data_dir.join("home");
            ContainerSpec {
                container_name: None,
                session_id: Some(record.session_id.clone()),
                image_name: effective_image,
                image_ref,
                project: Some(project_mount),
                session_dir: Some(data_dir.clone()),
                home,
                workdir: project.clone(),
                shared: shared_layer(&layer),
                opencode_data_dir: None,
                runtime_dir: Some(runtime_dir),
                exports_descriptor: descriptor_for(&record),
            }
        }
        None => ContainerSpec {
            container_name: None,
            session_id: None,
            image_name: effective_image,
            image_ref,
            project: None,
            session_dir: None,
            home: PathBuf::from("/home/agent"),
            workdir: PathBuf::from("/home/agent"),
            shared: shared_layer(&layer),
            opencode_data_dir: None,
            runtime_dir: None,
            exports_descriptor: exports_descriptor(&[]).to_string(),
        },
    };

    if let Some(sync) = auth_sync(args) {
        let scratch = if known_record {
            None
        } else {
            match ScratchOpencodeData::create(&paths) {
                Ok(scratch) => Some(scratch),
                Err(error) => {
                    eprintln!("skybox: {error}");
                    return Err(1);
                }
            }
        };
        let mut spec = spec;
        if let Some(scratch) = &scratch {
            spec.opencode_data_dir = Some(scratch.opencode.clone());
        }
        let target = CredentialTarget::OneOff {
            podman: &podman,
            spec: &spec,
        };
        let container_home = spec.home.clone();
        let imported =
            sync_shared_credentials_before(&target, &layer.credentials_file, &container_home);
        let status = match target.command(args, tty).status() {
            Ok(status) => status,
            Err(error) => {
                eprintln!("skybox: could not run podman: {error}");
                return Err(if error.kind() == io::ErrorKind::NotFound {
                    127
                } else {
                    1
                });
            }
        };
        if sync.export && imported && status.success() {
            sync_shared_credentials_after(&target, &layer.credentials_file);
        }
        drop(scratch);
        return if status.success() {
            Ok(())
        } else {
            Err(exit_code(status).max(1))
        };
    }

    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    let mut command = podman::one_off_command(&podman, &spec, args, tty);
    let error = command.exec();
    eprintln!("skybox: could not run podman: {error}");
    Err(if error.kind() == io::ErrorKind::NotFound {
        127
    } else {
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn flags_are_consumed_in_any_order_at_the_front() {
        let mut args = vec![
            OsString::from("--bridge"),
            OsString::from("--image"),
            OsString::from("rust"),
            OsString::from("--help"),
            OsString::from("--model"),
            OsString::from("x"),
        ];
        let flags = parse_flags(&mut args).unwrap();
        assert_eq!(
            flags,
            Flags {
                bridge: true,
                image: Some(OsString::from("rust")),
                help: true,
                version: false,
            }
        );
        assert_eq!(args, vec![OsString::from("--model"), OsString::from("x")]);
    }

    #[test]
    fn no_flags_means_defaults() {
        let mut args: Vec<OsString> = Vec::new();
        assert_eq!(parse_flags(&mut args).unwrap(), Flags::default());
    }

    #[test]
    fn image_equals_form_and_missing_value() {
        let mut args = vec![OsString::from("--image=node")];
        let flags = parse_flags(&mut args).unwrap();
        assert_eq!(flags.image, Some(OsString::from("node")));
        assert!(args.is_empty());

        let mut args = vec![OsString::from("--image")];
        let error = parse_flags(&mut args).unwrap_err();
        assert!(error.contains("requires a value"), "{error}");
    }

    #[test]
    fn a_flag_after_a_positional_is_left_for_the_caller_to_reject() {
        let mut args = vec![
            OsString::from("--model"),
            OsString::from("x"),
            OsString::from("--bridge"),
        ];
        assert_eq!(parse_flags(&mut args).unwrap(), Flags::default());
        assert_eq!(args.len(), 3);
    }

    #[test]
    fn help_is_skybox_help_not_opencode_help() {
        for flag in ["--help", "-h"] {
            let mut args = vec![OsString::from(flag)];
            assert!(parse_flags(&mut args).unwrap().help);
            assert!(args.is_empty());
        }
    }

    #[test]
    fn version_is_skybox_version_not_opencode_version() {
        for flag in ["--version", "-V"] {
            let mut args = vec![OsString::from(flag)];
            assert!(parse_flags(&mut args).unwrap().version);
            assert!(args.is_empty());
        }
    }

    #[test]
    fn subcommands_are_reserved_as_the_first_argument() {
        assert!(is_vm_command(&[OsString::from("vm"), OsString::from("up")]));
        assert!(is_opencode_command(&[OsString::from("opencode")]));
        assert!(is_list_command(&[OsString::from("list")]));
        assert!(is_unmount_command(&[OsString::from("unmount")]));
        assert!(is_session_command(&[
            OsString::from("session"),
            OsString::from("delete")
        ]));
        assert!(!is_vm_command(&[
            OsString::from("--bridge"),
            OsString::from("vm")
        ]));
        assert!(!is_opencode_command(&[OsString::from("opencode-foo")]));
        assert!(!is_unmount_command(&[OsString::from("unmounting")]));
        assert!(!is_list_command(&[
            OsString::from("--bridge"),
            OsString::from("list")
        ]));
    }

    #[test]
    fn vm_binary_defaults_to_the_packaged_path() {
        assert_eq!(vm_binary_from(None), PathBuf::from("/usr/bin/skybox-vm"));
        assert_eq!(
            vm_binary_from(Some(OsString::from("/tmp/dev-vm"))),
            PathBuf::from("/tmp/dev-vm")
        );
        assert_eq!(
            vm_binary_from_env(Some(OsString::from(""))),
            PathBuf::from("/usr/bin/skybox-vm")
        );
        assert_eq!(
            vm_binary_from_env(Some(OsString::from("/tmp/dev-vm"))),
            PathBuf::from("/tmp/dev-vm")
        );
    }

    #[test]
    fn session_spec_descriptor_uses_record_exports() {
        let record = SessionRecord::new(
            "app-0123456789ab",
            Path::new("/work/app"),
            Some("rust".to_owned()),
        );
        let descriptor: serde_json::Value = serde_json::from_str(&descriptor_for(&record)).unwrap();
        assert_eq!(descriptor["exports"][0]["name"], "app");
        assert_eq!(descriptor["exports"][0]["path"], "/work/app");
        assert_eq!(descriptor["exports"][0]["source"], "/work/app");
    }

    #[test]
    fn known_session_prefers_deepest_project_and_handles_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let outer = temp.path().join("outer");
        let inner = outer.join("inner");
        fs::create_dir_all(&inner).unwrap();
        let outer = canonical_project(&outer).unwrap();
        let inner = canonical_project(&inner).unwrap();
        let link = temp.path().join("link");
        symlink(&inner, &link).unwrap();
        let outer_record = SessionRecord::new("outer-111111111111", &outer, None);
        let inner_record = SessionRecord::new("inner-222222222222", &inner, None);
        let records = vec![outer_record.clone(), inner_record.clone()];
        assert_eq!(known_session(&records, &outer), Some(&outer_record));
        assert_eq!(known_session(&records, &inner), Some(&inner_record));
        let via_link = fs::canonicalize(&link).unwrap();
        assert_eq!(known_session(&records, &via_link), Some(&inner_record));
        assert!(known_session(&records, temp.path()).is_none());
    }

    #[test]
    fn record_effective_image_prefers_override_then_project_then_default() {
        let config = Config::default();
        let mut record = SessionRecord::new("app-111111111111", Path::new("/work/app"), None);
        assert_eq!(record_effective_image(&config, &record), "default");
        record.image_override = Some("rust".to_owned());
        assert_eq!(record_effective_image(&config, &record), "rust");
    }

    #[test]
    fn runtime_source_has_no_retired_machinery() {
        let sources = [
            include_str!("main.rs"),
            include_str!("paths.rs"),
            include_str!("config.rs"),
            include_str!("session.rs"),
            include_str!("preflight.rs"),
            include_str!("podman.rs"),
            include_str!("agent.rs"),
            include_str!("bridge.rs"),
            include_str!("../../skybox-bridge/src/main.rs"),
            include_str!("../../skybox-mcp/src/main.rs"),
            include_str!("../../skybox-policy/src/lib.rs"),
            include_str!("../../skybox-policy/src/export.rs"),
            include_str!("../../skybox-types/src/lib.rs"),
            include_str!("../../skybox-proto/src/lib.rs"),
            include_str!("../../skybox-egress/src/lib.rs"),
        ];
        let forbidden = [
            concat!("/run/", "opencode-agent", "/server.json"),
            concat!("/var/lib/", "opencode-agent", "/coding"),
            concat!("X-mount.", "idmap"),
            concat!("opencode-", "agent"),
            concat!("write-", "sidecar"),
            concat!("u", "mount"),
        ];
        for source in sources {
            let runtime = source.split("#[cfg(test)]").next().unwrap_or(source);
            for forbidden in forbidden {
                assert!(
                    !runtime.contains(forbidden),
                    "retired runtime reference `{forbidden}` remains"
                );
            }
        }
    }
}
