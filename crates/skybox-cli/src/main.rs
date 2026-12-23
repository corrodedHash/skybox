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
mod images;
mod install;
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
use images::PreparedImage;
use paths::{canonical_project, session_id, validate_project_path, Paths};
use podman::{ContainerSpec, SharedLayer};
use session::{BridgeState, SessionRecord};
use skybox_types::session::{
    exports_descriptor, format_image_descriptor, ContainerfileSuggestion, ExportEntry, ImageKind,
};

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
    if is_image_command(&args) {
        return image_command(&args[1..]);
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
         \x20\x20skybox image <...>                   review pending Containerfile suggestions on the host\n\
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

fn is_image_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("image")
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
    session::ensure_suggestion_location(paths, session_id)?;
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
        agents_md: layer.agents_md.clone(),
    }
}

fn session_spec(
    record: &SessionRecord,
    image_name: &str,
    image: &PreparedImage,
    image_descriptor: &str,
    data_dir: &Path,
    runtime_dir: &Path,
    layer: &AgentLayer,
    mcp_binary: &Path,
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
        image: image.clone(),
        project: Some(project.clone()),
        session_dir: Some(data_dir.to_path_buf()),
        home: data_dir.join("home"),
        workdir: project,
        shared: shared_layer(layer),
        mcp_binary: mcp_binary.to_path_buf(),
        runtime_dir: Some(runtime_dir.to_path_buf()),
        exports_descriptor: descriptor_for(record),
        image_descriptor: image_descriptor.to_owned(),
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
    let images_dir = images::images_dir();
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let (prepared_image, image_plan) =
        images::prepare_image_with_plan(&podman, &config, &effective_image, &images_dir, version)?;

    let (data_dir, _home, layer) = ensure_session_directories(&paths, &session_id, &project)
        .map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
    let descriptor = images::describe_image(
        &config,
        &effective_image,
        &image_plan,
        Some(&session::suggestion_path(&paths, &session_id)),
    )
    .map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let image_descriptor = format_image_descriptor(&descriptor);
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
        &prepared_image,
        &image_descriptor,
        &data_dir,
        &runtime_dir,
        &layer,
        &mcp_binary,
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

    let (prepared_image, image_plan) =
        images::prepare_image_with_plan(&podman, &config, &effective_image, &images_dir, version)?;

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
            let descriptor = images::describe_image(
                &config,
                &effective_image,
                &image_plan,
                Some(&session::suggestion_path(&paths, &record.session_id)),
            )
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            let image_descriptor = format_image_descriptor(&descriptor);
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
                image_name: effective_image.clone(),
                image: prepared_image.clone(),
                project: Some(project_mount),
                session_dir: Some(data_dir.clone()),
                home,
                workdir: project.clone(),
                shared: shared_layer(&layer),
                mcp_binary: mcp_binary.clone(),
                runtime_dir: Some(runtime_dir),
                exports_descriptor: descriptor_for(&record),
                image_descriptor,
            }
        }
        None => {
            let descriptor = images::describe_image(&config, &effective_image, &image_plan, None)
                .map_err(|error| {
                    eprintln!("skybox: {error}");
                    1
                })?;
            ContainerSpec {
                container_name: None,
                session_id: None,
                image_name: effective_image.clone(),
                image: prepared_image.clone(),
                project: None,
                session_dir: None,
                home: PathBuf::from("/home/agent"),
                workdir: PathBuf::from("/home/agent"),
                shared: shared_layer(&layer),
                mcp_binary,
                runtime_dir: None,
                exports_descriptor: exports_descriptor(&[]).to_string(),
                image_descriptor: format_image_descriptor(&descriptor),
            }
        }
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

fn print_image_usage() {
    println!(
        "skybox image — review and approve or discard pending Containerfile suggestions\n\
         \n\
         Usage:\n\
         \x20\x20skybox image suggestions                     list pending suggestions across sessions\n\
         \x20\x20skybox image diff [project|id]               show a pending suggestion and line diff\n\
         \x20\x20skybox image approve [project|id] [--as <name>]  apply a pending suggestion on the host\n\
         \x20\x20skybox image reject [project|id]              discard a pending suggestion\n\
         \n\
         Agent tool `suggest_containerfile` records a proposal in the session's data\n\
         directory; only these human-run host commands modify image definitions. Approval\n\
         does not run Podman or build an image: the next `skybox` launch does."
    );
}

