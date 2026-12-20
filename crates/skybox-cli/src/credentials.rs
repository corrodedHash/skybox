//! Shared OpenCode V2 credential synchronization.
//!
//! OpenCode V2 keeps provider credentials in its per-session SQLite database,
//! not in `auth.json`. The launcher keeps a shared `opencode auth export`
//! snapshot in the shared agent layer, reconciles a session's database with it
//! before invocations that can read credentials, and exports the session's
//! credentials back after invocations that can change them.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

use crate::paths::Paths;
use crate::podman::{self, ContainerSpec};
use crate::session;

/// What an `opencode` invocation can do to provider credentials. Only
/// mutating auth subcommands export back to the shared layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthSync {
    None,
    ReadOnly,
    Mutate,
}

impl AuthSync {
    /// Credential-affecting `opencode` invocations: `auth <subcommand>` without
    /// help/version flags.
    pub fn for_args(args: &[OsString]) -> Self {
        if args.first().and_then(|arg| arg.to_str()) != Some("auth") {
            return Self::None;
        }
        if args
            .iter()
            .any(|arg| matches!(arg.to_str(), Some("--help" | "-h" | "--version" | "-v")))
        {
            return Self::None;
        }
        match args.get(1).and_then(|arg| arg.to_str()) {
            Some("login" | "logout" | "import" | "switch") => Self::Mutate,
            _ => Self::ReadOnly,
        }
    }

    fn exports(self) -> bool {
        matches!(self, Self::Mutate)
    }
}

/// Where credential sync commands run: inside a running session container, or
/// in a one-off container built from `spec`.
pub enum CredentialTarget<'a> {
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

/// One credential entry as printed by `opencode auth export`. `raw` is kept
/// verbatim for equality and byte-preserving snapshot writes.
#[derive(Clone, Debug, PartialEq)]
struct Credential {
    id: String,
    integration_id: String,
    raw: Value,
}

/// The shared snapshot: absent means "not initialized yet" (seed it from an
/// existing session), while a present snapshot (including `[]`) is
/// authoritative.
enum Snapshot {
    Absent,
    Present(Vec<Credential>),
}

/// Parse and validate the JSON array printed by `opencode auth export`.
fn parse_credentials(text: &str) -> Result<Vec<Credential>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("is not valid JSON: {error}"))?;
    let Value::Array(items) = value else {
        return Err("is not a JSON array printed by `opencode auth export`".to_owned());
    };
    let mut credentials = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let integration_id = item
            .get("integrationID")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let (Some(id), Some(integration_id)) = (id, integration_id) else {
            return Err(format!(
                "credential at index {index} has no id/integrationID"
            ));
        };
        credentials.push(Credential {
            id,
            integration_id,
            raw: item,
        });
    }
    Ok(credentials)
}

fn read_shared_credentials(path: &Path) -> Result<Snapshot, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::Absent),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    parse_credentials(&text)
        .map(Snapshot::Present)
        .map_err(|error| format!("{} {error}", path.display()))
}

fn stderr_excerpt(output: &Output) -> String {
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
) -> Result<Output, String> {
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
) -> Result<(String, Vec<Credential>), String> {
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
    let Snapshot::Present(shared) = read_shared_credentials(credentials_file)? else {
        return Ok(());
    };
    let (_, session_credentials) = export_session_credentials(target)?;
    for credential in &session_credentials {
        if shared.contains(credential) {
            continue;
        }
        let args = [
            OsString::from("auth"),
            OsString::from("logout"),
            OsString::from(credential.integration_id.as_str()),
            OsString::from(credential.id.as_str()),
        ];
        run_auth_command(target, &args, "auth logout")?;
    }
    let needs_import = shared
        .iter()
        .any(|credential| !session_credentials.contains(credential));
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

/// Shared credential reconciliation/export around an invocation.
pub struct CredentialSync<'a> {
    target: CredentialTarget<'a>,
    credentials_file: &'a Path,
    container_home: &'a Path,
}

impl<'a> CredentialSync<'a> {
    pub fn new(
        target: CredentialTarget<'a>,
        credentials_file: &'a Path,
        container_home: &'a Path,
    ) -> Self {
        Self {
            target,
            credentials_file,
            container_home,
        }
    }

