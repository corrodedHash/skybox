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
mod atomic;
mod bridge;
mod config;
mod config_cli;
mod config_store;
mod images;
mod install;
mod paths;
mod podman;
mod preflight;
mod progress;
mod session;
mod vm_access;

use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use agent::{ensure_default_config_files, AgentLayer};
use config::{parse_host_port_text, Config, NetworkMode, NetworkPolicy};
use images::PreparedImage;
use paths::{
    canonical_project, container_name, ephemeral_session_id, session_id, validate_project_path,
    Paths,
};
use podman::{ContainerSpec, SharedLayer};
use session::{BridgeState, SessionRecord};
use skybox_types::session::{exports_descriptor, ExportEntry};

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
    if is_config_command(&args) {
        return config_cli::config_command(&args[1..]);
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
    ephemeral: bool,
    image: Option<OsString>,
    network: Option<OsString>,
    host_ports: Vec<OsString>,
    verbose: bool,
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
            Some("--ephemeral") => {
                flags.ephemeral = true;
                args.remove(0);
            }
            Some("--verbose") | Some("-v") => {
                flags.verbose = true;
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
            Some("--network") => {
                args.remove(0);
                let Some(value) = args.first().cloned() else {
                    return Err("`--network` requires a value (`open` or `host-only`)".to_owned());
                };
                flags.network = Some(value);
                args.remove(0);
            }
            Some(text) if text.starts_with("--network=") => {
                flags.network = Some(OsString::from(&text["--network=".len()..]));
                args.remove(0);
            }
            Some("--host-port") => {
                args.remove(0);
                let Some(value) = args.first().cloned() else {
                    return Err("`--host-port` requires a port value (1..=65535)".to_owned());
                };
                flags.host_ports.push(value);
                args.remove(0);
            }
            Some(text) if text.starts_with("--host-port=") => {
                flags
                    .host_ports
                    .push(OsString::from(&text["--host-port=".len()..]));
                args.remove(0);
            }
            _ => break,
        }
    }
    Ok(flags)
}

fn resolve_network_policy(config: &Config, flags: &Flags) -> Result<NetworkPolicy, String> {
    let mode = match &flags.network {
        None => config.network.mode,
        Some(value) => match value.to_str() {
            Some(text) if !text.is_empty() => NetworkMode::parse(text)?,
            _ => return Err("`--network` requires a UTF-8 mode (`open` or `host-only`)".to_owned()),
        },
    };
    let explicit_ports = !flags.host_ports.is_empty();
    let mut ports = Vec::new();
    if explicit_ports {
        for value in &flags.host_ports {
            let Some(text) = value.to_str() else {
                return Err("`--host-port` requires a UTF-8 integer port".to_owned());
            };
            let port = parse_host_port_text(text)?;
            if ports.contains(&port) {
                return Err(format!("duplicate `--host-port` value `{port}`"));
            }
            ports.push(port);
        }
    } else {
        ports = config.network.host_loopback_ports.clone();
    }
    if mode == NetworkMode::Open {
        if explicit_ports {
            return Err(
                "`--host-port` requires `host-only` network mode (effective mode is `open`)"
                    .to_owned(),
            );
        }
        // Host-loopback ports only affect host-only; keep the open policy
        // canonical so the default container fingerprint/argv stays unchanged.
        ports.clear();
    }
    Ok(NetworkPolicy {
        mode,
        host_loopback_ports: ports,
    })
}

