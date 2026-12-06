//! `skybox` — export the cwd to the agent, list and unmount exports, optionally
//! start the capability bridge, attach the human TUI, and dispatch the explicit
//! `opencode` and `vm` subcommands. OpenCode flags are never forwarded
//! implicitly; `skybox opencode ...` runs the agent's CLI as `opencode-agent`.
//!
//! It replaces the original shell client. It runs local host commands
//! (`sudo`, `mount`, `umount`, `curl`, `git`, `setsid`, `opencode`,
//! `skybox-vm`) but never constructs a shell command line: every argument is an
//! argv element.

#![forbid(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use sha2::{Digest, Sha256};

const SIDECAR: &str = "/run/opencode-agent/server.json";
const AGENT_USER: &str = "opencode-agent";
const DEFAULT_BRIDGE: &str = "/usr/bin/skybox-bridge";
const DEFAULT_VM: &str = "/usr/bin/skybox-vm";
const BUSY_HOLDERS: &str = "__busy-holders";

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
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();

    if args.first().and_then(|arg| arg.to_str()) == Some(BUSY_HOLDERS) {
        return busy_holders_command(&args[1..]);
    }

    // `vm` and `opencode` are subcommands, not arguments for the chat client.
    // `list` and `unmount` manage exports. Dispatch before loading the sidecar
    // so `vm`/`opencode` work with the server stopped.
    if is_list_command(&args) {
        return list_command(&args[1..]);
    }
    if is_unmount_command(&args) {
        return unmount_command(&args[1..]);
    }
    if is_allow_pr_command(&args) {
        return allow_pr_command(&args[1..]);
    }
    if is_vm_command(&args) {
        return vm_command(&args[1..]);
    }
    if is_opencode_command(&args) {
        return opencode_command(&args[1..]);
    }

    let flags = parse_flags(&mut args);
    if flags.help {
        print_usage();
        return Ok(());
    }
    if flags.version {
        println!("skybox {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if let Some(extra) = args.first() {
        if extra.to_str() == Some("--unmount") {
            eprintln!("skybox: `--unmount` is now the `skybox unmount [project]` subcommand");
            return Err(2);
        }
        eprintln!(
            "skybox: unexpected argument `{}` — `skybox` takes only its own flags",
            extra.to_string_lossy()
        );
        eprintln!("skybox: use `skybox opencode ...` to run the OpenCode CLI as {AGENT_USER}");
        return Err(2);
    }
    let bridge = flags.bridge;

    let (sidecar, agent_gid) = load_sidecar()?;
    let Some(agent_uid) = resolve_agent_uid() else {
        return Err(1);
    };

    let src = match fs::canonicalize(".") {
        Ok(path) => path,
        Err(error) => {
            eprintln!("skybox: could not resolve the current directory: {error}");
            return Err(1);
        }
    };

    let mounts = SystemMounts;
    let choice = resolve_target(&sidecar.projects_root, &src, &mounts);

    if choice.mounted {
        println!("skybox: already mounted: {}", choice.target.display());
    } else {
        mount(
            &src,
            &choice.target,
            &idmap(
                rustix::process::geteuid().as_raw(),
                rustix::process::getegid().as_raw(),
                agent_uid,
                agent_gid,
            ),
        )?;
    }

    health_check(&sidecar.url, &sidecar.password)?;

    if bridge {
        if ensure_bridges(&sidecar.projects_root, agent_gid) {
            let bridges = bridges_dir(&sidecar.projects_root);
            if !record_origin(&bridges, &choice.target, &src) {
                eprintln!(
                    "skybox: could not snapshot the repository remote — capabilities disabled"
                );
            }
            let state_dir = skybox_state::default_dir();
            if state_dir.is_none() {
                eprintln!(
                    "skybox: no XDG_STATE_HOME or HOME — branch updates and edit_pr disabled"
                );
            }
            start_bridge(
                &bridges,
                &sidecar.projects_root,
                agent_uid,
                agent_gid,
                state_dir.as_deref(),
            );
        } else {
            eprintln!(
                "skybox: could not prepare {} — capabilities disabled",
                bridges_root(&sidecar.projects_root).display()
            );
        }
    }

    run_opencode(&sidecar.url, &choice.target, &sidecar.password)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Flags {
    bridge: bool,
    help: bool,
    version: bool,
}

/// Consume `skybox`'s own leading flags. Anything left over is rejected by
/// `run()`; OpenCode flags belong after the explicit `skybox opencode`
/// subcommand, not here.
fn parse_flags(args: &mut Vec<OsString>) -> Flags {
    let mut flags = Flags::default();
    while let Some(first) = args.first() {
        match first.to_str() {
            Some("--bridge") => flags.bridge = true,
            Some("--help") | Some("-h") => flags.help = true,
            Some("--version") | Some("-V") => flags.version = true,
            _ => break,
        }
        args.remove(0);
    }
    flags
}

fn print_usage() {
    println!(
        "skybox — export the current directory and chat with the agent\n\
         \n\
         Usage:\n\
         \x20\x20skybox [--bridge]         mount the current directory and open the chat\n\
         \x20\x20skybox list               list the open exports under the coding root\n\
         \x20\x20skybox unmount [project]  close the current directory's export or a named one\n\
         \x20\x20skybox allow-pr <number> [project]\n\
         \x20\x20                          let the agent update a PR the bridge did not open\n\
         \x20\x20skybox allow-pr --list    list the explicit pull-request grants\n\
         \x20\x20skybox allow-pr --remove <number> [project]\n\
         \x20\x20                          revoke a grant\n\
         \x20\x20skybox --version          print the package version\n\
         \x20\x20skybox opencode <...>     run the agent's OpenCode CLI as {}\n\
         \x20\x20skybox vm <...>           manage the disposable test VM\n\
         \n\
         `project` is a name from `skybox list`, an agent-side path under the\n\
         coding root, or the host path of the exported project.\n\
         \n\
         OpenCode flags are not forwarded implicitly; use `skybox opencode ...`.",
        AGENT_USER
    );
}

// ---------------------------------------------------------------------------
// The `vm` subcommand
// ---------------------------------------------------------------------------

/// The first argument is reserved for subcommands; `vm` and `opencode` are the
/// only ones today.
fn is_vm_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("vm")
}

fn is_opencode_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("opencode")
}

/// Fixed path, like `skybox-bridge`, so the agent's `PATH` cannot substitute a
/// different binary. `SKYBOX_VM` is the developer override for a fresh checkout.
fn vm_binary_from(value: Option<OsString>) -> PathBuf {
    value
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_VM))
}

fn vm_binary() -> PathBuf {
    vm_binary_from(std::env::var_os("SKYBOX_VM"))
}