fn image_command(args: &[OsString]) -> Result<(), i32> {
    let Some(subcommand) = args.first() else {
        eprintln!(
            "skybox: `skybox image` requires a subcommand (`suggestions`, `diff`, `approve`, `reject`)"
        );
        return Err(2);
    };
    if wants_help(subcommand) {
        print_image_usage();
        return Ok(());
    }
    match subcommand.to_str() {
        Some("suggestions") => image_suggestions_command(&args[1..]),
        Some("diff") => image_diff_command(&args[1..]),
        Some("approve") => image_approve_command(&args[1..]),
        Some("reject") => image_reject_command(&args[1..]),
        Some(other) => {
            eprintln!(
                "skybox: unknown image subcommand `{other}` — use `skybox image suggestions|diff|approve|reject`"
            );
            Err(2)
        }
        None => {
            eprintln!("skybox: image subcommand must be valid UTF-8");
            Err(2)
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ImageTargetArgs {
    target: Option<OsString>,
    as_name: Option<String>,
    help: bool,
}

fn parse_image_target_args(args: &[OsString], allow_as: bool) -> Result<ImageTargetArgs, String> {
    let mut parsed = ImageTargetArgs::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help") | Some("-h") => {
                parsed.help = true;
                index += 1;
            }
            Some("--as") if allow_as => {
                if parsed.as_name.is_some() {
                    return Err("`--as` may be given only once".to_owned());
                }
                let Some(value) = args.get(index + 1) else {
                    return Err("`--as` requires an image name".to_owned());
                };
                let Some(text) = value.to_str().filter(|text| !text.is_empty()) else {
                    return Err("`--as` requires a non-empty UTF-8 image name".to_owned());
                };
                parsed.as_name = Some(text.to_owned());
                index += 2;
            }
            Some(text) if allow_as && text.starts_with("--as=") => {
                if parsed.as_name.is_some() {
                    return Err("`--as` may be given only once".to_owned());
                }
                let value = &text["--as=".len()..];
                if value.is_empty() {
                    return Err("`--as` requires a non-empty image name".to_owned());
                }
                parsed.as_name = Some(value.to_owned());
                index += 1;
            }
            Some(text) if text.starts_with('-') => {
                return Err(format!("unknown option `{text}`"));
            }
            _ => {
                if parsed.target.is_some() {
                    return Err("takes at most one project or session id".to_owned());
                }
                parsed.target = Some(arg.clone());
                index += 1;
            }
        }
    }
    Ok(parsed)
}

fn image_suggestions_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) && args.len() == 1 {
            print_image_usage();
            return Ok(());
        }
    }
    if !args.is_empty() {
        eprintln!("skybox: `skybox image suggestions` takes no arguments");
        return Err(2);
    }
    let paths = load_paths()?;
    let records = session::list_records(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let mut rows: Vec<(String, String, String, String)> = Vec::new();
    for record in &records {
        let Some(suggestion) =
            session::load_pending_suggestion(&paths, &record.session_id).map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?
        else {
            continue;
        };
        let project = record
            .projects
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let summary = suggestion
            .summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        rows.push((
            project,
            record.session_id.clone(),
            suggestion.target.name.clone(),
            summary,
        ));
    }
    if rows.is_empty() {
        println!("skybox: no pending Containerfile suggestions");
        return Ok(());
    }
    let headers = ("PROJECT", "SESSION", "IMAGE", "SUMMARY");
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
    println!(
        "inspect: skybox image diff <project|id>; apply: skybox image approve <project|id>"
    );
    Ok(())
}

struct ResolvedSessionImage {
    descriptor: skybox_types::session::ImageDescriptor,
    images_dir: PathBuf,
}

fn resolve_session_image(
    config: &Config,
    record: &SessionRecord,
) -> Result<ResolvedSessionImage, String> {
    let project = record
        .projects
        .first()
        .ok_or_else(|| "session record has no project path".to_owned())?;
    let effective_image = match &record.image_override {
        Some(name) => {
            config.validate_image_name(name)?;
            name.clone()
        }
        None => config.resolve_name(None, project)?,
    };
    let images_dir = images::images_dir();
    let version = env!("CARGO_PKG_VERSION");
    let plan = images::plan_image(config, &effective_image, &images_dir, version)?;
    let descriptor = images::describe_image(config, &effective_image, &plan, None)?;
    Ok(ResolvedSessionImage {
        descriptor,
        images_dir,
    })
}