fn print_usage() {
    println!(
        "skybox — run the OpenCode agent in a rootless Podman session container\n\
         \n\
         Usage:\n\
         \x20\x20skybox [--bridge] [--image <name>] [--ephemeral]\n\
         \x20\x20       [--network <open|host-only>] [--host-port <port>]... [--verbose]\n\
         \x20\x20                                      start or attach the current project's session\n\
         \x20\x20skybox list                          list sessions (project, session id, image, state)\n\
         \x20\x20skybox unmount [project|id]          stop and remove the session container and bridge, keep state\n\
         \x20\x20skybox session delete [project|id]   delete the session container, bridge and persistent state\n\
         \x20\x20skybox config get|set|unset [--global] <setting> [<value>]\n\
         \x20\x20                                       inspect or update logical configuration settings\n\
         \x20\x20skybox opencode <...>                run the agent-side OpenCode CLI in a container\n\
         \x20\x20skybox vm <...>                      manage the disposable test VM\n\
         \x20\x20skybox --version                     print the package version\n\
         \n\
         `--bridge` opts in to the human-owned capability bridge for this session\n\
         (one bridge/socket per session). `--ephemeral` runs a fresh runtime-only\n\
         session that is discarded on exit (cannot be combined with `--bridge`).\n\
         `--image <name>` overrides the configured image for this session.\n\
         `--network <open|host-only>` overrides the configured network mode for\n\
         this launch; repeatable `--host-port <port>` replaces the configured\n\
         host-loopback TCP ports for this launch and requires `host-only`.\n\
         `--verbose` (or SKYBOX_VERBOSE=1) streams full image build/pull output\n\
         instead of concise status lines. Project image selection and network\n\
         policy come from $XDG_CONFIG_HOME/skybox/config.json (default\n\
         ~/.config/skybox/config.json). `skybox config` edits only that file;\n\
         `image` targets the current project by default or the global default\n\
         with `--global`, for example `skybox config set image rust-mise`\n\
         (project), `skybox config set --global image rust-mise` (global), or\n\
         `skybox config set --global network host-only`.\n\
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

fn vm_binary() -> PathBuf {
    install::env_path_override_or("SKYBOX_VM", || install::layout().skybox_vm_binary())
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

fn is_config_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("config")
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
    let runtime_dir = paths.session_runtime_dir(&record.session_id);
    session::remove_dir_leaf(&runtime_dir).map_err(|error| {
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
    // Include the session's staged VM SSH config in the sandbox home only;
    // the human's host ~/.ssh is never read or written.
    vm_access::ensure_session_ssh_config(&home)?;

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
    vm_access::stage_runtime_snapshot(paths, &runtime_dir)?;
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
    }
}

fn session_spec(
    record: &SessionRecord,
    image_name: &str,
    image: &PreparedImage,
    paths: &Paths,
    layer: &AgentLayer,
    mcp_binary: &Path,
    network: &NetworkPolicy,
) -> ContainerSpec {
    let data_dir = paths.session_data_dir(&record.session_id);
    let runtime_dir = paths.session_runtime_dir(&record.session_id);
    let project = record
        .projects
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/"));
    ContainerSpec {
        container_name: Some(record.container_name.clone()),
        session_id: Some(record.session_id.clone()),
        image_name: image_name.to_owned(),
        image: image.clone(),
        project: Some(project.clone()),
        session_dir: Some(data_dir.clone()),
        home: data_dir.join("home"),
        workdir: project,
        shared: shared_layer(layer),
        mcp_binary: mcp_binary.to_path_buf(),
        runtime_dir: Some(runtime_dir),
        network: network.clone(),
        network_arg: vm_access::network_arg_for_policy(network),
        exports_descriptor: descriptor_for(record),
    }
}

fn ensure_ephemeral_directories(
    paths: &Paths,
    ephemeral_id: &str,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let run_dir = paths.ephemeral_dir(ephemeral_id);
    let data_dir = paths.ephemeral_data_dir(ephemeral_id);
    let home = data_dir.join("home");
    let state_dir = paths.ephemeral_state_dir(ephemeral_id);
    let runtime_dir = paths.ephemeral_runtime_dir(ephemeral_id);

    session::ensure_private_dir(&paths.runtime_home)?;
    session::ensure_private_dir(&paths.runtime_home.join("skybox"))?;
    session::ensure_private_dir(&paths.ephemeral_root())?;
    session::ensure_private_dir(&run_dir)?;
    session::ensure_private_dir(&data_dir)?;
    session::ensure_private_dir(&data_dir.join("worktrees"))?;
    session::ensure_private_dir(&home)?;
    session::ensure_private_dir(&home.join(".config"))?;
    session::ensure_private_dir(&home.join(".config/opencode"))?;
    session::ensure_private_dir(&home.join(".local"))?;
    session::ensure_private_dir(&home.join(".local/share"))?;
    session::ensure_private_dir(&home.join(".local/share/opencode"))?;
    session::ensure_private_file(&home.join(".local/share/opencode/auth.json"), "")?;
    vm_access::ensure_session_ssh_config(&home)?;
    session::ensure_private_dir(&state_dir)?;
    session::ensure_private_dir(&runtime_dir)?;
    vm_access::stage_runtime_snapshot(paths, &runtime_dir)?;
    Ok((data_dir, home, runtime_dir))
}

fn ephemeral_shared_layer(paths: &Paths, ephemeral_id: &str) -> Result<SharedLayer, String> {
    let persistent_layer = AgentLayer::for_paths(paths);
    let config_dir = match std::fs::symlink_metadata(&persistent_layer.config_dir) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "{} must not be a symlink",
                    persistent_layer.config_dir.display()
                ));
            }
            if !metadata.is_dir() {
                return Err(format!(
                    "{} is not a directory",
                    persistent_layer.config_dir.display()
                ));
            }
            persistent_layer.config_dir.clone()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let bootstrap = paths.ephemeral_bootstrap_dir(ephemeral_id);
            ensure_default_config_files(&bootstrap)?;
            bootstrap
        }
        Err(error) => {
            return Err(format!(
                "could not stat {}: {error}",
                persistent_layer.config_dir.display()
            ))
        }
    };
    let auth_file = paths.ephemeral_auth_file(ephemeral_id);
    session::ensure_private_file(&auth_file, "{}\n")?;
    Ok(SharedLayer {
        config_dir,
        auth_file,
    })
}

