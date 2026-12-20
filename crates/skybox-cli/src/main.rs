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
mod harness;
mod paths;
mod podman;
mod preflight;
mod session;

use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use agent::AgentLayer;
use config::Config;
use harness::Harness;
use paths::{canonical_project, session_id, validate_project_path, Paths};
use podman::ContainerSpec;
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
    if is_agent_command(&args) {
        return agent_dispatch(&args[1..]);
    }
    if is_legacy_opencode_command(&args) {
        let mut forwarded = vec![OsString::from("opencode")];
        forwarded.extend(args[1..].iter().cloned());
        return agent_dispatch(&forwarded);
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
            "skybox: use `skybox agent <harness> ...` to run an agent CLI in the agent container"
        );
        return Err(2);
    }
    launch(&flags)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Flags {
    bridge: bool,
    image: Option<OsString>,
    harness: Option<OsString>,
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

    fn harness_name(&self) -> Result<Option<String>, i32> {
        match &self.harness {
            None => Ok(None),
            Some(value) => match value.to_str() {
                Some(text) if !text.is_empty() => Ok(Some(text.to_owned())),
                _ => {
                    eprintln!("skybox: `--harness` requires a non-empty UTF-8 harness name");
                    Err(2)
                }
            },
        }
    }
}

/// Consume `skybox`'s own leading flags. Leftovers belong to the caller and
/// are rejected; harness flags must follow `skybox agent <harness>`.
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
            Some("--harness") => {
                args.remove(0);
                let Some(value) = args.first().cloned() else {
                    return Err("`--harness` requires a value".to_owned());
                };
                flags.harness = Some(value);
                args.remove(0);
            }
            Some(text) if text.starts_with("--harness=") => {
                flags.harness = Some(OsString::from(&text["--harness=".len()..]));
                args.remove(0);
            }
            _ => break,
        }
    }
    Ok(flags)
}