fn load_suggestion_for(record: &SessionRecord, paths: &Paths) -> Result<ContainerfileSuggestion, i32> {
    match session::load_pending_suggestion(paths, &record.session_id) {
        Ok(Some(suggestion)) => Ok(suggestion),
        Ok(None) => {
            eprintln!(
                "skybox: no pending Containerfile suggestion for session {}",
                record.session_id
            );
            Err(1)
        }
        Err(error) => {
            eprintln!("skybox: {error}");
            Err(1)
        }
    }
}

fn validate_current_suggestion(
    suggestion: &ContainerfileSuggestion,
    resolved: &ResolvedSessionImage,
) -> Result<(), String> {
    let editable = resolved.descriptor.editable_path().map(str::to_owned);
    if suggestion.target.name != resolved.descriptor.name
        || suggestion.target.reference != resolved.descriptor.reference
        || suggestion.target.kind != resolved.descriptor.kind
        || suggestion.target.source != editable
        || suggestion.digest != resolved.descriptor.digest
    {
        return Err(
            "pending Containerfile suggestion is stale (the session image, definition, or content \
             changed) — discard it with `skybox image reject` and ask the agent to suggest again"
                .to_owned(),
        );
    }
    Ok(())
}

enum SuggestionDestination {
    InPlace(PathBuf),
    NewUserImage { name: String, path: PathBuf },
}

fn suggestion_destination(
    config: &Config,
    paths: &Paths,
    suggestion: &ContainerfileSuggestion,
    resolved: &ResolvedSessionImage,
    as_name: Option<&str>,
    validate_new_image: bool,
) -> Result<SuggestionDestination, String> {
    match resolved.descriptor.kind {
        ImageKind::Containerfile => {
            if as_name.is_some() {
                return Err(
                    "`--as` is only used when approving a built-in or prebuilt image suggestion"
                        .to_owned(),
                );
            }
            let source = suggestion
                .target
                .source
                .as_deref()
                .ok_or_else(|| "pending suggestion has no editable Containerfile path".to_owned())?;
            Ok(SuggestionDestination::InPlace(PathBuf::from(source)))
        }
        ImageKind::Builtin | ImageKind::Prebuilt => {
            let name = match as_name {
                Some(name) => name.to_owned(),
                None => format!("{}-custom", resolved.descriptor.name),
            };
            if validate_new_image {
                images::validate_new_user_image_name(config, &paths.user_images_dir(), &name)?;
            }
            let path = paths.user_images_dir().join(&name).join("Containerfile");
            Ok(SuggestionDestination::NewUserImage { name, path })
        }
    }
}

fn image_diff_command(args: &[OsString]) -> Result<(), i32> {
    let parsed = parse_image_target_args(args, false).map_err(|error| {
        eprintln!("skybox: `skybox image diff` {error}");
        2
    })?;
    if parsed.help {
        print_image_usage();
        return Ok(());
    }
    let (paths, config) = load_paths_and_config()?;
    let record = resolve_target_record(&paths, parsed.target.as_deref())?;
    let suggestion = load_suggestion_for(&record, &paths)?;
    let resolved = resolve_session_image(&config, &record).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    validate_current_suggestion(&suggestion, &resolved).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let destination =
        suggestion_destination(&config, &paths, &suggestion, &resolved, None, false).map_err(
            |error| {
                eprintln!("skybox: {error}");
                1
            },
        )?;

    let editable_entry = resolved
        .descriptor
        .containerfiles
        .iter()
        .find(|entry| entry.editable);
    let old_content = editable_entry.and_then(|entry| entry.content.as_deref());
    let old_label = editable_entry
        .map(|entry| entry.path.as_str())
        .unwrap_or("/dev/null");
    let new_label = match &destination {
        SuggestionDestination::InPlace(path) => path.display().to_string(),
        SuggestionDestination::NewUserImage { path, .. } => path.display().to_string(),
    };

    println!(
        "target image: {} ({}, {})",
        resolved.descriptor.name,
        resolved.descriptor.reference,
        resolved.descriptor.kind.as_str()
    );
    match &destination {
        SuggestionDestination::InPlace(path) => {
            println!("destination: replace {} in place", path.display());
        }
        SuggestionDestination::NewUserImage { name, path } => {
            println!(
                "destination: new user image `{name}` at {}",
                path.display()
            );
        }
    }
    println!("summary: {}", suggestion.summary);
    if old_content.is_none() && editable_entry.is_some() {
        println!(
            "note: the current editable Containerfile content is unavailable (exceeds the inline bound)"
        );
    }
    print!(
        "{}",
        render_line_diff(
            old_content.unwrap_or_default(),
            &suggestion.containerfile,
            old_label,
            &new_label
        )
    );
    Ok(())
}