/// `skybox vm ...` is a dispatcher, not a linked subcommand: `skybox-vm` stays
/// a separate binary (and a separate Cargo project), so the agent-side lock
/// does not gain the VM's dependencies. `exec` keeps the terminal and signals.
fn vm_command(args: &[OsString]) -> Result<(), i32> {
    let binary = vm_binary();
    if !is_executable(&binary) {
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
    Err(if error.kind() == ErrorKind::NotFound {
        127
    } else {
        1
    })
}

/// `skybox opencode ...` is the explicit escape hatch for the agent's OpenCode
/// CLI: config/auth/MCP commands (`mcp add`, `auth login`, `models`, …) must
/// run as `opencode-agent` against its own home, not as the human. The chat
/// path never forwards arguments here implicitly.
fn opencode_command(args: &[OsString]) -> Result<(), i32> {
    let Some(home) = resolve_agent_home() else {
        return Err(1);
    };

    let mut command = opencode_invocation(&home, args);
    let error = command.exec();
    eprintln!("skybox: could not run opencode as {AGENT_USER}: {error}");
    Err(if error.kind() == ErrorKind::NotFound {
        127
    } else {
        1
    })
}

/// `sudo` needs `--` before the command so OpenCode flags such as `--help` are
/// not parsed as sudo options. The cwd is the agent's home: global commands
/// (`mcp add --global`, `auth login`) do not depend on the human's project.
fn opencode_invocation(home: &Path, args: &[OsString]) -> Command {
    let mut command = Command::new("sudo");
    command.args(["-u", AGENT_USER, "-H", "--", "opencode"]);
    if args.is_empty() {
        command.arg("--help");
    } else {
        command.args(args);
    }
    command.current_dir(home);
    command
}

// ---------------------------------------------------------------------------
// The `list` and `unmount` subcommands
// ---------------------------------------------------------------------------

fn is_list_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("list")
}

fn is_unmount_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("unmount")
}

fn is_allow_pr_command(args: &[OsString]) -> bool {
    args.first().and_then(|arg| arg.to_str()) == Some("allow-pr")
}

fn wants_help(arg: &OsStr) -> bool {
    matches!(arg.to_str(), Some("--help") | Some("-h"))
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

    let (sidecar, _agent_gid) = load_sidecar()?;
    let mounts = read_mounts()?;
    let exports = skybox_policy::live_exports(&mounts, &sidecar.projects_root);

    if exports.is_empty() {
        println!(
            "skybox: no open projects under {}",
            sidecar.projects_root.display()
        );
        return Ok(());
    }

    let rows: Vec<(String, String)> = exports
        .iter()
        .map(|export| {
            let name = export
                .mountpoint
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| export.mountpoint.display().to_string());
            let source = export
                .source
                .as_ref()
                .map(|source| source.display().to_string())
                .unwrap_or_else(|| "-".to_owned());
            (name, source)
        })
        .collect();
    let width = rows
        .iter()
        .map(|(name, _)| name.chars().count())
        .max()
        .unwrap_or(7)
        .max(7);

    println!("{:<width$}  SOURCE", "PROJECT", width = width);
    for (name, source) in rows {
        println!("{:<width$}  {}", name, source, width = width);
    }
    println!("close one: skybox unmount <project>");
    Ok(())
}

fn unmount_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) {
            print_usage();
            return Ok(());
        }
    }
    if args.len() > 1 {
        eprintln!("skybox: `skybox unmount` takes at most one project");
        return Err(2);
    }

    let (sidecar, _agent_gid) = load_sidecar()?;
    let mounts = SystemMounts;
    let target = match args.first() {
        None => {
            let src = match fs::canonicalize(".") {
                Ok(path) => path,
                Err(error) => {
                    eprintln!("skybox: could not resolve the current directory: {error}");
                    return Err(1);
                }
            };
            match mountpoint_ancestor(&sidecar.projects_root, &src, &mounts) {
                Some(target) => target,
                None => {
                    let choice = resolve_target(&sidecar.projects_root, &src, &mounts);
                    if choice.mounted {
                        choice.target
                    } else {
                        mounted_target_from(&sidecar.projects_root, &src, &mounts)
                            .unwrap_or(choice.target)
                    }
                }
            }
        }
        Some(project) => match resolve_unmount_target(&sidecar.projects_root, project, &mounts) {
            Some(target) => target,
            None => {
                eprintln!(
                    "skybox: no open project matches `{}` — `skybox list` shows the open ones",
                    project.to_string_lossy()
                );
                return Err(1);
            }
        },
    };
    unmount_target(&target)
}

/// The live export containing the current directory, or the target a plain
/// `skybox` in this directory would use.
fn current_target(projects_root: &Path, mounts: &impl MountProbe) -> Option<PathBuf> {
    let src = fs::canonicalize(".").ok()?;
    match mountpoint_ancestor(projects_root, &src, mounts) {
        Some(target) => Some(target),
        None => {
            let choice = resolve_target(projects_root, &src, mounts);
            if choice.mounted {
                Some(choice.target)
            } else {
                mounted_target_from(projects_root, &src, mounts).or(Some(choice.target))
            }
        }
    }
}

fn valid_export_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/')
}