    /// Reconcile the shared snapshot before an invocation. Returns false when
    /// the sync failed, in which case the caller must not export back (that
    /// could replace the shared snapshot with an un-reconciled session
    /// database).
    fn before(&self) -> bool {
        match reconcile_shared_credentials(&self.target, self.credentials_file, self.container_home)
        {
            Ok(()) => true,
            Err(error) => {
                eprintln!("skybox: warning: could not sync shared OpenCode credentials: {error}");
                false
            }
        }
    }

    fn after(&self) {
        if let Err(error) = export_shared_credentials(&self.target, self.credentials_file) {
            eprintln!(
                "skybox: warning: could not save OpenCode credentials to the shared layer: {error}"
            );
        }
    }

    /// Run a credential-affecting `opencode` invocation: reconcile first, then
    /// export back after a successful mutating command.
    pub fn run_auth(&self, args: &[OsString], tty: bool, sync: AuthSync) -> Result<(), i32> {
        let synced = self.before();
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        crate::ignore_terminal_interrupts();
        let status = match self.target.command(args, tty).status() {
            Ok(status) => status,
            Err(error) => {
                eprintln!("skybox: could not run podman: {error}");
                return Err(podman::spawn_exit_code(&error));
            }
        };
        if sync.exports() && synced && status.success() {
            self.after();
        }
        if status.success() {
            Ok(())
        } else {
            Err(crate::exit_code(status).max(1))
        }
    }

    /// Run the interactive chat TUI with the same sync. The TUI can log in and
    /// be exited with a signal, so export whenever the pre-sync succeeded.
    pub fn run_chat(&self, run: impl FnOnce() -> Result<(), i32>) -> Result<(), i32> {
        let synced = self.before();
        let result = run();
        if synced {
            self.after();
        }
        result
    }
}

/// Scratch `~/.local/share/opencode` for a standalone one-off credential
/// invocation: OpenCode V2's credential database must survive the import,
/// command, and export container runs, and is removed afterwards.
pub struct ScratchOpencodeData {
    root: PathBuf,
}

impl ScratchOpencodeData {
    pub fn create(paths: &Paths) -> Result<Self, String> {
        let root = paths
            .runtime_root()
            .join(format!("auth-{}", rustix::process::getpid().as_raw_pid()));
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
        Ok(Self { root })
    }

    pub fn opencode(&self) -> PathBuf {
        self.root.join("opencode")
    }
}

impl Drop for ScratchOpencodeData {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(|item| OsString::from(*item)).collect()
    }

    #[test]
    fn auth_sync_classifies_auth_subcommands_only() {
        assert_eq!(AuthSync::for_args(&args(&[])), AuthSync::None);
        assert_eq!(AuthSync::for_args(&args(&["run"])), AuthSync::None);
        assert_eq!(AuthSync::for_args(&args(&["auth"])), AuthSync::ReadOnly);
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "list"])),
            AuthSync::ReadOnly
        );
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "login"])),
            AuthSync::Mutate
        );
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "logout"])),
            AuthSync::Mutate
        );
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "import", "file"])),
            AuthSync::Mutate
        );
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "switch"])),
            AuthSync::Mutate
        );
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "login", "--help"])),
            AuthSync::None
        );
        assert_eq!(AuthSync::for_args(&args(&["auth", "-h"])), AuthSync::None);
        assert_eq!(
            AuthSync::for_args(&args(&["auth", "--version"])),
            AuthSync::None
        );
    }

    #[test]
    fn parse_credentials_requires_array_of_identified_objects() {
        assert!(parse_credentials("not json").is_err());
        assert!(parse_credentials("{}").is_err());
        assert!(parse_credentials(r#"[{"id":"a"}]"#).is_err());
        assert!(parse_credentials(r#"[{"integrationID":"anthropic"}]"#).is_err());
        assert!(parse_credentials(r#"[{"id":"","integrationID":"anthropic"}]"#).is_err());
        assert!(parse_credentials(r#"[{"id":"cred_1","integrationID":"anthropic"}]"#).is_ok());
        let parsed = parse_credentials(r#"[{"id":"cred_1","integrationID":"anthropic"}]"#).unwrap();
        assert_eq!(parsed[0].id, "cred_1");
        assert_eq!(parsed[0].integration_id, "anthropic");
    }
}