fn image_reject_command(args: &[OsString]) -> Result<(), i32> {
    let parsed = parse_image_target_args(args, false).map_err(|error| {
        eprintln!("skybox: `skybox image reject` {error}");
        2
    })?;
    if parsed.help {
        print_image_usage();
        return Ok(());
    }
    let paths = load_paths()?;
    let record = resolve_target_record(&paths, parsed.target.as_deref())?;
    let _suggestion = load_suggestion_for(&record, &paths)?;
    let removed = session::remove_pending_suggestion(&paths, &record.session_id).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    if !removed {
        eprintln!(
            "skybox: no pending Containerfile suggestion for session {}",
            record.session_id
        );
        return Err(1);
    }
    println!(
        "skybox: rejected pending Containerfile suggestion for session {} (no image files changed)",
        record.session_id
    );
    Ok(())
}

fn image_approve_command(args: &[OsString]) -> Result<(), i32> {
    let parsed = parse_image_target_args(args, true).map_err(|error| {
        eprintln!("skybox: `skybox image approve` {error}");
        2
    })?;
    if parsed.help {
        print_image_usage();
        return Ok(());
    }
    let (paths, config) = load_paths_and_config()?;
    let record = resolve_target_record(&paths, parsed.target.as_deref())?;
    let suggestion = load_suggestion_for(&record, &paths)?;
    let resolved = resolve_session_image(&config, &record).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    validate_current_suggestion(&suggestion, &resolved).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    images::validate_containerfile_proposal(&suggestion.containerfile, &resolved.images_dir)
        .map_err(|error| {
            eprintln!("skybox: invalid proposed Containerfile: {error}");
            1
        })?;
    let destination = suggestion_destination(
        &config,
        &paths,
        &suggestion,
        &resolved,
        parsed.as_name.as_deref(),
        true,
    )
    .map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    match destination {
        SuggestionDestination::InPlace(path) => {
            images::replace_user_containerfile(&path, &suggestion.containerfile).map_err(
                |error| {
                    eprintln!("skybox: {error}");
                    1
                },
            )?;
            session::remove_pending_suggestion(&paths, &record.session_id).map_err(|error| {
                eprintln!(
                    "skybox: Containerfile was updated, but the pending suggestion could not be removed: {error}"
                );
                1
            })?;
            println!(
                "skybox: approved Containerfile suggestion for session {}: updated {}",
                record.session_id,
                path.display()
            );
            println!(
                "skybox: the next `skybox` launch rebuilds the image and recreates the container if needed"
            );
            Ok(())
        }
        SuggestionDestination::NewUserImage { name, .. } => {
            let created = images::materialize_user_image(
                &paths.user_images_dir(),
                &name,
                &suggestion.containerfile,
            )
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            let state_dir = paths.session_state_dir(&record.session_id);
            let mut updated = record.clone();
            updated.image_override = Some(name.clone());
            if let Err(error) = session::write_record(&state_dir, &updated) {
                if let Some(directory) = created.parent() {
                    let _ = fs::remove_dir_all(directory);
                }
                eprintln!(
                    "skybox: could not record session image override: {error} — removed {}",
                    created
                        .parent()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "the new image directory".to_owned())
                );
                return Err(1);
            }
            session::remove_pending_suggestion(&paths, &record.session_id).map_err(|error| {
                eprintln!(
                    "skybox: new user image `{name}` was created and recorded, but the pending suggestion could not be removed: {error}"
                );
                1
            })?;
            println!(
                "skybox: approved Containerfile suggestion for session {}: created new user image `{name}` at {}",
                record.session_id,
                created.display()
            );
            println!(
                "skybox: this session's image is now `{name}` (stored as image_override); the next `skybox` launch builds it and recreates the container if needed"
            );
            Ok(())
        }
    }
}

enum DiffOp {
    Equal(String),
    Delete(String),
    Add(String),
}