fn read_recorded_origin(bridges: &Path, name: &str) -> Option<String> {
    let path = bridges.join("origins").join(name);
    if !fs::symlink_metadata(&path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
    {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("remote")?.as_str().map(str::to_owned)
}

/// Resolve a `skybox allow-pr` project to its recorded repository.
fn resolve_grant_target(
    projects_root: &Path,
    project: Option<&OsStr>,
) -> Result<(String, String, String), String> {
    let mounts = SystemMounts;
    let target = match project {
        Some(project) => resolve_unmount_target(projects_root, project, &mounts),
        None => current_target(projects_root, &mounts),
    };
    let Some(target) = target else {
        return Err(match project {
            Some(project) => format!(
                "no open project matches `{}` — `skybox list` shows the open ones",
                project.to_string_lossy()
            ),
            None => "no open project in this directory — run `skybox --bridge` first".to_owned(),
        });
    };
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !valid_export_name(&name) {
        return Err("could not read the export name".to_owned());
    }
    let remote = read_recorded_origin(&bridges_dir(projects_root), &name).ok_or_else(|| {
        format!("no recorded remote for `{name}` — run `skybox --bridge` in the project first")
    })?;
    let remote = skybox_policy::parse_github_remote(&remote).map_err(|err| err.to_string())?;
    Ok((remote.owner, remote.repo, name))
}

fn allow_pr_command(args: &[OsString]) -> Result<(), i32> {
    let mut list = false;
    let mut remove = false;
    let mut number: Option<u64> = None;
    let mut project: Option<OsString> = None;

    for arg in args {
        match arg.to_str() {
            Some("--help") | Some("-h") => {
                print_usage();
                return Ok(());
            }
            Some("--list") => list = true,
            Some("--remove") => remove = true,
            Some(text) if text.starts_with('-') => {
                eprintln!("skybox: unrecognized argument for `skybox allow-pr`: {text}");
                return Err(2);
            }
            _ => {
                if number.is_none() && !list {
                    match arg.to_str().and_then(|value| value.parse::<u64>().ok()) {
                        Some(value) if value > 0 => number = Some(value),
                        _ => {
                            eprintln!("skybox: `skybox allow-pr` expects a pull-request number");
                            return Err(2);
                        }
                    }
                } else if project.is_none() {
                    project = Some(arg.clone());
                } else {
                    eprintln!("skybox: `skybox allow-pr` takes at most one project");
                    return Err(2);
                }
            }
        }
    }

    if list && remove {
        eprintln!("skybox: `skybox allow-pr` takes --list or --remove, not both");
        return Err(2);
    }
    if remove && number.is_none() {
        eprintln!("skybox: `skybox allow-pr --remove` needs a pull-request number");
        return Err(2);
    }
    if !list && !remove && number.is_none() {
        eprintln!("skybox: `skybox allow-pr` needs a pull-request number");
        return Err(2);
    }

    let (sidecar, _agent_gid) = load_sidecar()?;
    let state_dir = match skybox_state::default_dir() {
        Some(path) => path,
        None => {
            eprintln!("skybox: no XDG_STATE_HOME or HOME — cannot store the grant");
            return Err(1);
        }
    };
    let state = match skybox_state::State::open_or_create(&state_dir) {
        Ok(state) => state,
        Err(error) => {
            eprintln!(
                "skybox: could not open the state directory {}: {error}",
                state_dir.display()
            );
            return Err(1);
        }
    };

    if list {
        let filter = match project.as_deref() {
            Some(project) => match resolve_grant_target(&sidecar.projects_root, Some(project)) {
                Ok((owner, repo, _name)) => Some((owner, repo)),
                Err(message) => {
                    eprintln!("skybox: {message}");
                    return Err(1);
                }
            },
            None => None,
        };
        let records = match state.list_allow(
            filter
                .as_ref()
                .map(|(owner, repo)| (owner.as_str(), repo.as_str())),
        ) {
            Ok(records) => records,
            Err(error) => {
                eprintln!("skybox: could not read the grants: {error}");
                return Err(1);
            }
        };
        if records.is_empty() {
            println!("skybox: no explicitly allowed pull requests");
        }
        for record in records {
            println!("{}/{}#{}", record.owner, record.repo, record.number);
        }
        return Ok(());
    }

    let number = number.expect("checked above");

    if remove {
        // An explicit project is authoritative. Without one, use the current
        // export; if the grant outlived the export, fall back to the one grant
        // with this number so the human can still revoke it.
        let resolved = match project.as_deref() {
            Some(project) => match resolve_grant_target(&sidecar.projects_root, Some(project)) {
                Ok(resolved) => Some(resolved),
                Err(message) => {
                    eprintln!("skybox: {message}");
                    return Err(1);
                }
            },
            None => resolve_grant_target(&sidecar.projects_root, None).ok(),
        };
        if let Some((owner, repo, _name)) = resolved {
            match state.remove_allow(&owner, &repo, number) {
                Ok(true) => println!("removed {owner}/{repo}#{number}"),
                Ok(false) => println!("no explicit grant for {owner}/{repo}#{number}"),
                Err(error) => {
                    eprintln!("skybox: could not remove the grant: {error}");
                    return Err(1);
                }
            }
            return Ok(());
        }

        let records = match state.list_allow(None) {
            Ok(records) => records,
            Err(error) => {
                eprintln!("skybox: could not read the grants: {error}");
                return Err(1);
            }
        };
        let matches: Vec<_> = records
            .into_iter()
            .filter(|record| record.number == number)
            .collect();
        match matches.as_slice() {
            [] => println!("no explicit grant for #{number}"),
            [record] => match state.remove_allow(&record.owner, &record.repo, number) {
                Ok(_) => println!("removed {}/{}#{}", record.owner, record.repo, number),
                Err(error) => {
                    eprintln!("skybox: could not remove the grant: {error}");
                    return Err(1);
                }
            },
            _ => {
                println!("grant #{number} exists in several repositories:");
                for record in matches {
                    println!("  {}/{}", record.owner, record.repo);
                }
                println!("name the project: skybox allow-pr --remove {number} <project>");
            }
        }
        return Ok(());
    }

    let (owner, repo, name) = match resolve_grant_target(&sidecar.projects_root, project.as_deref())
    {
        Ok(resolved) => resolved,
        Err(message) => {
            eprintln!("skybox: {message}");
            return Err(1);
        }
    };

    let record = skybox_state::AllowRecord {
        owner: owner.clone(),
        repo: repo.clone(),
        number,
    };
    if let Err(error) = state.write_allow(&record) {
        eprintln!("skybox: could not store the grant: {error}");
        return Err(1);
    }
    println!(
        "allowed {owner}/{repo}#{number} for `open_pr` + `edit_pr` (non-force; export `{name}`)"
    );
    Ok(())
}

fn read_mounts() -> Result<Vec<skybox_policy::Mount>, i32> {
    skybox_policy::read_mountinfo(Path::new(skybox_policy::mountinfo::DEFAULT_MOUNTINFO)).map_err(
        |error| {
            eprintln!("skybox: could not read the mount table: {error}");
            1
        },
    )
}

/// Resolve a `skybox unmount` argument to a live target: a name from
/// `skybox list`, a path under the coding root, or a host project path.
fn resolve_unmount_target(
    root: &Path,
    project: &OsStr,
    mounts: &impl MountProbe,
) -> Option<PathBuf> {
    let raw = Path::new(project);

    // A bare name selects the entry `skybox list` prints.
    if raw.components().count() == 1 && raw.file_name() == Some(project) {
        let target = root.join(project);
        if mounts.is_mountpoint(&target) {
            return Some(target);
        }
    }

    let real = fs::canonicalize(raw).ok()?;
    if let Some(target) = mountpoint_ancestor(root, &real, mounts) {
        return Some(target);
    }

    // A host path selects the same target `skybox` would mount.
    let choice = resolve_target(root, &real, mounts);
    if choice.mounted {
        return Some(choice.target);
    }

    // The clean name may have been freed since a collision put this source at
    // a hashed target; the mount table still knows where it lives.
    mounted_target_from(root, &real, mounts)
}

/// Any live mountpoint under `root` whose source is `src`.
fn mounted_target_from(root: &Path, src: &Path, mounts: &impl MountProbe) -> Option<PathBuf> {
    mounts.mountpoints().into_iter().find(|target| {
        target != root && target.starts_with(root) && mounts.mounted_from(target, src)
    })
}

/// The deepest mountpoint under `root` that contains `path`.
fn mountpoint_ancestor(root: &Path, path: &Path, mounts: &impl MountProbe) -> Option<PathBuf> {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut current = path;
    while current != root && current.starts_with(&root) {
        if mounts.is_mountpoint(current) {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
    None
}

// ---------------------------------------------------------------------------
// Sidecar and identity
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Sidecar {
    url: String,
    password: String,
    projects_root: PathBuf,
}

/// Parse the service-sidecar JSON. Pure so the shape is testable without
/// `/run`.
fn parse_sidecar(text: &str) -> Result<Sidecar, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "expected a JSON object".to_owned())?;
    let field = |name: &str| -> Result<String, String> {
        object
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("missing string field `{name}`"))
    };
    Ok(Sidecar {
        url: field("url")?,
        password: field("password")?,
        projects_root: PathBuf::from(field("projects_root")?),
    })
}

fn load_sidecar() -> Result<(Sidecar, u32), i32> {
    let metadata = match fs::metadata(SIDECAR) {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => {
            eprintln!(
                "skybox: no server sidecar at {SIDECAR} — start the server with: sudo systemctl start opencode-agent"
            );
            return Err(1);
        }
    };
    let text = match fs::read_to_string(SIDECAR) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("skybox: could not read server sidecar at {SIDECAR}: {error}");
            return Err(1);
        }
    };
    let sidecar = parse_sidecar(&text).map_err(|error| {
        eprintln!("skybox: invalid server sidecar at {SIDECAR}: {error}");
        1
    })?;
    Ok((sidecar, metadata.gid()))
}

