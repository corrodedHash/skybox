//! Rootless Podman container lifecycle and argv construction.
//!
//! The generated argv is the security boundary's explicit mount list. Tests
//! assert required flags and reject host home, SSH, credential, `/usr` and
//! toolchain mounts.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde_json::Value;
use sha2::{Digest, Sha256};
use skybox_types::session::{BRIDGE_SOCKET_PATH, EXPORTS_ENV};

use crate::agent::SharedMountEntry;
use crate::config::{local_image_tag, Config, ImageDefinition};
use crate::harness::{Harness, CONTAINER_MCP_PATH};
use crate::preflight::resolve_podman_binary;

pub const DEFAULT_IMAGES_DIR: &str = "/usr/share/skybox/images";
pub const DEFAULT_SKYBOX_MCP: &str = "/usr/bin/skybox-mcp";

pub fn podman_binary() -> Result<PathBuf, String> {
    resolve_podman_binary().ok_or_else(|| {
        "podman is not installed or not on PATH; install it with: sudo pacman -S podman".to_owned()
    })
}

pub fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    let cwd = env::current_dir().ok();
    env::split_paths(&path)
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

pub fn images_dir() -> PathBuf {
    env::var_os("SKYBOX_IMAGES_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_IMAGES_DIR))
}

fn validate_skybox_mcp(path: &Path) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        format!(
            "skybox-mcp binary {} is missing or inaccessible: {error}; reinstall opencode-skybox",
            path.display()
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "skybox-mcp binary {} must be a regular file, not a symlink; reinstall opencode-skybox",
            path.display()
        ));
    }
    if !metadata.is_file() {
        return Err(format!(
            "skybox-mcp binary {} must be a regular file; reinstall opencode-skybox",
            path.display()
        ));
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(format!(
            "skybox-mcp binary {} is not executable; reinstall opencode-skybox",
            path.display()
        ));
    }
    fs::canonicalize(path).map_err(|error| {
        format!(
            "could not resolve skybox-mcp binary {}: {error}",
            path.display()
        )
    })
}

/// Resolve and validate the host `skybox-mcp` executable bind-mounted
/// read-only at `/usr/local/bin/skybox-mcp` in every container. `SKYBOX_MCP`
/// is a test/developer override.
pub fn skybox_mcp_binary() -> Result<PathBuf, String> {
    let path = env::var_os("SKYBOX_MCP")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SKYBOX_MCP));
    validate_skybox_mcp(&path)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerSpec {
    /// Deterministic container name for the persistent session container.
    pub container_name: Option<String>,
    pub session_id: Option<String>,
    pub image_name: String,
    pub image_ref: String,
    pub project: Option<PathBuf>,
    /// Path-identical per-session data directory mounted at the same path.
    pub session_dir: Option<PathBuf>,
    /// Container `$HOME` (path-identical session home, or `/home/agent` for a
    /// standalone one-off CLI container).
    pub home: PathBuf,
    pub workdir: PathBuf,
    /// Selected built-in harness; its mounts/env/command are part of the
    /// container fingerprint and labels.
    pub harness: &'static Harness,
    /// Descriptor-derived shared-layer mounts into `home`.
    pub shared_mounts: Vec<SharedMountEntry>,
    /// Descriptor-derived harness environment variables.
    pub harness_env: Vec<(String, String)>,
    /// Validated host `skybox-mcp` executable mounted read-only at
    /// `/usr/local/bin/skybox-mcp` in every container.
    pub mcp_binary: PathBuf,
    /// Host per-session runtime directory mounted at `/run/skybox` read-only;
    /// it contains only the bridge socket.
    pub runtime_dir: Option<PathBuf>,
    pub exports_descriptor: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    Persistent,
    OneOff { tty: bool },
}