fn line_diff(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    let mut ops: Vec<DiffOp> = old[..prefix]
        .iter()
        .map(|line| DiffOp::Equal((*line).to_owned()))
        .collect();

    let cells = (old_mid.len() + 1)
        .checked_mul(new_mid.len() + 1)
        .unwrap_or(usize::MAX);
    if cells <= 4_000_000 {
        let rows = old_mid.len() + 1;
        let cols = new_mid.len() + 1;
        let mut table = vec![0u32; rows * cols];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                table[i * cols + j] = if old_mid[i] == new_mid[j] {
                    table[(i + 1) * cols + (j + 1)] + 1
                } else {
                    table[(i + 1) * cols + j].max(table[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old_mid.len() && j < new_mid.len() {
            if old_mid[i] == new_mid[j] {
                ops.push(DiffOp::Equal(old_mid[i].to_owned()));
                i += 1;
                j += 1;
            } else if table[(i + 1) * cols + j] >= table[i * cols + (j + 1)] {
                ops.push(DiffOp::Delete(old_mid[i].to_owned()));
                i += 1;
            } else {
                ops.push(DiffOp::Add(new_mid[j].to_owned()));
                j += 1;
            }
        }
        while i < old_mid.len() {
            ops.push(DiffOp::Delete(old_mid[i].to_owned()));
            i += 1;
        }
        while j < new_mid.len() {
            ops.push(DiffOp::Add(new_mid[j].to_owned()));
            j += 1;
        }
    } else {
        for line in old_mid {
            ops.push(DiffOp::Delete((*line).to_owned()));
        }
        for line in new_mid {
            ops.push(DiffOp::Add((*line).to_owned()));
        }
    }
    for line in &old[old.len() - suffix..] {
        ops.push(DiffOp::Equal((*line).to_owned()));
    }
    ops
}

fn render_line_diff(old: &str, new: &str, old_label: &str, new_label: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = String::new();
    out.push_str(&format!("--- {old_label}\n+++ {new_label}\n"));
    out.push_str(&format!(
        "@@ -1,{} +1,{} @@\n",
        old_lines.len(),
        new_lines.len()
    ));
    for op in line_diff(&old_lines, &new_lines) {
        match op {
            DiffOp::Equal(line) => {
                out.push(' ');
                out.push_str(&line);
                out.push('\n');
            }
            DiffOp::Delete(line) => {
                out.push('-');
                out.push_str(&line);
                out.push('\n');
            }
            DiffOp::Add(line) => {
                out.push('+');
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    out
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
            include_str!("images.rs"),
            include_str!("install.rs"),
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

    #[test]
    fn line_diff_renders_unified_style_changes() {
        let diff = render_line_diff(
            "FROM scratch\nRUN echo old\n",
            "FROM scratch\nRUN echo new\n",
            "/config/Containerfile",
            "/config/Containerfile",
        );
        assert!(diff.starts_with("--- /config/Containerfile\n+++ /config/Containerfile\n"));
        assert!(diff.contains("@@ -1,2 +1,2 @@"), "{diff}");
        assert!(diff.contains(" FROM scratch\n"), "{diff}");
        assert!(diff.contains("-RUN echo old\n"), "{diff}");
        assert!(diff.contains("+RUN echo new\n"), "{diff}");

        let added = render_line_diff("", "FROM scratch\n", "/dev/null", "/new/Containerfile");
        assert!(added.contains("+FROM scratch\n"), "{added}");
    }

    #[test]
    fn image_target_args_parse_as_and_reject_extra_or_unknown_arguments() {
        let parsed = parse_image_target_args(
            &[
                OsString::from("my-app-0123456789ab"),
                OsString::from("--as"),
                OsString::from("custom"),
            ],
            true,
        )
        .unwrap();
        assert_eq!(parsed.target, Some(OsString::from("my-app-0123456789ab")));
        assert_eq!(parsed.as_name.as_deref(), Some("custom"));
        assert!(!parsed.help);

        let equals = parse_image_target_args(&[OsString::from("--as=other")], true).unwrap();
        assert_eq!(equals.as_name.as_deref(), Some("other"));
        assert!(parse_image_target_args(&[OsString::from("--as")], true).is_err());
        assert!(
            parse_image_target_args(&[OsString::from("--as"), OsString::from("a")], false)
                .unwrap_err()
                .contains("unknown option")
        );
        assert!(parse_image_target_args(
            &[OsString::from("one"), OsString::from("two")],
            true
        )
        .unwrap_err()
        .contains("at most one"));
    }
}
