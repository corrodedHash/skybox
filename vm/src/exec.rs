use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{anyhow, bail, Context, Result};

use crate::config::Config;

pub fn have(program: &str) -> bool {
    if program.contains('/') {
        return is_executable(Path::new(program));
    }
    which::which(program).is_ok()
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn show(cmd: &Command) -> String {
    let mut out = quote(cmd.get_program());
    for arg in cmd.get_args() {
        out.push(' ');
        out.push_str(&quote(arg));
    }
    out
}

fn quote(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%_+=:,.-/".contains(c))
    {
        return text.into_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub fn run(cfg: &Config, cmd: &mut Command) -> Result<()> {
    let line = show(cmd);
    if cfg.dry_run {
        detail!("+ {line}");
        return Ok(());
    }
    let status = cmd
        .status()
        .map_err(|error| anyhow!("{line}: {error}"))?;
    if !status.success() {
        bail!("{line} failed ({status})");
    }
    Ok(())
}

pub fn status_ok(mut cmd: Command) -> bool {
    cmd.stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn capture_stdout(mut cmd: Command) -> Result<String> {
    let line = show(&cmd);
    let out = cmd
        .output()
        .map_err(|error| anyhow!("{line}: {error}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "{line} failed ({}): {}",
            out.status,
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn capture_output(mut cmd: Command) -> Result<Output> {
    let line = show(&cmd);
    cmd.output()
        .map_err(|error| anyhow!("{line}: {error}"))
}

pub fn elevated(cfg: &Config, program: &str) -> Command {
    if cfg.sudo {
        let mut cmd = Command::new("sudo");
        cmd.arg(program);
        cmd
    } else {
        Command::new(program)
    }
}

pub fn elevated_as(cfg: &Config, user: &str, program: &str) -> Command {
    if cfg.sudo {
        let mut cmd = Command::new("sudo");
        cmd.args(["-u", user, program]);
        cmd
    } else {
        Command::new(program)
    }
}

pub fn elevated_exists(cfg: &Config, path: &Path, flag: &str) -> bool {
    let mut cmd = elevated(cfg, "test");
    cmd.arg(flag).arg(path);
    status_ok(cmd)
}

pub fn elevated_read(cfg: &Config, path: &Path) -> Result<String> {
    let mut cmd = elevated(cfg, "cat");
    cmd.arg(path);
    capture_stdout(cmd)
}

pub fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("read {}", path.display()))
}

pub fn write_text(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents).with_context(|| format!("write {}", path.display()))
}

pub fn create_dir_mode(path: &Path, mode: u32) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(mode);
    builder
        .create(path)
        .with_context(|| format!("create {}", path.display()))
}

pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {}", path.display()))
}

pub fn require_not_root(cfg: &Config) -> Result<()> {
    if cfg.sudo {
        Ok(())
    } else {
        bail!("run as your normal user, not with sudo (it promotes only what it needs)")
    }
}

pub fn warm_sudo(cfg: &Config) -> Result<()> {
    if !cfg.sudo {
        return Ok(());
    }
    // Inherit the terminal: the password prompt must be visible. Every later
    // privileged call can then use captured/piped stdio without hiding it.
    let status = Command::new("sudo")
        .arg("-v")
        .status()
        .context("sudo -v")?;
    if !status.success() {
        bail!("sudo is not usable");
    }
    Ok(())
}