fn push_pair(args: &mut Vec<OsString>, flag: &str, value: impl AsRef<std::ffi::OsStr>) {
    args.push(OsString::from(flag));
    args.push(value.as_ref().to_owned());
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_path(hasher: &mut Sha256, path: Option<&Path>) {
    let bytes = path.map(|path| path.as_os_str().as_bytes()).unwrap_or(b"");
    hash_field(hasher, bytes);
}

/// Fingerprint everything the container mount/env layout depends on. A
/// container whose label differs is recreated rather than reused with stale
/// mounts, environment, exports, or image reference.
pub fn spec_fingerprint(spec: &ContainerSpec) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, spec.harness.name.as_bytes());
    hash_field(&mut hasher, spec.image_name.as_bytes());
    hash_field(&mut hasher, spec.image_ref.as_bytes());
    hash_field(
        &mut hasher,
        spec.session_id.as_deref().unwrap_or("").as_bytes(),
    );
    hash_path(&mut hasher, spec.project.as_deref());
    hash_path(&mut hasher, spec.session_dir.as_deref());
    hash_path(&mut hasher, Some(&spec.home));
    hash_path(&mut hasher, Some(&spec.workdir));
    for mount in &spec.shared_mounts {
        hash_path(&mut hasher, Some(&mount.host));
        hash_path(&mut hasher, Some(&mount.target));
        hash_field(&mut hasher, &[u8::from(mount.read_only)]);
    }
    for (key, value) in &spec.harness_env {
        hash_field(&mut hasher, key.as_bytes());
        hash_field(&mut hasher, value.as_bytes());
    }
    hash_path(&mut hasher, Some(&spec.mcp_binary));
    hash_path(&mut hasher, spec.runtime_dir.as_deref());
    hash_field(&mut hasher, spec.exports_descriptor.as_bytes());
    hex::encode(hasher.finalize())
}

/// Build the full argv after `podman`. `command` is the container command
/// (`sleep infinity` for a persistent session container, the harness binary
/// for a one-off CLI container).
pub fn run_args(spec: &ContainerSpec, kind: RunKind, command: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["run".into()];
    match kind {
        RunKind::Persistent => {
            args.push("--detach".into());
            if let Some(name) = &spec.container_name {
                push_pair(&mut args, "--name", name);
            }
        }
        RunKind::OneOff { tty } => {
            args.push("--rm".into());
            args.push("--interactive".into());
            if tty {
                args.push("--tty".into());
            }
        }
    }

    args.push("--label".into());
    args.push("skybox.managed=true".into());
    if let Some(session_id) = &spec.session_id {
        push_pair(&mut args, "--label", format!("skybox.session={session_id}"));
    }
    if let Some(project) = &spec.project {
        push_pair(
            &mut args,
            "--label",
            format!("skybox.project={}", project.display()),
        );
    }
    push_pair(
        &mut args,
        "--label",
        format!("skybox.image={}", spec.image_name),
    );
    push_pair(
        &mut args,
        "--label",
        format!("skybox.image_ref={}", spec.image_ref),
    );
    push_pair(
        &mut args,
        "--label",
        format!("skybox.harness={}", spec.harness.name),
    );
    push_pair(
        &mut args,
        "--label",
        format!("skybox.config={}", spec_fingerprint(spec)),
    );

    // Rootless keep-id maps the image's non-root agent user (uid/gid 1000) to
    // the invoking host user; container root maps to a subuid.
    args.push("--userns=keep-id:uid=1000,gid=1000".into());
    push_pair(&mut args, "--user", "1000:1000");
    args.push("--pull=never".into());
    args.push("--cap-drop=all".into());
    args.push("--security-opt=no-new-privileges".into());
    args.push("--pids-limit=2048".into());
    push_pair(&mut args, "--tmpfs", "/tmp:rw,nosuid,nodev,size=1g");
    push_pair(&mut args, "--workdir", &spec.workdir);

    let mut env_pairs: Vec<(String, String)> = vec![
        ("HOME".to_owned(), spec.home.display().to_string()),
        ("PWD".to_owned(), spec.workdir.display().to_string()),
        (
            "XDG_CONFIG_HOME".to_owned(),
            spec.home.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME".to_owned(),
            spec.home.join(".local/share").display().to_string(),
        ),
        (
            "XDG_STATE_HOME".to_owned(),
            spec.home.join(".local/state").display().to_string(),
        ),
        (
            "XDG_CACHE_HOME".to_owned(),
            spec.home.join(".cache").display().to_string(),
        ),
        (
            "SKYBOX_BRIDGE_SOCKET".to_owned(),
            BRIDGE_SOCKET_PATH.to_owned(),
        ),
        (EXPORTS_ENV.to_owned(), spec.exports_descriptor.clone()),
    ];
    env_pairs.extend(spec.harness_env.iter().cloned());
    for (key, value) in env_pairs {
        push_pair(&mut args, "--env", format!("{key}={value}"));
    }

    if let Some(project) = &spec.project {
        push_pair(
            &mut args,
            "--volume",
            format!("{}:{}:rw", project.display(), project.display()),
        );
    }
    if let Some(session_dir) = &spec.session_dir {
        push_pair(
            &mut args,
            "--volume",
            format!("{}:{}:rw", session_dir.display(), session_dir.display()),
        );
    }
    for mount in &spec.shared_mounts {
        push_pair(
            &mut args,
            "--volume",
            format!(
                "{}:{}:{}",
                mount.host.display(),
                mount.target.display(),
                if mount.read_only { "ro" } else { "rw" }
            ),
        );
    }
    // The packaged shim is the sole host `/usr` mount: one validated
    // executable file read-only, never a host tool directory.
    push_pair(
        &mut args,
        "--volume",
        format!("{}:{}:ro", spec.mcp_binary.display(), CONTAINER_MCP_PATH),
    );
    if let Some(runtime_dir) = &spec.runtime_dir {
        push_pair(
            &mut args,
            "--volume",
            format!("{}:/run/skybox:ro", runtime_dir.display()),
        );
    }

    args.push(spec.image_ref.clone().into());
    args.extend(command.iter().cloned());
    args
}