fn print_usage() {
    println!(
        "skybox — run an agent harness in a rootless Podman session container\n\
         \n\
         Usage:\n\
         \x20\x20skybox [--bridge] [--image <name>] [--harness <name>]\n\
         \x20\x20\x20\x20\x20\x20\x20\x20start or attach the current project's session (harnesses: opencode, pi)\n\
         \x20\x20skybox list                          list sessions (project, session id, image, harness, state)\n\
         \x20\x20skybox unmount [project|id]          stop and remove the session container and bridge, keep state\n\
         \x20\x20skybox session delete [project|id]   delete the session container, bridge and persistent state\n\
         \x20\x20skybox agent <harness> <...>         run an agent-side harness CLI in a container\n\
         \x20\x20skybox opencode <...>                compatibility alias for `skybox agent opencode ...`\n\
         \x20\x20skybox vm <...>                      manage the disposable test VM\n\
         \x20\x20skybox --version                     print the package version\n\
         \n\
         `--bridge` opts in to the human-owned capability bridge for this session\n\
         (one bridge/socket per session). `--image <name>` overrides the configured\n\
         image for this session; `--harness <name>` overrides the configured harness\n\
         (sticky per session). Project image selection and `default_harness` come from\n\
         $XDG_CONFIG_HOME/skybox/config.json (default ~/.config/skybox/config.json).\n\
         \n\
         Harness flags are not forwarded implicitly; use `skybox agent <harness> ...`."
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

fn is_agent_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("agent")
}

fn is_legacy_opencode_command(args: &[OsString]) -> bool {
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

fn record_effective_harness(
    config: &Config,
    record: &SessionRecord,
) -> Result<&'static Harness, String> {
    config
        .resolve_harness(record.harness_override.as_deref())
        .map_err(|error| {
            if let Some(name) = &record.harness_override {
                format!("session harness override `{name}` is invalid: {error}")
            } else {
                error
            }
        })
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
    let mut rows: Vec<(String, String, String, String, String)> = Vec::with_capacity(records.len());
    for record in &records {
        let project = record
            .projects
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let image = record_effective_image(&config, record);
        let harness = record_effective_harness(&config, record).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
        let state = match &podman {
            Some(podman) => podman::container_state(podman, &record.container_name),
            None => "stopped",
        };
        rows.push((
            project,
            record.session_id.clone(),
            image,
            harness.name.to_owned(),
            state.to_owned(),
        ));
    }
    let headers = ("PROJECT", "SESSION", "IMAGE", "HARNESS", "STATE");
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
        rows.iter()
            .map(|row| row.4.chars().count())
            .max()
            .unwrap_or(0)
            .max(headers.4.len()),
    ];
    println!(
        "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}",
        headers.0,
        headers.1,
        headers.2,
        headers.3,
        headers.4,
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3],
        w4 = widths[4]
    );
    for row in &rows {
        println!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}",
            row.0,
            row.1,
            row.2,
            row.3,
            row.4,
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3],
            w4 = widths[4]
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
    harness: &'static Harness,
) -> Result<(PathBuf, PathBuf, AgentLayer), String> {
    let data_dir = paths.session_data_dir(session_id);
    let home = data_dir.join("home");
    session::ensure_private_dir(&data_dir)?;
    session::ensure_private_dir(&data_dir.join("worktrees"))?;
    session::ensure_private_dir(&home)?;

    let layer = AgentLayer::for_harness(paths, harness);
    layer.ensure_session_placeholders(&home)?;
    layer.initialize()?;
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

fn session_spec(
    record: &SessionRecord,
    image_name: &str,
    image_ref: &str,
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
    let home = data_dir.join("home");
    ContainerSpec {
        container_name: Some(record.container_name.clone()),
        session_id: Some(record.session_id.clone()),
        image_name: image_name.to_owned(),
        image_ref: image_ref.to_owned(),
        project: Some(project.clone()),
        session_dir: Some(data_dir.to_path_buf()),
        home: home.clone(),
        workdir: project,
        harness: layer.harness,
        shared_mounts: layer.shared_mounts(&home),
        harness_env: layer.environment(&home),
        mcp_binary: mcp_binary.to_path_buf(),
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

fn print_missing_harness_binary(harness: &Harness, image_name: &str) {
    eprintln!(
        "skybox: harness binary `{}` was not found in image `{image_name}` — select an image \
         that provides it (for example the built-in `{}` image)",
        harness.binary, harness.suggested_image
    );
}

fn status_is_missing_binary(status: ExitStatus) -> bool {
    matches!(status.code(), Some(126) | Some(127))
}

fn run_interactive_command(
    mut command: Command,
    spawn_error: &str,
    wait_error: &str,
    harness: &Harness,
    image_name: &str,
    missing_binary_context: bool,
) -> Result<(), i32> {
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!("skybox: {spawn_error}: {error}");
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
        Ok(status) => {
            if missing_binary_context && status_is_missing_binary(status) {
                print_missing_harness_binary(harness, image_name);
            }
            Err(exit_code(status))
        }
        Err(error) => {
            eprintln!("skybox: {wait_error}: {error}");
            Err(1)
        }
    }
}

fn run_chat(
    podman: &Path,
    container_name: &str,
    harness: &Harness,
    image_name: &str,
) -> Result<(), i32> {
    run_interactive_command(
        podman::chat_command(podman, container_name, harness),
        "could not run podman exec",
        "could not wait for the chat client",
        harness,
        image_name,
        true,
    )
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

// ---------------------------------------------------------------------------
// Launch
// ---------------------------------------------------------------------------

fn launch(flags: &Flags) -> Result<(), i32> {
    let flag_image = flags.image_name()?;
    let flag_harness = flags.harness_name()?;
    let paths = Paths::from_env().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let config = Config::load(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    if let Some(name) = &flag_harness {
        config.validate_harness_name(name).map_err(|error| {
            eprintln!("skybox: {error}");
            2
        })?;
    }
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
    let stored_harness_override = match &flag_harness {
        Some(name) => Some(name.clone()),
        None => existing
            .as_ref()
            .and_then(|record| record.harness_override.clone()),
    };
    if let Some(name) = &stored_harness_override {
        config.validate_harness_name(name).map_err(|error| {
            eprintln!("skybox: session harness override `{name}` is invalid: {error}");
            1
        })?;
    }
    let effective_harness = config
        .resolve_harness(stored_harness_override.as_deref())
        .map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;

    preflight::preflight().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let podman = podman_for_state_commands()?;
    let version = env!("CARGO_PKG_VERSION");
    let images_dir = podman::images_dir();
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let image_ref =
        podman::prepare_image(&podman, &config, &effective_image, &images_dir, version)?;

    let (data_dir, _home, layer) =
        ensure_session_directories(&paths, &session_id, effective_harness).map_err(|error| {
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

    let mut record = SessionRecord::new(
        &session_id,
        &project,
        stored_override,
        stored_harness_override,
    );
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

    run_chat(
        &podman,
        &record.container_name,
        effective_harness,
        &effective_image,
    )
}

// ---------------------------------------------------------------------------
// Explicit agent-side harness CLI (`skybox agent <harness> ...`)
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

fn agent_dispatch(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) {
            print_usage();
            return Ok(());
        }
    }
    let Some(name_arg) = args.first() else {
        eprintln!(
            "skybox: `skybox agent` requires a harness name ({})",
            harness::names()
        );
        return Err(2);
    };
    let Some(name) = name_arg.to_str() else {
        eprintln!("skybox: harness name must be UTF-8");
        return Err(2);
    };
    let descriptor = harness::validate_name(name).map_err(|error| {
        eprintln!("skybox: {error}");
        2
    })?;
    agent_command(descriptor, &args[1..])
}

fn agent_command(harness: &'static Harness, args: &[OsString]) -> Result<(), i32> {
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
    let mcp_binary = podman::skybox_mcp_binary().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let layer = AgentLayer::for_harness(&paths, harness);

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
                    && info.labels.get("skybox.harness").map(String::as_str) == Some(harness.name)
                    && expected_ref.as_deref()
                        == info.labels.get("skybox.image_ref").map(String::as_str)
            });
        if running_matches {
            layer.initialize().map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            let command = podman::exec_command(
                &podman,
                &record.container_name,
                &project,
                args,
                tty,
                harness,
            );
            return run_interactive_command(
                command,
                "could not run podman",
                "could not wait for the harness CLI",
                harness,
                &effective_image,
                true,
            );
        }
    }

    let image_ref =
        podman::prepare_image(&podman, &config, &effective_image, &images_dir, version)?;

    layer.initialize().map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;

    let spec = match record_opt {
        Some(record) => {
            let data_dir = ensure_session_directories(&paths, &record.session_id, harness)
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
                image_name: effective_image.clone(),
                image_ref,
                project: Some(project_mount),
                session_dir: Some(data_dir.clone()),
                home: home.clone(),
                workdir: project.clone(),
                harness,
                shared_mounts: layer.shared_mounts(&home),
                harness_env: layer.environment(&home),
                mcp_binary: mcp_binary.clone(),
                runtime_dir: Some(runtime_dir),
                exports_descriptor: descriptor_for(&record),
            }
        }
        None => {
            let home = PathBuf::from("/home/agent");
            ContainerSpec {
                container_name: None,
                session_id: None,
                image_name: effective_image.clone(),
                image_ref,
                project: None,
                session_dir: None,
                home: home.clone(),
                workdir: home.clone(),
                harness,
                shared_mounts: layer.shared_mounts(&home),
                harness_env: layer.environment(&home),
                mcp_binary,
                runtime_dir: None,
                exports_descriptor: exports_descriptor(&[]).to_string(),
            }
        }
    };

    let command = podman::one_off_command(&podman, &spec, args, tty);
    run_interactive_command(
        command,
        "could not run podman",
        "could not wait for the harness CLI",
        harness,
        &effective_image,
        true,
    )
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
                harness: None,
                help: true,
                version: false,
            }
        );
        assert_eq!(args, vec![OsString::from("--model"), OsString::from("x")]);
    }

    #[test]
    fn harness_flag_parses_both_forms_and_requires_a_value() {
        let mut args = vec![OsString::from("--harness"), OsString::from("pi")];
        let flags = parse_flags(&mut args).unwrap();
        assert_eq!(flags.harness, Some(OsString::from("pi")));
        assert_eq!(flags.harness_name().unwrap(), Some("pi".to_owned()));
        assert!(args.is_empty());

        let mut args = vec![OsString::from("--harness=opencode")];
        let flags = parse_flags(&mut args).unwrap();
        assert_eq!(flags.harness_name().unwrap(), Some("opencode".to_owned()));
        assert!(args.is_empty());

        let mut args = vec![OsString::from("--harness")];
        let error = parse_flags(&mut args).unwrap_err();
        assert!(error.contains("requires a value"), "{error}");

        let mut args = vec![OsString::from("--harness=")];
        let flags = parse_flags(&mut args).unwrap();
        assert_eq!(flags.harness_name().unwrap_err(), 2);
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
        assert!(is_agent_command(&[
            OsString::from("agent"),
            OsString::from("pi")
        ]));
        assert!(is_legacy_opencode_command(&[OsString::from("opencode")]));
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
        assert!(!is_agent_command(&[OsString::from("agent-foo")]));
        assert!(!is_legacy_opencode_command(&[OsString::from(
            "opencode-foo"
        )]));
        assert!(!is_unmount_command(&[OsString::from("unmounting")]));
        assert!(!is_list_command(&[
            OsString::from("--bridge"),
            OsString::from("list")
        ]));
    }

    #[test]
    fn agent_dispatch_rejects_missing_and_unknown_harnesses_before_work() {
        assert_eq!(agent_dispatch(&[]).unwrap_err(), 2);
        let unknown = agent_dispatch(&[OsString::from("nope")]).unwrap_err();
        assert_eq!(unknown, 2);
        assert!(agent_dispatch(&[OsString::from("--help")]).is_ok());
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
            Some("pi".to_owned()),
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
        let outer_record = SessionRecord::new("outer-111111111111", &outer, None, None);
        let inner_record = SessionRecord::new("inner-222222222222", &inner, None, None);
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
        let mut record = SessionRecord::new("app-111111111111", Path::new("/work/app"), None, None);
        assert_eq!(record_effective_image(&config, &record), "default");
        record.image_override = Some("rust".to_owned());
        assert_eq!(record_effective_image(&config, &record), "rust");
    }

    #[test]
    fn record_effective_harness_prefers_override_then_config_default() {
        let config = Config::parse(r#"{"default_harness":"pi"}"#).unwrap();
        let mut record = SessionRecord::new("app-111111111111", Path::new("/work/app"), None, None);
        assert_eq!(
            record_effective_harness(&config, &record).unwrap().name,
            "pi"
        );
        record.harness_override = Some("opencode".to_owned());
        assert_eq!(
            record_effective_harness(&config, &record).unwrap().name,
            "opencode"
        );
        record.harness_override = Some("nope".to_owned());
        let error = record_effective_harness(&config, &record).unwrap_err();
        assert!(error.contains("session harness override"), "{error}");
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
            include_str!("harness.rs"),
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