/// `id -u opencode-agent`, falling back to `/etc/passwd` when `id` is not
/// installed. A failing `id` has already printed its own diagnostic, which is
/// what the shell script exposed.
fn resolve_agent_uid() -> Option<u32> {
    match Command::new("id").arg("-u").arg(AGENT_USER).output() {
        Ok(output) if output.status.success() => {
            match String::from_utf8_lossy(&output.stdout).trim().parse() {
                Ok(uid) => Some(uid),
                Err(_) => {
                    eprintln!("skybox: could not parse the uid of {AGENT_USER}");
                    None
                }
            }
        }
        Ok(output) => {
            if output.stderr.is_empty() {
                eprintln!("skybox: could not resolve the uid of {AGENT_USER}");
            } else {
                eprint!("{}", String::from_utf8_lossy(&output.stderr));
            }
            None
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            match fs::read_to_string("/etc/passwd")
                .ok()
                .and_then(|passwd| find_passwd_uid(&passwd, AGENT_USER))
            {
                Some(uid) => Some(uid),
                None => {
                    eprintln!("skybox: user {AGENT_USER} not found");
                    None
                }
            }
        }
        Err(error) => {
            eprintln!("skybox: could not run id: {error}");
            None
        }
    }
}

fn find_passwd_uid(passwd: &str, name: &str) -> Option<u32> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        let _password = fields.next()?;
        fields.next()?.parse().ok()
    })
}

fn find_passwd_home(passwd: &str, name: &str) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        let _password = fields.next()?;
        let _uid = fields.next()?;
        let _gid = fields.next()?;
        let _gecos = fields.next()?;
        fields.next().map(str::to_owned)
    })
}