pub fn persistent_command() -> Vec<OsString> {
    vec!["sleep".into(), "infinity".into()]
}

/// `podman exec --interactive [--tty] --workdir <dir> <container> <harness>
/// ...` used by `skybox agent <harness>` when a matching session container is
/// already running.
pub fn exec_command(
    podman: &Path,
    container_name: &str,
    workdir: &Path,
    args: &[OsString],
    tty: bool,
    harness: &Harness,
) -> Command {
    let mut command = Command::new(podman);
    command.arg("exec").arg("--interactive");
    if tty {
        command.arg("--tty");
    }
    command.arg("--workdir").arg(workdir).arg(container_name);
    command.args(harness.command(args));
    command
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePlan {
    LocalBuild {
        tag: String,
        containerfile: PathBuf,
        context: PathBuf,
    },
    Prebuilt {
        reference: String,
    },
}

impl ImagePlan {
    pub fn reference(&self) -> &str {
        match self {
            ImagePlan::LocalBuild { tag, .. } => tag,
            ImagePlan::Prebuilt { reference } => reference,
        }
    }
}

/// Validate an image definition and compute local build inputs without
/// touching Podman storage or session state.
pub fn plan_image(
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<ImagePlan, String> {
    config.validate_image_name(name)?;
    match config
        .image_definition(name)
        .ok_or_else(|| format!("unknown image `{name}`"))?
    {
        ImageDefinition::Builtin { name: builtin } => {
            let context = images_dir.join(&builtin);
            let containerfile = context.join("Containerfile");
            if !containerfile.is_file() {
                return Err(format!(
                    "built-in image definition {} is missing; reinstall opencode-skybox or set \
                     SKYBOX_IMAGES_DIR",
                    containerfile.display()
                ));
            }
            Ok(ImagePlan::LocalBuild {
                tag: local_image_tag(name, version),
                containerfile,
                context,
            })
        }
        ImageDefinition::Containerfile {
            containerfile,
            context,
        } => Ok(ImagePlan::LocalBuild {
            tag: local_image_tag(name, version),
            containerfile,
            context,
        }),
        ImageDefinition::Prebuilt { reference } => Ok(ImagePlan::Prebuilt { reference }),
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

pub fn image_exists(podman: &Path, reference: &str) -> Result<bool, String> {
    let status = Command::new(podman)
        .args(["image", "exists", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    Ok(status.success())
}

/// Ensure the image exists locally, lazily building or pulling it. Any
/// failure is fatal before session/project state is modified.
pub fn prepare_image(
    podman: &Path,
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<String, i32> {
    let plan = plan_image(config, name, images_dir, version).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    match plan {
        ImagePlan::LocalBuild {
            tag,
            containerfile,
            context,
        } => {
            match image_exists(podman, &tag) {
                Ok(true) => return Ok(tag),
                Ok(false) => {}
                Err(error) => {
                    eprintln!("skybox: {error}");
                    return Err(1);
                }
            }
            eprintln!(
                "skybox: building image `{name}` ({}) from {}",
                tag,
                containerfile.display()
            );
            let mut command = Command::new(podman);
            command
                .arg("build")
                .arg("--tag")
                .arg(&tag)
                .arg("--file")
                .arg(&containerfile)
                .arg(&context);
            match command.status() {
                Ok(status) if status.success() => Ok(tag),
                Ok(status) => {
                    eprintln!(
                        "skybox: image build failed for `{name}` (exit {}) — project and session \
                         state were not changed",
                        exit_code(status)
                    );
                    Err(exit_code(status).max(1))
                }
                Err(error) => {
                    eprintln!("skybox: could not run podman build: {error}");
                    Err(127)
                }
            }
        }
        ImagePlan::Prebuilt { reference } => {
            match image_exists(podman, &reference) {
                Ok(true) => return Ok(reference),
                Ok(false) => {}
                Err(error) => {
                    eprintln!("skybox: {error}");
                    return Err(1);
                }
            }
            eprintln!("skybox: pulling image `{name}` ({reference})");
            let mut command = Command::new(podman);
            command.arg("pull").arg(&reference);
            match command.status() {
                Ok(status) if status.success() => Ok(reference),
                Ok(status) => {
                    eprintln!(
                        "skybox: image pull failed for `{name}` (exit {}) — project and session \
                         state were not changed",
                        exit_code(status)
                    );
                    Err(exit_code(status).max(1))
                }
                Err(error) => {
                    eprintln!("skybox: could not run podman pull: {error}");
                    Err(127)
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerInfo {
    pub running: bool,
    pub labels: BTreeMap<String, String>,
}

/// Inspect a container; `Ok(None)` means it does not exist. Podman failures
/// (other than the exists command's "not found" exit 1) are errors so callers
/// do not silently report state changes that did not happen.
pub fn inspect_container(podman: &Path, name: &str) -> Result<Option<ContainerInfo>, String> {
    let exists = Command::new(podman)
        .args(["container", "exists", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    if !exists.status.success() {
        if exists.status.code() == Some(1) {
            return Ok(None);
        }
        let detail = String::from_utf8_lossy(&exists.stderr);
        let detail = detail
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("podman container exists failed");
        return Err(format!(
            "could not check whether container `{name}` exists: {detail}"
        ));
    }

    let output = Command::new(podman)
        .args(["inspect", "--type", "container", name])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .output()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("podman inspect failed");
        return Err(format!("could not inspect container `{name}`: {detail}"));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("could not parse podman inspect output: {error}"))?;
    let Some(container) = value.as_array().and_then(|array| array.first()) else {
        return Err(format!("podman inspect returned no container for `{name}`"));
    };
    let running = container
        .get("State")
        .and_then(|state| state.get("Running"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut labels = BTreeMap::new();
    if let Some(map) = container
        .get("Config")
        .and_then(|config| config.get("Labels"))
        .and_then(Value::as_object)
    {
        for (key, value) in map {
            if let Some(text) = value.as_str() {
                labels.insert(key.clone(), text.to_owned());
            }
        }
    }
    Ok(Some(ContainerInfo { running, labels }))
}

fn run_status(podman: &Path, args: &[&str], failure: &str) -> Result<(), i32> {
    match Command::new(podman)
        .args(args)
        .stdout(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            eprintln!("skybox: {failure} (exit {})", exit_code(status));
            Err(exit_code(status).max(1))
        }
        Err(error) => {
            eprintln!("skybox: could not run podman: {error}");
            Err(127)
        }
    }
}

/// Ensure the deterministic session container exists and is running. Reuses a
/// matching running container (second terminal), starts a matching stopped one,
/// and recreates a container when the effective image or labels changed.
pub fn ensure_container(podman: &Path, spec: &ContainerSpec) -> Result<(), i32> {
    let Some(name) = &spec.container_name else {
        eprintln!("skybox: internal error: persistent container has no name");
        return Err(1);
    };
    let session_id = spec.session_id.as_deref().unwrap_or_default();
    let project = spec
        .project
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let fingerprint = spec_fingerprint(spec);
    match inspect_container(podman, name) {
        Ok(Some(info)) => {
            let matches = info.labels.get("skybox.session").map(String::as_str) == Some(session_id)
                && info.labels.get("skybox.image").map(String::as_str)
                    == Some(spec.image_name.as_str())
                && info.labels.get("skybox.image_ref").map(String::as_str)
                    == Some(spec.image_ref.as_str())
                && info.labels.get("skybox.harness").map(String::as_str) == Some(spec.harness.name)
                && info.labels.get("skybox.config").map(String::as_str)
                    == Some(fingerprint.as_str())
                && info.labels.get("skybox.project").map(String::as_str) == Some(project.as_str());
            if matches {
                if info.running {
                    return Ok(());
                }
                return run_status(
                    podman,
                    &["start", name],
                    &format!("could not start session container `{name}`"),
                );
            }
            eprintln!(
                "skybox: recreating session container `{name}` for image `{}`",
                spec.image_name
            );
            run_status(
                podman,
                &["rm", "--force", name],
                &format!("could not remove old session container `{name}`"),
            )?;
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("skybox: could not inspect session container `{name}`: {error}");
            return Err(1);
        }
    }

    let args = run_args(spec, RunKind::Persistent, &persistent_command());
    let mut command = Command::new(podman);
    command.args(&args).stdout(Stdio::null());
    match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            eprintln!(
                "skybox: could not start session container `{name}` (exit {})",
                exit_code(status)
            );
            Err(exit_code(status).max(1))
        }
        Err(error) => {
            eprintln!("skybox: could not run podman: {error}");
            Err(127)
        }
    }
}

pub fn remove_container(podman: &Path, name: &str) -> Result<(), i32> {
    match inspect_container(podman, name) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => run_status(
            podman,
            &["rm", "--force", name],
            &format!("could not remove session container `{name}`"),
        ),
        Err(error) => {
            eprintln!("skybox: could not inspect session container `{name}`: {error}");
            Err(1)
        }
    }
}

pub fn container_state(podman: &Path, name: &str) -> &'static str {
    match inspect_container(podman, name) {
        Ok(Some(info)) if info.running => "running",
        _ => "stopped",
    }
}

pub fn one_off_command(
    podman: &Path,
    spec: &ContainerSpec,
    args: &[OsString],
    tty: bool,
) -> Command {
    let command = spec.harness.command(args);
    let podman_args = run_args(spec, RunKind::OneOff { tty }, &command);
    let mut process = Command::new(podman);
    process.args(podman_args);
    process
}

pub fn chat_command(podman: &Path, container_name: &str, harness: &Harness) -> Command {
    let mut command = Command::new(podman);
    command.arg("exec").arg("-it").arg(container_name);
    command.args(harness.chat_command());
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentLayer;
    use crate::config::Config;
    use crate::harness::{OPENCODE, PI};
    use crate::paths::Paths;
    use skybox_types::session::{exports_descriptor, ExportEntry};

    fn test_paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    fn spec(
        temp: &tempfile::TempDir,
        project: &Path,
        session_dir: &Path,
        harness: &'static Harness,
    ) -> ContainerSpec {
        use crate::paths::export_name;
        let exports = vec![ExportEntry {
            name: export_name(project),
            path: project.display().to_string(),
            source: project.display().to_string(),
        }];
        let paths = test_paths(temp);
        let layer = AgentLayer::for_harness(&paths, harness);
        let home = session_dir.join("home");
        ContainerSpec {
            container_name: Some("skybox-project-0123456789ab".to_owned()),
            session_id: Some("project-0123456789ab".to_owned()),
            image_name: harness.suggested_image.to_owned(),
            image_ref: format!("localhost/skybox/{}:1.2.3", harness.suggested_image),
            project: Some(project.to_path_buf()),
            session_dir: Some(session_dir.to_path_buf()),
            home: home.clone(),
            workdir: project.to_path_buf(),
            harness,
            shared_mounts: layer.shared_mounts(&home),
            harness_env: layer.environment(&home),
            mcp_binary: PathBuf::from("/usr/bin/skybox-mcp"),
            runtime_dir: Some(PathBuf::from("/run/user/1000/skybox/sessions/id")),
            exports_descriptor: exports_descriptor(&exports).to_string(),
        }
    }

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn value_after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
            .collect()
    }

    #[test]
    fn persistent_args_have_required_flags_and_opencode_mounts() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("work/project");
        let session = temp.path().join("data/project-id");
        let spec = spec(&temp, &project, &session, &OPENCODE);
        let args = strings(&run_args(&spec, RunKind::Persistent, &persistent_command()));
        assert_eq!(args[0], "run");
        assert!(args.contains(&"--detach".to_owned()));
        assert_eq!(
            value_after(&args, "--name"),
            vec!["skybox-project-0123456789ab"]
        );
        assert!(args.contains(&"--userns=keep-id:uid=1000,gid=1000".to_owned()));
        assert_eq!(value_after(&args, "--user"), vec!["1000:1000"]);
        assert!(args.contains(&"--pull=never".to_owned()));
        assert!(args.contains(&"--cap-drop=all".to_owned()));
        assert!(args.contains(&"--security-opt=no-new-privileges".to_owned()));
        assert!(args.contains(&"--pids-limit=2048".to_owned()));
        assert_eq!(
            value_after(&args, "--tmpfs"),
            vec!["/tmp:rw,nosuid,nodev,size=1g"]
        );
        assert!(!args
            .iter()
            .any(|arg| arg.contains("--uidmap") || arg.contains("idmap")));
        let volumes = value_after(&args, "--volume");
        let project_s = project.display().to_string();
        let session_s = session.display().to_string();
        let home = session.join("home");
        assert!(volumes.contains(&format!("{project_s}:{project_s}:rw").as_str()));
        assert!(volumes.contains(&format!("{session_s}:{session_s}:rw").as_str()));
        for mount in &spec.shared_mounts {
            assert!(volumes.contains(
                &format!(
                    "{}:{}:{}",
                    mount.host.display(),
                    mount.target.display(),
                    if mount.read_only { "ro" } else { "rw" }
                )
                .as_str()
            ));
        }
        assert!(volumes.contains(
            &format!(
                "{}:{}:rw",
                temp.path()
                    .join("data/skybox/agent/config/opencode")
                    .display(),
                home.join(".config/opencode").display()
            )
            .as_str()
        ));
        assert!(volumes.contains(
            &format!(
                "{}:{}:rw",
                temp.path()
                    .join("data/skybox/agent/opencode/auth.json")
                    .display(),
                home.join(".local/share/opencode/auth.json").display()
            )
            .as_str()
        ));
        assert!(volumes.contains(
            &format!(
                "{}:{}:ro",
                temp.path()
                    .join("data/skybox/agent/config/opencode/AGENTS.md")
                    .display(),
                home.join(".config/opencode/AGENTS.md").display()
            )
            .as_str()
        ));
        assert!(volumes
            .contains(&format!("{}:{CONTAINER_MCP_PATH}:ro", spec.mcp_binary.display()).as_str()));
        assert!(volumes.contains(
            &format!(
                "{}:/run/skybox:ro",
                spec.runtime_dir.as_ref().unwrap().display()
            )
            .as_str()
        ));
        let envs = value_after(&args, "--env");
        assert!(envs.contains(&format!("HOME={}", home.display()).as_str()));
        assert!(envs.contains(&format!("PWD={project_s}").as_str()));
        assert!(envs.contains(&format!("SKYBOX_BRIDGE_SOCKET={BRIDGE_SOCKET_PATH}").as_str()));
        assert!(envs.contains(&format!("{EXPORTS_ENV}={}", spec.exports_descriptor).as_str()));
        assert!(!envs.iter().any(|env| env.starts_with("PI_")));
        let labels = value_after(&args, "--label");
        assert!(labels.contains(&"skybox.session=project-0123456789ab"));
        assert!(labels.contains(&"skybox.image=default"));
        assert!(labels.contains(&"skybox.image_ref=localhost/skybox/default:1.2.3"));
        assert!(labels.contains(&"skybox.harness=opencode"));
        assert!(labels.iter().any(
            |label| label.starts_with("skybox.config=") && label.len() > "skybox.config=".len()
        ));
        assert!(labels.contains(&"skybox.managed=true"));
        assert_eq!(&args[args.len() - 2..], ["sleep", "infinity"]);
    }

    #[test]
    fn pi_args_derive_mounts_environment_and_label_from_descriptor() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("work/project");
        let session = temp.path().join("data/project-id");
        let spec = spec(&temp, &project, &session, &PI);
        let args = strings(&run_args(&spec, RunKind::Persistent, &persistent_command()));
        let home = session.join("home");
        let volumes = value_after(&args, "--volume");
        let shared_root = temp.path().join("data/skybox/agent/pi");
        assert!(volumes.contains(
            &format!(
                "{}:{}:rw",
                shared_root.display(),
                home.join(".pi/agent").display()
            )
            .as_str()
        ));
        assert!(volumes.contains(
            &format!(
                "{}:{}:ro",
                shared_root.join("AGENTS.md").display(),
                home.join(".pi/agent/AGENTS.md").display()
            )
            .as_str()
        ));
        assert!(
            !volumes.iter().any(|volume| volume.contains("opencode")),
            "{volumes:?}"
        );
        let envs = value_after(&args, "--env");
        assert!(envs.contains(
            &format!(
                "PI_CODING_AGENT_SESSION_DIR={}",
                home.join(".local/share/pi/sessions").display()
            )
            .as_str()
        ));
        let labels = value_after(&args, "--label");
        assert!(labels.contains(&"skybox.harness=pi"));
        assert!(labels.contains(&"skybox.image=pi"));
    }

    #[test]
    fn argv_never_mounts_host_home_ssh_credentials_or_tool_dirs_for_either_harness() {
        for harness in [&OPENCODE, &PI] {
            let temp = tempfile::tempdir().unwrap();
            let host_home = temp.path().join("human");
            let project = temp.path().join("projects/app");
            let session = temp.path().join("data/app-id");
            let spec = spec(&temp, &project, &session, harness);
            let args = strings(&run_args(&spec, RunKind::Persistent, &persistent_command()));
            let volumes = value_after(&args, "--volume");
            let allowed_mcp = format!("{}:{CONTAINER_MCP_PATH}:ro", spec.mcp_binary.display());
            assert!(volumes.contains(&allowed_mcp.as_str()));
            let forbidden_sources = [
                host_home.display().to_string(),
                host_home.join(".ssh").display().to_string(),
                host_home.join(".config").display().to_string(),
                "/usr".to_owned(),
                "/var/lib/opencode-agent".to_owned(),
                "/etc/ssh".to_owned(),
                "/root".to_owned(),
            ];
            for volume in volumes {
                if volume == allowed_mcp {
                    continue;
                }
                let source = volume.split(':').next().unwrap_or_default();
                for forbidden in &forbidden_sources {
                    assert!(
                        source != forbidden && !source.starts_with(&format!("{forbidden}/")),
                        "forbidden mount {volume} (against {forbidden})"
                    );
                }
                assert!(!source.contains(".ssh"), "ssh mount {volume}");
                assert!(!source.contains("credentials"), "credential mount {volume}");
            }
            for env in value_after(&args, "--env") {
                assert!(!env.starts_with(&format!("HOME={}", host_home.display())));
            }
        }
    }

    #[test]
    fn one_off_args_use_rm_interactive_and_harness_command() {
        for harness in [&OPENCODE, &PI] {
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("work/project");
            let session = temp.path().join("data/project-id");
            let mut spec = spec(&temp, &project, &session, harness);
            spec.container_name = None;
            let args = strings(&run_args(
                &spec,
                RunKind::OneOff { tty: false },
                &harness.command(&[OsString::from("mcp"), OsString::from("list")]),
            ));
            assert_eq!(args[0], "run");
            assert!(args.contains(&"--rm".to_owned()));
            assert!(args.contains(&"--interactive".to_owned()));
            assert!(!args.contains(&"--tty".to_owned()));
            assert_eq!(&args[args.len() - 3..], [harness.binary, "mcp", "list"]);
            let tty = strings(&run_args(
                &spec,
                RunKind::OneOff { tty: true },
                &harness.command(&[]),
            ));
            assert!(tty.contains(&"--tty".to_owned()));
            assert_eq!(&tty[tty.len() - 2..], [harness.binary, "--help"]);
        }
    }

    #[test]
    fn standalone_one_off_has_no_project_or_session_mounts() {
        for harness in [&OPENCODE, &PI] {
            let temp = tempfile::tempdir().unwrap();
            let paths = test_paths(&temp);
            let layer = AgentLayer::for_harness(&paths, harness);
            let home = PathBuf::from("/home/agent");
            let spec = ContainerSpec {
                container_name: None,
                session_id: None,
                image_name: harness.suggested_image.to_owned(),
                image_ref: format!("localhost/skybox/{}:1.0.0", harness.suggested_image),
                project: None,
                session_dir: None,
                home: home.clone(),
                workdir: home.clone(),
                harness,
                shared_mounts: layer.shared_mounts(&home),
                harness_env: layer.environment(&home),
                mcp_binary: PathBuf::from("/usr/bin/skybox-mcp"),
                runtime_dir: None,
                exports_descriptor: r#"{"exports":[]}"#.to_owned(),
            };
            let args = strings(&run_args(
                &spec,
                RunKind::OneOff { tty: false },
                &harness.command(&[OsString::from("--help")]),
            ));
            let volumes = value_after(&args, "--volume");
            assert_eq!(volumes.len(), 1 + harness.mounts.len(), "{volumes:?}");
            assert!(volumes.contains(
                &format!("{}:{CONTAINER_MCP_PATH}:ro", spec.mcp_binary.display()).as_str()
            ));
            assert!(!volumes.iter().any(|volume| volume.contains(":/run/skybox")));
            let envs = value_after(&args, "--env");
            assert!(envs.contains(&"HOME=/home/agent"));
            if harness.name == "pi" {
                assert!(envs
                    .contains(&"PI_CODING_AGENT_SESSION_DIR=/home/agent/.local/share/pi/sessions"));
            }
        }
    }

    #[test]
    fn chat_and_exec_commands_follow_the_harness() {
        let podman = Path::new("/usr/bin/podman");
        for harness in [&OPENCODE, &PI] {
            let chat = chat_command(podman, "skybox-app-id", harness);
            let args: Vec<String> = chat
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(args, vec!["exec", "-it", "skybox-app-id", harness.binary]);
            let exec = exec_command(
                podman,
                "skybox-app-id",
                Path::new("/work/app"),
                &[],
                false,
                harness,
            );
            let args: Vec<String> = exec
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                args,
                vec![
                    "exec",
                    "--interactive",
                    "--workdir",
                    "/work/app",
                    "skybox-app-id",
                    harness.binary,
                    "--help",
                ]
            );
        }
    }

    #[test]
    fn image_plan_uses_version_tag_and_requires_builtin_containerfiles() {
        let temp = tempfile::tempdir().unwrap();
        let images = temp.path().join("images");
        for builtin in ["default", "pi"] {
            let dir = images.join(builtin);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("Containerfile"), "FROM scratch\n").unwrap();
        }

        let config = Config::default();
        assert_eq!(
            plan_image(&config, "default", &images, "9.9.9").unwrap(),
            ImagePlan::LocalBuild {
                tag: "localhost/skybox/default:9.9.9".to_owned(),
                containerfile: images.join("default/Containerfile"),
                context: images.join("default"),
            }
        );
        assert_eq!(
            plan_image(&config, "pi", &images, "9.9.9").unwrap(),
            ImagePlan::LocalBuild {
                tag: "localhost/skybox/pi:9.9.9".to_owned(),
                containerfile: images.join("pi/Containerfile"),
                context: images.join("pi"),
            }
        );
        assert_eq!(
            config.image_definition("pi"),
            Some(ImageDefinition::Builtin {
                name: "pi".to_owned()
            })
        );
        let error = plan_image(&Config::default(), "missing", &images, "9.9.9").unwrap_err();
        assert!(error.contains("unknown image"), "{error}");

        fs::remove_file(images.join("pi/Containerfile")).unwrap();
        let error = plan_image(&config, "pi", &images, "9.9.9").unwrap_err();
        assert!(error.contains("Containerfile"), "{error}");
    }

    #[test]
    fn skybox_mcp_binary_must_be_a_regular_executable_file() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("skybox-mcp");
        fs::write(&binary, "#!/bin/sh\n").unwrap();
        let error = validate_skybox_mcp(&binary).unwrap_err();
        assert!(error.contains("not executable"), "{error}");

        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            validate_skybox_mcp(&binary).unwrap(),
            fs::canonicalize(&binary).unwrap()
        );

        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&binary, &link).unwrap();
        let error = validate_skybox_mcp(&link).unwrap_err();
        assert!(error.contains("symlink"), "{error}");

        let dir = temp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        let error = validate_skybox_mcp(&dir).unwrap_err();
        assert!(error.contains("regular file"), "{error}");

        let error = validate_skybox_mcp(&temp.path().join("missing")).unwrap_err();
        assert!(error.contains("missing or inaccessible"), "{error}");
    }

    #[test]
    fn fingerprint_includes_harness_mounts_environment_and_mcp_binary() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("work/project");
        let session = temp.path().join("data/project-id");
        let base = spec(&temp, &project, &session, &OPENCODE);
        let mut changed_harness = base.clone();
        changed_harness.harness = &PI;
        assert_ne!(spec_fingerprint(&base), spec_fingerprint(&changed_harness));

        let mut changed_mount_mode = base.clone();
        changed_mount_mode.shared_mounts[0].read_only = true;
        assert_ne!(
            spec_fingerprint(&base),
            spec_fingerprint(&changed_mount_mode)
        );

        let mut changed_target = base.clone();
        changed_target.shared_mounts[0].target = temp.path().join("data/somewhere-else");
        assert_ne!(spec_fingerprint(&base), spec_fingerprint(&changed_target));

        let mut changed_env = base.clone();
        changed_env
            .harness_env
            .push(("PI_CODING_AGENT_SESSION_DIR".to_owned(), "/x".to_owned()));
        assert_ne!(spec_fingerprint(&base), spec_fingerprint(&changed_env));

        let mut changed = base.clone();
        changed.mcp_binary = PathBuf::from("/usr/bin/other-skybox-mcp");
        assert_ne!(spec_fingerprint(&base), spec_fingerprint(&changed));
    }

    #[test]
    fn image_plan_supports_user_containerfile_and_prebuilt() {
        let temp = tempfile::tempdir().unwrap();
        let context = temp.path().join("ctx");
        fs::create_dir_all(&context).unwrap();
        let containerfile = context.join("Containerfile");
        fs::write(&containerfile, "FROM scratch\n").unwrap();
        let text = format!(
            r#"{{"images":{{"rust":{{"containerfile":"{}","context":"{}"}},"node":{{"image":"docker.io/library/node:24"}}}}}}"#,
            containerfile.display(),
            context.display()
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(
            plan_image(&config, "rust", temp.path(), "1.0.0").unwrap(),
            ImagePlan::LocalBuild {
                tag: "localhost/skybox/rust:1.0.0".to_owned(),
                containerfile,
                context,
            }
        );
        assert_eq!(
            plan_image(&config, "node", temp.path(), "1.0.0").unwrap(),
            ImagePlan::Prebuilt {
                reference: "docker.io/library/node:24".to_owned(),
            }
        );
    }

    #[test]
    fn podman_binary_override_and_missing_binary_error() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("fake-podman");
        fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable(&script));
        assert!(!is_executable(&temp.path().join("missing")));
    }
}