fn remove_ephemeral_residue(
    podman: &Path,
    paths: &Paths,
    ephemeral_id: &str,
) -> Result<(), String> {
    let container = container_name(ephemeral_id);
    let container_result = podman::remove_container(podman, &container).map_err(|code| {
        format!("could not remove ephemeral container `{container}` (exit {code})")
    });
    let dir_result = session::remove_dir_leaf(&paths.ephemeral_dir(ephemeral_id));
    container_result?;
    dir_result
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
// Launch
// ---------------------------------------------------------------------------

fn launch(flags: &Flags) -> Result<(), i32> {
    if flags.ephemeral && flags.bridge {
        eprintln!(
            "skybox: `--ephemeral` cannot be combined with `--bridge` — bridge state, origins, \
             and audit logs are persistent; run without `--bridge` or without `--ephemeral`"
        );
        return Err(2);
    }
    let flag_image = flags.image_name()?;
    let paths = Paths::from_env().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let config = Config::load(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let network = resolve_network_policy(&config, flags).map_err(|error| {
        eprintln!("skybox: {error}");
        2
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
    if flags.ephemeral {
        return launch_ephemeral(
            flags,
            &paths,
            &config,
            &project,
            &session_id,
            &flag_image,
            &network,
        );
    }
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
    let images_dir = images::images_dir();
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let prepared_image = images::prepare_image(
        &podman,
        &config,
        &effective_image,
        &images_dir,
        version,
        flags.verbose,
    )?;

    let (_, _, layer) =
        ensure_session_directories(&paths, &session_id, &project).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
    session::ensure_private_dir(&state_dir).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    ensure_session_runtime(&paths, &session_id).map_err(|error| {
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
        &prepared_image,
        &paths,
        &layer,
        &mcp_binary,
        &network,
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

    run_chat(&podman, &record.container_name)
}

fn launch_ephemeral(
    flags: &Flags,
    paths: &Paths,
    config: &Config,
    project: &Path,
    session_id: &str,
    flag_image: &Option<String>,
    network: &NetworkPolicy,
) -> Result<(), i32> {
    let ephemeral_id = ephemeral_session_id(session_id);
    let effective_image = match flag_image {
        Some(name) => {
            config.validate_image_name(name).map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            name.clone()
        }
        None => config.resolve_name(None, project).map_err(|error| {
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
    let images_dir = images::images_dir();
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    // A previous interrupted ephemeral run leaves a deterministic container
    // and runtime directory; remove both before preparing a fresh run.
    remove_ephemeral_residue(&podman, paths, &ephemeral_id).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let prepared_image = images::prepare_image(
        &podman,
        config,
        &effective_image,
        &images_dir,
        version,
        flags.verbose,
    )?;

    let setup = (|| -> Result<ContainerSpec, i32> {
        let (data_dir, home, runtime_dir) = ensure_ephemeral_directories(paths, &ephemeral_id)
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
        let shared = ephemeral_shared_layer(paths, &ephemeral_id).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
        let record = SessionRecord::new(&ephemeral_id, project, flag_image.clone());
        Ok(ContainerSpec {
            container_name: Some(record.container_name.clone()),
            session_id: Some(record.session_id.clone()),
            image_name: effective_image.clone(),
            image: prepared_image.clone(),
            project: Some(project.to_path_buf()),
            session_dir: Some(data_dir.clone()),
            home,
            workdir: project.to_path_buf(),
            shared,
            mcp_binary: mcp_binary.clone(),
            runtime_dir: Some(runtime_dir),
            network: network.clone(),
            network_arg: vm_access::network_arg_for_policy(network),
            exports_descriptor: descriptor_for(&record),
        })
    })();
    let spec = match setup {
        Ok(spec) => spec,
        Err(code) => {
            if let Err(error) = remove_ephemeral_residue(&podman, paths, &ephemeral_id) {
                eprintln!("skybox: {error}");
            }
            return Err(code);
        }
    };

    let container = container_name(&ephemeral_id);
    let result = (|| -> Result<(), i32> {
        podman::ensure_container(&podman, &spec)?;
        run_chat(&podman, &container)
    })();
    let cleanup = remove_ephemeral_residue(&podman, paths, &ephemeral_id);
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(error)) => {
            eprintln!("skybox: {error}");
            Err(1)
        }
        (Err(code), Ok(())) => Err(code),
        (Err(code), Err(error)) => {
            eprintln!("skybox: {error}");
            Err(code)
        }
    }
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
    let network = config.network_policy();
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
    let images_dir = images::images_dir();
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let layer = AgentLayer::for_paths(&paths);

    if let Some(record) = &record_opt {
        let expected_ref = images::plan_image(&config, &effective_image, &images_dir, version)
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

    let prepared_image = images::prepare_image(
        &podman,
        &config,
        &effective_image,
        &images_dir,
        version,
        false,
    )?;

    layer.initialize().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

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
                image: prepared_image.clone(),
                project: Some(project_mount),
                session_dir: Some(data_dir.clone()),
                home,
                workdir: project.clone(),
                shared: shared_layer(&layer),
                mcp_binary: mcp_binary.clone(),
                runtime_dir: Some(runtime_dir),
                network: network.clone(),
                network_arg: vm_access::network_arg_for_policy(&network),
                exports_descriptor: descriptor_for(&record),
            }
        }
        None => ContainerSpec {
            container_name: None,
            session_id: None,
            image_name: effective_image,
            image: prepared_image,
            project: None,
            session_dir: None,
            home: PathBuf::from("/home/agent"),
            workdir: PathBuf::from("/home/agent"),
            shared: shared_layer(&layer),
            mcp_binary,
            runtime_dir: None,
            network: network.clone(),
            network_arg: vm_access::network_arg_for_policy(&network),
            exports_descriptor: exports_descriptor(&[]).to_string(),
        },
    };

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
                ephemeral: false,
                image: Some(OsString::from("rust")),
                network: None,
                host_ports: Vec::new(),
                verbose: false,
                help: true,
                version: false,
            }
        );
        assert_eq!(args, vec![OsString::from("--model"), OsString::from("x")]);
    }

    #[test]
    fn verbose_flag_and_short_alias_are_consumed_before_positionals() {
        for flag in ["--verbose", "-v"] {
            let mut args = vec![OsString::from(flag), OsString::from("--model")];
            let flags = parse_flags(&mut args).unwrap();
            assert!(flags.verbose, "{flag}");
            assert_eq!(args, vec![OsString::from("--model")]);
        }
        let mut args = vec![
            OsString::from("--model"),
            OsString::from("x"),
            OsString::from("--verbose"),
        ];
        let flags = parse_flags(&mut args).unwrap();
        assert!(!flags.verbose);
        assert_eq!(args.len(), 3);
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
    fn network_host_port_and_ephemeral_flags_parse_at_the_front() {
        let mut args = vec![
            OsString::from("--ephemeral"),
            OsString::from("--network"),
            OsString::from("host-only"),
            OsString::from("--host-port"),
            OsString::from("11434"),
            OsString::from("--host-port=8080"),
            OsString::from("--network=open"),
            OsString::from("extra"),
        ];
        let flags = parse_flags(&mut args).unwrap();
        assert!(flags.ephemeral);
        assert_eq!(flags.network, Some(OsString::from("open")));
        assert_eq!(
            flags.host_ports,
            vec![OsString::from("11434"), OsString::from("8080")]
        );
        assert_eq!(args, vec![OsString::from("extra")]);

        for flag in ["--network", "--host-port"] {
            let mut args = vec![OsString::from(flag)];
            let error = parse_flags(&mut args).unwrap_err();
            assert!(error.contains("requires"), "{flag}: {error}");
        }
    }

    #[test]
    fn resolve_network_policy_validates_overrides_and_defaults() {
        let default_config = Config::default();
        let mut flags = Flags::default();
        assert_eq!(
            resolve_network_policy(&default_config, &flags).unwrap(),
            NetworkPolicy::default()
        );

        flags.network = Some(OsString::from("host-only"));
        flags.host_ports = vec![OsString::from("11434"), OsString::from("8080")];
        let policy = resolve_network_policy(&default_config, &flags).unwrap();
        assert_eq!(policy.mode, NetworkMode::HostOnly);
        assert_eq!(policy.host_loopback_ports, vec![11434, 8080]);

        // --host-port replaces configured ports, while an omitted flag keeps
        // configured ports when host-only is configured.
        let config =
            Config::parse(r#"{"network":"host-only","host_loopback_ports":[11434, 11435]}"#)
                .unwrap();
        let mut flags = Flags::default();
        assert_eq!(
            resolve_network_policy(&config, &flags)
                .unwrap()
                .host_loopback_ports,
            vec![11434, 11435]
        );
        flags.host_ports = vec![OsString::from("9999")];
        assert_eq!(
            resolve_network_policy(&config, &flags)
                .unwrap()
                .host_loopback_ports,
            vec![9999]
        );

        // Open canonicalizes away configured host ports and refuses explicit
        // --host-port.
        let open_config =
            Config::parse(r#"{"network":"open","host_loopback_ports":[11434]}"#).unwrap();
        let policy = resolve_network_policy(&open_config, &Flags::default()).unwrap();
        assert_eq!(policy.mode, NetworkMode::Open);
        assert!(policy.host_loopback_ports.is_empty());
        let flags = Flags {
            host_ports: vec![OsString::from("11434")],
            ..Flags::default()
        };
        let error = resolve_network_policy(&open_config, &flags).unwrap_err();
        assert!(error.contains("requires `host-only`"), "{error}");

        for bad in [
            &["--network", "lan"][..],
            &["--network", ""][..],
            &["--host-port", "0"][..],
            &["--host-port", "65536"][..],
            &["--host-port", "abc"][..],
            &["--host-port", "1.5"][..],
        ] {
            let mut args: Vec<OsString> = bad.iter().map(OsString::from).collect();
            let flags = parse_flags(&mut args).unwrap();
            let error = resolve_network_policy(&default_config, &flags).unwrap_err();
            assert!(!error.is_empty(), "{bad:?}");
        }

        let flags = Flags {
            network: Some(OsString::from("host-only")),
            host_ports: vec![OsString::from("11434"), OsString::from("11434")],
            ..Flags::default()
        };
        let error = resolve_network_policy(&default_config, &flags).unwrap_err();
        assert!(error.contains("duplicate"), "{error}");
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
        assert!(is_config_command(&[
            OsString::from("config"),
            OsString::from("get"),
            OsString::from("image")
        ]));
        assert!(!is_vm_command(&[
            OsString::from("--bridge"),
            OsString::from("vm")
        ]));
        assert!(!is_opencode_command(&[OsString::from("opencode-foo")]));
        assert!(!is_config_command(&[OsString::from("configure")]));
        assert!(!is_unmount_command(&[OsString::from("unmounting")]));
        assert!(!is_list_command(&[
            OsString::from("--bridge"),
            OsString::from("list")
        ]));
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
            include_str!("atomic.rs"),
            include_str!("config.rs"),
            include_str!("config_cli.rs"),
            include_str!("config_store.rs"),
            include_str!("images.rs"),
            include_str!("install.rs"),
            include_str!("session.rs"),
            include_str!("preflight.rs"),
            include_str!("progress.rs"),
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