/// The home `sudo -u opencode-agent -H` will use. `getent` covers NSS; the
/// package creates a local account, so `/etc/passwd` is the fallback.
fn resolve_agent_home() -> Option<PathBuf> {
    let from_getent = Command::new("getent")
        .args(["passwd", AGENT_USER])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            let text = String::from_utf8_lossy(&output.stdout);
            find_passwd_home(&text, AGENT_USER)
        });
    if let Some(home) = from_getent {
        return Some(PathBuf::from(home));
    }

    match fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| find_passwd_home(&passwd, AGENT_USER))
    {
        Some(home) => Some(PathBuf::from(home)),
        None => {
            eprintln!("skybox: user {AGENT_USER} not found");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Target selection
// ---------------------------------------------------------------------------

trait MountProbe {
    fn is_mountpoint(&self, path: &Path) -> bool;
    fn mounted_from(&self, target: &Path, src: &Path) -> bool;
    fn mountpoints(&self) -> Vec<PathBuf>;
}

struct SystemMounts;

impl MountProbe for SystemMounts {
    fn is_mountpoint(&self, path: &Path) -> bool {
        match fs::read_to_string("/proc/self/mountinfo") {
            Ok(data) => mountinfo_contains(&data, path),
            Err(_) => false,
        }
    }

    fn mounted_from(&self, target: &Path, src: &Path) -> bool {
        if !self.is_mountpoint(target) {
            return false;
        }
        let (Ok(target), Ok(src)) = (fs::metadata(target), fs::metadata(src)) else {
            return false;
        };
        target.dev() == src.dev() && target.ino() == src.ino()
    }

    fn mountpoints(&self) -> Vec<PathBuf> {
        fs::read_to_string("/proc/self/mountinfo")
            .map(|data| mountinfo_paths(&data))
            .unwrap_or_default()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TargetChoice {
    target: PathBuf,
    mounted: bool,
}

/// `basename(realpath)`, with the reserved names hashed. `worktrees` is the
/// agent's scratch space and `.bridges` holds the capability sockets; neither
/// may be a mount target (D13).
fn target_name(src: &Path) -> OsString {
    let base = src
        .file_name()
        .map(OsStr::to_os_string)
        .unwrap_or_else(|| OsString::from("/"));
    if base == OsStr::new("worktrees") || base == OsStr::new(".bridges") {
        let mut hashed = base;
        hashed.push(format!("-{}", short_hash(src)));
        hashed
    } else {
        base
    }
}

/// Append a basename to the root the way `"$root/$base"` does — a basename of
/// `/` must not turn the target into `/` itself.
fn target_path(root: &Path, name: &OsStr) -> PathBuf {
    if name == OsStr::new("/") {
        return root.to_path_buf();
    }
    let bytes = name.as_bytes();
    if let Some(relative) = bytes.strip_prefix(b"/") {
        return root.join(OsStr::from_bytes(relative));
    }
    root.join(name)
}

/// `$root/$base`, or `$root/$base-<sha256[:8]>` when the clean target is
/// already a mount from another source (D5).
fn resolve_target(root: &Path, src: &Path, mounts: &impl MountProbe) -> TargetChoice {
    let base = target_name(src);
    let mut target = target_path(root, &base);

    if mounts.mounted_from(&target, src) {
        return TargetChoice {
            target,
            mounted: true,
        };
    }

    if mounts.is_mountpoint(&target) {
        let mut hashed = base;
        hashed.push(format!("-{}", short_hash(src)));
        target = target_path(root, &hashed);
        if mounts.mounted_from(&target, src) {
            return TargetChoice {
                target,
                mounted: true,
            };
        }
    }

    TargetChoice {
        target,
        mounted: false,
    }
}

fn short_hash(src: &Path) -> String {
    let digest = Sha256::digest(src.as_os_str().as_bytes());
    hex::encode(digest)[..8].to_owned()
}

fn mountinfo_paths(data: &str) -> Vec<PathBuf> {
    data.lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(decode_mountinfo_path)
        .collect()
}

fn mountinfo_contains(data: &str, path: &Path) -> bool {
    mountinfo_paths(data)
        .iter()
        .any(|mount| mount.as_path() == path)
}

/// mountinfo escapes space, tab, newline and backslash as three octal digits.
fn decode_mountinfo_path(field: &str) -> PathBuf {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
                let value = (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0');
                decoded.push(value);
                index += 4;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    PathBuf::from(OsString::from_vec(decoded))
}

/// Both directions, as the kernel stores them: `b:` when the two identities
/// coincide, otherwise `u:` plus `g:`. The outer gid is the sidecar's gid (the
/// service's effective `Group=`), never the agent's passwd primary group.
fn idmap(me_uid: u32, me_gid: u32, agent_uid: u32, agent_gid: u32) -> String {
    if me_uid == agent_uid && me_gid == agent_gid {
        format!("b:{me_uid}:{agent_uid}:1")
    } else {
        format!("u:{me_uid}:{agent_uid}:1 g:{me_gid}:{agent_gid}:1")
    }
}

// ---------------------------------------------------------------------------
// Mounting
// ---------------------------------------------------------------------------

fn mount(src: &Path, target: &Path, idmap: &str) -> Result<(), i32> {
    println!(
        "skybox: mounting {} for the agent (sudo — one prompt per project)",
        src.display()
    );

    let mut mkdir = Command::new("sudo");
    mkdir.args(["mkdir", "-p"]).arg(target);
    require_success(&mut mkdir)?;

    let options = format!("bind,nosuid,nodev,X-mount.idmap={idmap}");
    let mut mount = Command::new("sudo");
    mount
        .arg("mount")
        .arg("-o")
        .arg(options)
        .arg(src)
        .arg(target);
    require_success(&mut mount)?;

    println!("skybox: mounted: {}", target.display());
    Ok(())
}

fn require_success(command: &mut Command) -> Result<(), i32> {
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(exit_code(status)),
        Err(error) => {
            eprintln!(
                "skybox: could not run {}: {error}",
                command.get_program().to_string_lossy()
            );
            Err(127)
        }
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

fn unmount_target(target: &Path) -> Result<(), i32> {
    if !SystemMounts.is_mountpoint(target) {
        println!("skybox: nothing mounted at {}", target.display());
        return Ok(());
    }

    println!("skybox: unmounting {}", target.display());
    if sudo_umount(target, false) {
        println!("skybox: unmounted {}", target.display());
        return Ok(());
    }

    eprintln!(
        "skybox: {} is busy — still referenced by:",
        target.display()
    );
    print_busy_holders(target);
    eprintln!("skybox: falling back to a lazy unmount (umount -l)");
    if sudo_umount(target, true) {
        eprintln!(
            "skybox: lazy-unmounted. NOTE: `umount -l` only detaches the mount from the\n\
             skybox: namespace — any process listed above keeps the OLD, detached mount,\n\
             skybox: including its idmap. Re-run `skybox` for a fresh export, but quit or\n\
             skybox: restart those processes first, or the session will keep using the stale\n\
             skybox: mount (an old idmap keeps failing file creation with EOVERFLOW)."
        );
        Ok(())
    } else {
        eprintln!("skybox: lazy unmount failed too — nothing changed");
        Err(1)
    }
}

fn sudo_umount(target: &Path, lazy: bool) -> bool {
    let mut command = Command::new("sudo");
    command.arg("umount");
    if lazy {
        command.arg("-l");
    }
    command.arg(target);
    match command.status() {
        Ok(status) => status.success(),
        Err(error) => {
            eprintln!("skybox: could not run sudo: {error}");
            false
        }
    }
}

/// The holder scan must run as root to see other users' descriptors, so
/// re-exec ourselves through sudo rather than interpolating the target into a
/// `sh -c` string.
fn print_busy_holders(target: &Path) {
    match std::env::current_exe() {
        Ok(executable) => {
            let _ = Command::new("sudo")
                .arg(executable)
                .arg(BUSY_HOLDERS)
                .arg(target)
                .status();
        }
        Err(error) => {
            eprintln!("skybox: could not locate the skybox binary: {error}");
            let mut stdout = io::stdout().lock();
            let _ = scan_holders(target, &mut stdout);
        }
    }
}

fn busy_holders_command(args: &[OsString]) -> Result<(), i32> {
    let Some(target) = args.first() else {
        eprintln!("skybox: {BUSY_HOLDERS} requires a target");
        return Err(2);
    };
    let mut stdout = io::stdout().lock();
    if let Err(error) = scan_holders(Path::new(target), &mut stdout) {
        eprintln!("skybox: could not scan for mount holders: {error}");
        return Err(1);
    }
    Ok(())
}

/// Print every process whose cwd, root or open fd resolves to a path under the
/// target. `fuser -m` cannot do this: a bind mount shares the source's
/// `st_dev`, so fuser matches the whole filesystem.
fn scan_holders(target: &Path, out: &mut impl Write) -> io::Result<()> {
    let mut processes: Vec<(u32, PathBuf)> = fs::read_dir("/proc")?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .map(|pid| (pid, entry.path()))
        })
        .collect();
    processes.sort_by_key(|(pid, _)| *pid);

    for (pid, proc_dir) in processes {
        let cmdline = process_cmdline(&proc_dir);
        for kind in ["cwd", "root"] {
            if let Ok(link) = fs::read_link(proc_dir.join(kind)) {
                if link.starts_with(target) {
                    writeln!(out, "  pid {pid:<8} {kind:<4} {cmdline}")?;
                }
            }
        }

        let Ok(entries) = fs::read_dir(proc_dir.join("fd")) else {
            continue;
        };
        let mut descriptors: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_str().is_some())
            .collect();
        descriptors.sort_by_key(|entry| entry.file_name());
        for descriptor in descriptors {
            if let Ok(link) = fs::read_link(descriptor.path()) {
                if link.starts_with(target) {
                    writeln!(
                        out,
                        "  pid {pid:<8} fd{}  {cmdline}",
                        descriptor.file_name().to_string_lossy()
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn process_cmdline(proc_dir: &Path) -> String {
    let Ok(bytes) = fs::read(proc_dir.join("cmdline")) else {
        return "?".to_owned();
    };
    if bytes.is_empty() {
        return "?".to_owned();
    }
    String::from_utf8_lossy(&bytes).replace('\0', " ")
}

// ---------------------------------------------------------------------------
// Capability bridge
// ---------------------------------------------------------------------------

fn bridges_root(projects_root: &Path) -> PathBuf {
    projects_root.join(".bridges")
}

fn bridges_dir(projects_root: &Path) -> PathBuf {
    bridges_root(projects_root).join(rustix::process::geteuid().as_raw().to_string())
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_expected_dir(path: &Path, uid: u32, gid: u32) -> bool {
    fs::metadata(path)
        .map(|metadata| {
            metadata.is_dir()
                && metadata.uid() == uid
                && metadata.gid() == gid
                && metadata.permissions().mode() & 0o7777 == 0o750
        })
        .unwrap_or(false)
}

fn ensure_bridges(projects_root: &Path, agent_gid: u32) -> bool {
    let root = bridges_root(projects_root);
    let user = bridges_dir(projects_root);
    let me = rustix::process::geteuid().as_raw();

    if is_symlink(&root) || is_symlink(&user) {
        eprintln!(
            "skybox: {} must not be a symlink — refusing",
            root.display()
        );
        return false;
    }

    if !is_expected_dir(&root, 0, agent_gid) && !install_dir(&root, "root", agent_gid) {
        return false;
    }
    if !is_expected_dir(&user, me, agent_gid) && !install_dir(&user, &me.to_string(), agent_gid) {
        return false;
    }
    true
}

fn install_dir(path: &Path, owner: &str, group: u32) -> bool {
    let mut command = Command::new("sudo");
    command
        .args(["install", "-d", "-m", "0750", "-o"])
        .arg(owner)
        .args(["-g", &group.to_string()])
        .arg(path);
    match command.status() {
        Ok(status) => status.success(),
        Err(error) => {
            eprintln!("skybox: could not run sudo: {error}");
            false
        }
    }
}

fn origin_record(source: &str, remote: &str) -> String {
    format!(
        "{{\"source\":{},\"remote\":{}}}\n",
        serde_json::Value::String(source.to_owned()),
        serde_json::Value::String(remote.to_owned())
    )
}

/// Snapshot `remote.origin.url` while *we* read it. `.git/config` lives inside
/// the export and is therefore agent-writable; the bridge trusts this record
/// instead. The record lives in the human-owned `.bridges/<uid>/origins`.
fn record_origin(bridges: &Path, target: &Path, src: &Path) -> bool {
    let origins = bridges.join("origins");
    if is_symlink(bridges) || is_symlink(&origins) {
        return false;
    }
    let Some(key) = target.file_name() else {
        return false;
    };
    let Some(source) = src.to_str() else {
        return false;
    };

    if fs::create_dir_all(&origins).is_err() {
        return false;
    }
    if fs::set_permissions(&origins, fs::Permissions::from_mode(0o700)).is_err() {
        return false;
    }

    let remote = git_remote(src);
    let record = origins.join(key);
    let Some(remote) = remote else {
        return match fs::remove_file(&record) {
            Ok(()) => true,
            Err(error) => error.kind() == ErrorKind::NotFound,
        };
    };

    let contents = origin_record(source, &remote);

    let mut temporary_name = key.to_os_string();
    temporary_name.push(".tmp");
    let temporary = origins.join(temporary_name);
    let write = || -> io::Result<()> {
        // `mode(0o600)` is the `umask 077` equivalent for the temporary file;
        // the rename publishes it at the same mode.
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()
    };
    if write().is_err() {
        let _ = fs::remove_file(&temporary);
        return false;
    }
    if fs::rename(&temporary, &record).is_err() {
        let _ = fs::remove_file(&temporary);
        return false;
    }
    true
}

fn git_remote(src: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(src)
        .args(["config", "--get", "remote.origin.url"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let remote = String::from_utf8_lossy(&output.stdout)
        .trim_end_matches('\n')
        .to_owned();
    if remote.is_empty() {
        None
    } else {
        Some(remote)
    }
}

fn start_bridge(
    bridges: &Path,
    projects_root: &Path,
    agent_uid: u32,
    agent_gid: u32,
    state_dir: Option<&Path>,
) {
    let bridge = std::env::var_os("SKYBOX_BRIDGE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_BRIDGE));
    if !is_executable(&bridge) {
        eprintln!(
            "skybox: {} not found — capabilities disabled",
            bridge.display()
        );
        return;
    }

    let Some(setsid) = find_in_path("setsid") else {
        eprintln!("skybox: setsid not found — capabilities disabled");
        return;
    };

    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(bridges.join("bridge.log"));
    let Ok(log) = log else {
        return;
    };
    let Ok(log_error) = log.try_clone() else {
        return;
    };

    let pid = std::process::id();
    let socket = bridges.join(format!("bridge-{pid}.sock"));
    let mut command = Command::new(setsid);
    command
        .arg("--fork")
        .arg(&bridge)
        .arg("--socket")
        .arg(&socket)
        .arg("--allow-uid")
        .arg(agent_uid.to_string())
        .arg("--allow-gid")
        .arg(agent_gid.to_string())
        .arg("--projects-root")
        .arg(projects_root);
    if let Some(state_dir) = state_dir {
        command.arg("--state-dir").arg(state_dir);
    }
    command
        .arg("--parent-pid")
        .arg(pid.to_string())
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_error));

    // `setsid --fork` exits as soon as the bridge is reparented; reap it so it
    // does not linger as a zombie after we exec opencode. A failure here only
    // disables capabilities, like the shell's backgrounded subshell.
    let _ = command.status();
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let cwd = std::env::current_dir().ok();
    std::env::split_paths(&path)
        .map(|dir| {
            if dir.is_absolute() {
                dir
            } else {
                cwd.as_ref()
                    .map(|cwd| cwd.join(&dir))
                    .unwrap_or_else(|| dir.clone())
            }
        })
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

// ---------------------------------------------------------------------------
// Health check and exec
// ---------------------------------------------------------------------------

/// `curl` stays the health check for parity with the shipped script: it is a
/// loopback call, and it is not an HTTP client dependency.
fn health_check(url: &str, password: &str) -> Result<(), i32> {
    let code = Command::new("curl")
        .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-u"])
        .arg(format!("opencode:{password}"))
        .arg(format!("{url}/api/info"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();

    if code == "200" {
        Ok(())
    } else {
        eprintln!(
            "skybox: agent server is not responding — start it with: sudo systemctl start opencode-agent"
        );
        Err(1)
    }
}

/// Run the human TUI as a child and stay alive as the terminal's foreground
/// process-group leader.
///
/// OpenCode `chdir()`s into the agent-side mount. Terminal clients such as
/// Alacritty open a new window in the cwd of the foreground process group's
/// leader (`/proc/<pgid>/cwd`), so `exec` would make Ctrl+Shift+N open the
/// read-only export. Keeping this process alive — its cwd is the human's
/// directory, because it never changes directory — leaves the terminal tracking
/// the original workdir while the TUI still operates on the mount.
fn run_opencode(url: &str, target: &Path, password: &str) -> Result<(), i32> {
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();

    let mut child = match Command::new("opencode")
        .arg("--server")
        .arg(url)
        .arg(target)
        .env("OPENCODE_SERVER_PASSWORD", password)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("skybox: could not run opencode: {error}");
            return Err(if error.kind() == ErrorKind::NotFound {
                127
            } else {
                1
            });
        }
    };

    // Install the handlers only after the spawn, so the child inherited the
    // default dispositions. The TUI keeps the terminal in raw mode, where a
    // Ctrl+C is input rather than a signal; this covers the cooked-mode edges
    // so an interrupt cannot reap the parent and orphan the TUI.
    ignore_terminal_interrupts();

    match child.wait() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(exit_code(status)),
        Err(error) => {
            eprintln!("skybox: could not wait for opencode: {error}");
            Err(1)
        }
    }
}

fn ignore_terminal_interrupts() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    // `flag::register` is the safe wrapper: it installs a handler that only
    // stores into the flag. The flag itself is never read; installing the
    // handler is what keeps the signal from terminating this process.
    let _ = signal_hook::flag::register(
        signal_hook::consts::SIGINT,
        Arc::new(AtomicBool::new(false)),
    );
    let _ = signal_hook::flag::register(
        signal_hook::consts::SIGQUIT,
        Arc::new(AtomicBool::new(false)),
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct FakeMounts {
        mountpoints: Vec<PathBuf>,
        sources: HashMap<PathBuf, PathBuf>,
        unreadable: bool,
    }

    impl MountProbe for FakeMounts {
        fn is_mountpoint(&self, path: &Path) -> bool {
            !self.unreadable && self.mountpoints.iter().any(|mount| mount == path)
        }

        fn mounted_from(&self, target: &Path, src: &Path) -> bool {
            self.is_mountpoint(target) && self.sources.get(target) == Some(&src.to_path_buf())
        }

        fn mountpoints(&self) -> Vec<PathBuf> {
            if self.unreadable {
                Vec::new()
            } else {
                self.mountpoints.clone()
            }
        }
    }

    #[test]
    fn flags_are_consumed_in_any_order_at_the_front() {
        let mut args = vec![
            OsString::from("--bridge"),
            OsString::from("--help"),
            OsString::from("--model"),
            OsString::from("x"),
        ];
        assert_eq!(
            parse_flags(&mut args),
            Flags {
                bridge: true,
                help: true,
                version: false,
            }
        );
        assert_eq!(args, vec![OsString::from("--model"), OsString::from("x")]);
    }

    #[test]
    fn no_flags_means_no_bridge() {
        let mut args: Vec<OsString> = Vec::new();
        assert_eq!(parse_flags(&mut args), Flags::default());
    }

    #[test]
    fn a_flag_after_a_positional_is_left_for_the_caller_to_reject() {
        let mut args = vec![
            OsString::from("--model"),
            OsString::from("x"),
            OsString::from("--bridge"),
        ];
        assert_eq!(parse_flags(&mut args), Flags::default());
        assert_eq!(args.len(), 3);
    }

    #[test]
    fn help_is_skybox_help_not_opencode_help() {
        for flag in ["--help", "-h"] {
            let mut args = vec![OsString::from(flag)];
            assert!(parse_flags(&mut args).help);
            assert!(args.is_empty());
        }
    }

    #[test]
    fn version_is_skybox_version_not_opencode_version() {
        for flag in ["--version", "-V"] {
            let mut args = vec![OsString::from(flag)];
            assert!(parse_flags(&mut args).version);
            assert!(args.is_empty());
        }
    }

    #[test]
    fn vm_is_reserved_as_the_first_argument() {
        assert!(is_vm_command(&[OsString::from("vm")]));
        assert!(is_vm_command(&[OsString::from("vm"), OsString::from("up")]));
        assert!(!is_vm_command(&[]));
        assert!(!is_vm_command(&[
            OsString::from("--bridge"),
            OsString::from("vm")
        ]));
        assert!(!is_vm_command(&[OsString::from("vim")]));
    }

    #[test]
    fn opencode_is_reserved_as_the_first_argument() {
        assert!(is_opencode_command(&[OsString::from("opencode")]));
        assert!(is_opencode_command(&[
            OsString::from("opencode"),
            OsString::from("mcp"),
        ]));
        assert!(!is_opencode_command(&[]));
        assert!(!is_opencode_command(&[
            OsString::from("--bridge"),
            OsString::from("opencode"),
        ]));
        assert!(!is_opencode_command(&[OsString::from("opencode-foo")]));
    }

    #[test]
    fn opencode_invocation_is_explicitly_agent_side() {
        let command = opencode_invocation(
            Path::new("/var/lib/opencode-agent/home"),
            &[OsString::from("mcp"), OsString::from("list")],
        );
        assert_eq!(command.get_program(), "sudo");
        assert_eq!(
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            [
                "-u",
                "opencode-agent",
                "-H",
                "--",
                "opencode",
                "mcp",
                "list"
            ]
        );
        assert_eq!(
            command.get_current_dir(),
            Some(Path::new("/var/lib/opencode-agent/home"))
        );

        let empty = opencode_invocation(Path::new("/home/agent"), &[]);
        assert_eq!(
            empty
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            ["-u", "opencode-agent", "-H", "--", "opencode", "--help"]
        );
    }

    #[test]
    fn list_and_unmount_are_reserved_as_the_first_argument() {
        assert!(is_list_command(&[OsString::from("list")]));
        assert!(is_unmount_command(&[OsString::from("unmount")]));
        assert!(is_unmount_command(&[
            OsString::from("unmount"),
            OsString::from("rust"),
        ]));
        assert!(!is_list_command(&[
            OsString::from("--bridge"),
            OsString::from("list"),
        ]));
        assert!(!is_unmount_command(&[OsString::from("unmounting")]));
    }

    #[test]
    fn allow_pr_is_a_subcommand_not_a_flag() {
        assert!(is_allow_pr_command(&[OsString::from("allow-pr")]));
        assert!(is_allow_pr_command(&[
            OsString::from("allow-pr"),
            OsString::from("7"),
        ]));
        assert!(!is_allow_pr_command(&[
            OsString::from("--bridge"),
            OsString::from("allow-pr"),
        ]));
        assert!(!is_allow_pr_command(&[OsString::from("allow-prs")]));
    }

    #[test]
    fn grant_export_names_stay_one_path_component() {
        assert!(valid_export_name("rust"));
        assert!(valid_export_name("rust-0123abcd"));
        assert!(!valid_export_name(""));
        assert!(!valid_export_name("."));
        assert!(!valid_export_name(".."));
        assert!(!valid_export_name("a/b"));
    }

    #[test]
    fn unmount_by_name_uses_the_live_coding_root_entry() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("coding");
        let target = root.join("rust");
        fs::create_dir_all(&target).unwrap();
        let mounts = FakeMounts {
            mountpoints: vec![target.clone()],
            ..FakeMounts::default()
        };
        assert_eq!(
            resolve_unmount_target(&root, OsStr::new("rust"), &mounts),
            Some(target)
        );
    }

    #[test]
    fn unmount_by_host_path_resolves_the_collision_target() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("coding");
        let src = temp.path().join("home/rust");
        fs::create_dir_all(&src).unwrap();
        let src = fs::canonicalize(&src).unwrap();
        let target = root.join("rust");
        let hashed = root.join(format!("rust-{}", short_hash(&src)));
        let mounts = FakeMounts {
            mountpoints: vec![target.clone(), hashed.clone()],
            sources: HashMap::from([
                (target, PathBuf::from("/somewhere/else")),
                (hashed.clone(), src.clone()),
            ]),
            unreadable: false,
        };
        assert_eq!(
            resolve_unmount_target(&root, src.as_os_str(), &mounts),
            Some(hashed)
        );
    }

    #[test]
    fn unmount_finds_a_hashed_target_after_the_clean_name_is_freed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("coding");
        let src = temp.path().join("home/rust");
        fs::create_dir_all(&src).unwrap();
        let src = fs::canonicalize(&src).unwrap();
        let hashed = root.join(format!("rust-{}", short_hash(&src)));
        let mounts = FakeMounts {
            mountpoints: vec![hashed.clone()],
            sources: HashMap::from([(hashed.clone(), src.clone())]),
            unreadable: false,
        };
        assert_eq!(
            resolve_unmount_target(&root, src.as_os_str(), &mounts),
            Some(hashed)
        );
    }

    #[test]
    fn unmount_by_agent_path_uses_the_containing_export() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("coding");
        let target = root.join("rust");
        let sub = target.join("src");
        fs::create_dir_all(&sub).unwrap();
        let mounts = FakeMounts {
            mountpoints: vec![target.clone()],
            ..FakeMounts::default()
        };
        assert_eq!(
            resolve_unmount_target(&root, sub.as_os_str(), &mounts),
            Some(target)
        );
    }

    #[test]
    fn vm_binary_defaults_to_the_packaged_path() {
        assert_eq!(vm_binary_from(None), PathBuf::from("/usr/bin/skybox-vm"));
        assert_eq!(
            vm_binary_from(Some(OsString::from("/tmp/dev-vm"))),
            PathBuf::from("/tmp/dev-vm")
        );
    }

    #[test]
    fn target_name_is_the_basename_for_ordinary_projects() {
        assert_eq!(
            target_name(Path::new("/home/me/project")),
            OsString::from("project")
        );
    }

    #[test]
    fn reserved_names_get_a_deterministic_hash_suffix() {
        for name in ["worktrees", ".bridges"] {
            let src = PathBuf::from(format!("/home/me/{name}"));
            let expected = OsString::from(format!("{name}-{}", short_hash(&src)));
            assert_eq!(target_name(&src), expected);
            assert_eq!(target_name(&src), expected);
            assert_eq!(short_hash(&src).len(), 8);
        }
    }

    #[test]
    fn short_hash_is_sha256_of_the_realpath() {
        assert_eq!(short_hash(Path::new("/home/me/rust")), "328892c7");
        assert_ne!(
            short_hash(Path::new("/home/me/rust")),
            short_hash(Path::new("/home/me/other"))
        );
    }

    #[test]
    fn unmounted_target_is_the_clean_name() {
        let mounts = FakeMounts::default();
        let choice = resolve_target(Path::new("/coding"), Path::new("/home/me/rust"), &mounts);
        assert_eq!(choice.target, PathBuf::from("/coding/rust"));
        assert!(!choice.mounted);
    }

    #[test]
    fn target_mounted_from_this_source_is_reused() {
        let src = PathBuf::from("/home/me/rust");
        let target = PathBuf::from("/coding/rust");
        let mounts = FakeMounts {
            mountpoints: vec![target.clone()],
            sources: HashMap::from([(target.clone(), src.clone())]),
            unreadable: false,
        };
        let choice = resolve_target(Path::new("/coding"), &src, &mounts);
        assert_eq!(choice.target, target);
        assert!(choice.mounted);
    }

    #[test]
    fn collision_switches_to_the_hashed_target() {
        let src = PathBuf::from("/home/me/rust");
        let clean = PathBuf::from("/coding/rust");
        let hashed = PathBuf::from(format!("/coding/rust-{}", short_hash(&src)));
        let mounts = FakeMounts {
            mountpoints: vec![clean.clone()],
            sources: HashMap::from([(clean, PathBuf::from("/home/other/rust"))]),
            unreadable: false,
        };
        let choice = resolve_target(Path::new("/coding"), &src, &mounts);
        assert_eq!(choice.target, hashed);
        assert!(!choice.mounted);
    }

    #[test]
    fn collision_reuses_a_hashed_target_for_this_source() {
        let src = PathBuf::from("/home/me/rust");
        let clean = PathBuf::from("/coding/rust");
        let hashed = PathBuf::from(format!("/coding/rust-{}", short_hash(&src)));
        let mounts = FakeMounts {
            mountpoints: vec![clean.clone(), hashed.clone()],
            sources: HashMap::from([
                (clean, PathBuf::from("/home/other/rust")),
                (hashed.clone(), src.clone()),
            ]),
            unreadable: false,
        };
        let choice = resolve_target(Path::new("/coding"), &src, &mounts);
        assert_eq!(choice.target, hashed);
        assert!(choice.mounted);
    }

    #[test]
    fn reserved_names_still_avoid_a_live_collision() {
        let src = PathBuf::from("/home/me/worktrees");
        let base = format!("worktrees-{}", short_hash(&src));
        let clean = PathBuf::from(format!("/coding/{base}"));
        let hashed = PathBuf::from(format!("/coding/{base}-{}", short_hash(&src)));
        let mounts = FakeMounts {
            mountpoints: vec![clean.clone()],
            sources: HashMap::from([(clean, PathBuf::from("/somewhere/else"))]),
            unreadable: false,
        };
        let choice = resolve_target(Path::new("/coding"), &src, &mounts);
        assert_eq!(choice.target, hashed);
        assert!(!choice.mounted);
    }

    #[test]
    fn target_path_keeps_a_rooted_basename_inside_the_root() {
        assert_eq!(
            target_path(Path::new("/coding"), OsStr::new("project")),
            PathBuf::from("/coding/project")
        );
        assert_eq!(
            target_path(Path::new("/coding"), OsStr::new("/")),
            PathBuf::from("/coding")
        );
    }

    #[test]
    fn idmap_uses_b_only_when_both_ids_match() {
        assert_eq!(idmap(1000, 1000, 1000, 1000), "b:1000:1000:1");
        assert_eq!(idmap(1000, 1000, 1001, 1000), "u:1000:1001:1 g:1000:1000:1");
        assert_eq!(idmap(1000, 1000, 1000, 1002), "u:1000:1000:1 g:1000:1002:1");
        assert_eq!(idmap(0, 0, 1001, 1002), "u:0:1001:1 g:0:1002:1");
    }

    #[test]
    fn sidecar_needs_all_three_string_fields() {
        let parsed = parse_sidecar(
            r#"{"url":"http://127.0.0.1:4096","password":"secret","projects_root":"/var/lib/opencode-agent/coding"}"#,
        )
        .unwrap();
        assert_eq!(parsed.url, "http://127.0.0.1:4096");
        assert_eq!(parsed.password, "secret");
        assert_eq!(
            parsed.projects_root,
            PathBuf::from("/var/lib/opencode-agent/coding")
        );

        assert!(parse_sidecar("not json").is_err());
        assert!(parse_sidecar("[]").is_err());
        assert!(parse_sidecar(r#"{"url":"u","password":"p"}"#).is_err());
        assert!(parse_sidecar(r#"{"url":null,"password":"p","projects_root":"/c"}"#).is_err());
    }

    #[test]
    fn origin_record_is_json_with_escaped_fields() {
        let record = origin_record(r#"/home/me/"quoted""#, "git@github.com:me/repo.git");
        let parsed: serde_json::Value = serde_json::from_str(&record).unwrap();
        assert_eq!(parsed["source"], r#"/home/me/"quoted""#);
        assert_eq!(parsed["remote"], "git@github.com:me/repo.git");
        assert!(record.ends_with('\n'));
    }

    #[test]
    fn mountinfo_decodes_escaped_paths_without_prefix_matches() {
        let data = concat!(
            "36 35 98:0 /mnt1 /var/lib/opencode-agent/coding/rust rw,noatime - ext3 /dev/root rw\n",
            "37 35 98:0 / /var/lib/opencode-agent/coding/with\\040space rw - ext4 /dev/sda rw\n"
        );
        assert!(mountinfo_contains(
            data,
            Path::new("/var/lib/opencode-agent/coding/rust")
        ));
        assert!(mountinfo_contains(
            data,
            Path::new("/var/lib/opencode-agent/coding/with space")
        ));
        assert!(!mountinfo_contains(
            data,
            Path::new("/var/lib/opencode-agent/coding/rust-extra")
        ));
    }

    #[test]
    fn passwd_uid_is_parsed_by_name() {
        let passwd =
            "root:x:0:0::/root:/bin/sh\nopencode-agent:x:953:952::/home/opencode-agent:/bin/sh\n";
        assert_eq!(find_passwd_uid(passwd, "opencode-agent"), Some(953));
        assert_eq!(find_passwd_uid(passwd, "missing"), None);
    }

    #[test]
    fn passwd_home_is_parsed_by_name() {
        let passwd = "root:x:0:0:root:/root:/bin/sh\n\
                      opencode-agent:x:953:952::/var/lib/opencode-agent/home:/usr/bin/nologin\n";
        assert_eq!(
            find_passwd_home(passwd, "opencode-agent").as_deref(),
            Some("/var/lib/opencode-agent/home")
        );
        assert_eq!(find_passwd_home(passwd, "missing"), None);
    }

    #[test]
    fn holder_scan_matches_the_target_component_wise() {
        assert!(Path::new("/coding/rust").starts_with(Path::new("/coding/rust")));
        assert!(Path::new("/coding/rust/src").starts_with(Path::new("/coding/rust")));
        assert!(!Path::new("/coding/rust-extra").starts_with(Path::new("/coding/rust")));
    }

    #[test]
    fn a_missing_binary_is_not_executable() {
        assert!(!is_executable(Path::new("/definitely/not/a/real/binary")));
    }
}
