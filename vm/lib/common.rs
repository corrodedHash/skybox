// Shared constants and helpers for vm/bin/vm-up and vm/bin/vm-down.
//
// This file is `include!`d by both scripts, so everything here lands at the
// crate root. It is not a library: rust-script compiles each script on its own.
//
// The scripts run with `--force` in their shebang because rust-script caches a
// script by the script's own bytes and does not notice edits to an `include!`d
// file. Without --force, a change here would silently keep running an old
// binary. Keep the scripts self-contained in their stage functions; only
// configuration and command plumbing belong here.

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

macro_rules! say {
    ($($arg:tt)*) => { println!("vm: {}", format_args!($($arg)*)) };
}

macro_rules! detail {
    ($($arg:tt)*) => { println!("vm:     {}", format_args!($($arg)*)) };
}

macro_rules! warn {
    ($($arg:tt)*) => { eprintln!("vm: warning: {}", format_args!($($arg)*)) };
}

#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn finish(result: Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("vm: error: {error}");
            ExitCode::FAILURE
        }
    }
}

// --- configuration --------------------------------------------------------

#[derive(Clone)]
pub struct Config {
    pub dry_run: bool,
    pub sudo: bool,

    pub root: PathBuf,
    pub images: PathBuf,
    pub runs: PathBuf,
    pub base: PathBuf,

    pub libvirt_uri: String,
    pub qemu_user: String,
    pub domain_prefix: String,

    pub base_url: String,
    pub base_sha512: String,
    pub base_size: u64,

    pub ssh_port: u16,
    pub mem: String,
    pub vcpus: String,
    pub disk: String,
    pub boot_timeout: u64,

    pub state: PathBuf,
    pub agent_user: String,
    pub agent_home: PathBuf,
    pub ssh_dir: PathBuf,
}

impl Config {
    pub fn from_env() -> Self {
        let root = env_path("VM_ROOT", "/var/lib/opencode-vm");
        let images = root.join("images");
        let base = images.join("base.qcow2");
        let runs = root.join("runs");
        let state = env_path_opt("VM_STATE").unwrap_or_else(|| {
            env_path_opt("XDG_STATE_HOME")
                .unwrap_or_else(|| home_dir().join(".local/state"))
                .join("opencode-vm")
        });
        let agent_user = env_string("VM_AGENT_USER", "opencode-agent");
        let agent_home = env_path_opt("VM_AGENT_HOME")
            .or_else(|| getent_home(&agent_user))
            .unwrap_or_else(|| PathBuf::from("/var/lib/opencode-agent/home"));
        let ssh_dir = agent_home.join(".ssh").join("opencode-vm");

        Self {
            dry_run: env_flag("DRY_RUN"),
            sudo: real_uid() != 0,
            root,
            images,
            runs,
            base,
            libvirt_uri: env_string("LIBVIRT_URI", "qemu:///system"),
            qemu_user: env_string("VM_QEMU_USER", "libvirt-qemu"),
            domain_prefix: env_string("VM_DOMAIN_PREFIX", "opencode-vm"),
            base_url: env_string(
                "VM_BASE_URL",
                "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-amd64-20261103-2651.qcow2",
            ),
            base_sha512: env_string(
                "VM_BASE_SHA512",
                "d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535",
            ),
            base_size: env_u64("VM_BASE_SIZE", 341_180_416),
            ssh_port: env_u64("VM_SSH_PORT", 4097) as u16,
            mem: env_string("VM_MEM", "4G"),
            vcpus: env_string("VM_VCPUS", "4"),
            disk: env_string("VM_DISK", "40G"),
            boot_timeout: env_u64("VM_BOOT_TIMEOUT", 300),
            state,
            agent_user,
            agent_home,
            ssh_dir,
        }
    }

    pub fn mem_mb(&self) -> Result<u64> {
        to_mb(&self.mem)
    }

    pub fn base_size_mib(&self) -> u64 {
        self.base_size / 1024 / 1024
    }
}

fn env_string(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_path(name: &str, default: &str) -> PathBuf {
    env_path_opt(name).unwrap_or_else(|| PathBuf::from(default))
}

fn env_path_opt(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_flag(name: &str) -> bool {
    matches!(
        env::var(name).ok().as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

fn home_dir() -> PathBuf {
    env_path_opt("HOME").unwrap_or_else(|| PathBuf::from("."))
}

fn real_uid() -> u32 {
    if let Ok(text) = fs::read_to_string("/proc/self/status") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid) = rest
                    .split_whitespace()
                    .nth(1)
                    .and_then(|value| value.parse().ok())
                {
                    return uid;
                }
            }
        }
    }
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|out| String::from_utf8_lossy(&out.stdout).trim().parse().ok())
        .unwrap_or(0)
}

pub fn getent_home(user: &str) -> Option<PathBuf> {
    let out = Command::new("getent")
        .args(["passwd", user])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let home = line.trim_end().split(':').nth(5)?;
    if home.is_empty() {
        None
    } else {
        Some(PathBuf::from(home))
    }
}

pub fn getent_ok(args: &[&str]) -> bool {
    let mut cmd = Command::new("getent");
    cmd.args(args);
    status_ok(cmd)
}

pub fn require_not_root(cfg: &Config) -> Result<()> {
    if cfg.sudo {
        Ok(())
    } else {
        Err(Error::new(
            "run as your normal user, not with sudo (it promotes only what it needs)",
        ))
    }
}

pub fn warm_sudo(cfg: &Config) -> Result<()> {
    if !cfg.sudo {
        return Ok(());
    }
    // Inherit the terminal: the password prompt must be visible. Every later
    // privileged call can then use captured/piped stdio without hiding it.
    let mut cmd = Command::new("sudo");
    cmd.arg("-v");
    let status = cmd
        .status()
        .map_err(|error| Error::new(format!("sudo -v: {error}")))?;
    if !status.success() {
        return Err(Error::new("sudo is not usable"));
    }
    Ok(())
}

// --- programs and paths ---------------------------------------------------

pub fn have(program: &str) -> bool {
    if program.contains('/') {
        return is_executable(Path::new(program));
    }
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|dir| is_executable(&dir.join(program))))
        .unwrap_or(false)
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn script_dir() -> PathBuf {
    let arg0 = env::args_os().next().unwrap_or_default();
    let path = fs::canonicalize(&arg0).unwrap_or_else(|_| PathBuf::from(&arg0));
    path.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map_err(|error| Error::new(format!("read {}: {error}", path.display())))
}

pub fn write_text(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents)
        .map_err(|error| Error::new(format!("write {}: {error}", path.display())))
}

pub fn create_dir_mode(path: &Path, mode: u32) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(mode);
    builder
        .create(path)
        .map_err(|error| Error::new(format!("create {}: {error}", path.display())))
}

pub fn set_mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|error| Error::new(format!("chmod {}: {error}", path.display())))
}

pub fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (key, value) in vars {
        out = out.replace(&format!("@{key}@"), value);
    }
    out
}

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Result<Self> {
        let base = env_path_opt("TMPDIR").unwrap_or_else(|| PathBuf::from("/tmp"));
        for attempt in 0..100 {
            let path = base.join(format!(
                "{prefix}.{}.{}.{attempt}",
                std::process::id(),
                unix_secs()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(Error::new(format!("create {}: {error}", path.display())))
                }
            }
        }
        Err(Error::new(format!(
            "could not create a temp dir under {}",
            base.display()
        )))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// --- process helpers ------------------------------------------------------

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
        .map_err(|error| Error::new(format!("{line}: {error}")))?;
    if !status.success() {
        return Err(Error::new(format!("{line} failed ({status})")));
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
        .map_err(|error| Error::new(format!("{line}: {error}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error::new(format!(
            "{line} failed ({}): {}",
            out.status,
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn capture_output(mut cmd: Command) -> Result<Output> {
    let line = show(&cmd);
    cmd.output()
        .map_err(|error| Error::new(format!("{line}: {error}")))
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

pub fn virsh_cmd(cfg: &Config, args: &[&str]) -> Command {
    let mut cmd = elevated(cfg, "virsh");
    cmd.args(["-c", &cfg.libvirt_uri]).args(args);
    // vm-down matches libvirt's "no such domain" message, so its wording must
    // not depend on the caller's locale.
    cmd.env("LC_ALL", "C");
    cmd
}

pub fn virsh_run(cfg: &Config, args: &[&str]) -> Result<()> {
    let mut cmd = virsh_cmd(cfg, args);
    run(cfg, &mut cmd)
}

pub fn virsh_ok(cfg: &Config, args: &[&str]) -> bool {
    status_ok(virsh_cmd(cfg, args))
}

pub fn virsh_output(cfg: &Config, args: &[&str]) -> Result<Output> {
    capture_output(virsh_cmd(cfg, args))
}

pub fn virsh_text(cfg: &Config, args: &[&str]) -> Result<String> {
    capture_stdout(virsh_cmd(cfg, args))
}

pub fn vm_ssh(key: &Path, port: u16, remote: &[&str]) -> Result<std::process::ExitStatus> {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "LogLevel=ERROR",
        "-o",
        "ConnectTimeout=3",
        "-o",
        "IdentitiesOnly=yes",
    ]);
    cmd.arg("-i")
        .arg(key)
        .arg("-p")
        .arg(port.to_string())
        .arg("agent@127.0.0.1")
        .args(remote);
    cmd.status()
        .map_err(|error| Error::new(format!("ssh: {error}")))
}

pub fn vm_ssh_ok(key: &Path, port: u16, remote: &[&str]) -> bool {
    matches!(vm_ssh(key, port, remote), Ok(status) if status.success())
}

pub fn libvirt_socket_active() -> bool {
    ["libvirtd.socket", "virtqemud.socket"]
        .iter()
        .any(|unit| unit_state(unit, "is-enabled") || unit_state(unit, "is-active"))
}

fn unit_state(unit: &str, verb: &str) -> bool {
    let mut cmd = Command::new("systemctl");
    cmd.args([verb, "--quiet", unit]);
    status_ok(cmd)
}

// --- values ---------------------------------------------------------------

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn default_id() -> String {
    let mut date = Command::new("date");
    date.arg("+%Y%m%d-%H%M%S");
    let stamp = capture_stdout(date)
        .map(|text| text.trim().to_string())
        .ok()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| unix_secs().to_string());
    format!("{stamp}-{}", random_hex(2))
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    let ok = File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut buf))
        .is_ok();
    if !ok {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        for (i, byte) in buf.iter_mut().enumerate() {
            *byte = ((seed >> (i * 8)) & 0xff) as u8;
        }
    }
    let mut out = String::with_capacity(bytes * 2);
    for byte in buf {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub fn now_iso() -> String {
    let mut date = Command::new("date");
    date.arg("-Is");
    capture_stdout(date)
        .map(|text| text.trim().to_string())
        .ok()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| unix_secs().to_string())
}

pub fn to_mb(size: &str) -> Result<u64> {
    let text = size.trim();
    let (index, unit) = text.char_indices().last().ok_or_else(|| bad_size(size))?;
    let (digits, unit) = match unit {
        'G' | 'g' => (&text[..index], 'G'),
        'M' | 'm' => (&text[..index], 'M'),
        'K' | 'k' => (&text[..index], 'K'),
        c if c.is_ascii_digit() => (text, 'M'),
        _ => return Err(bad_size(size)),
    };
    let number: u64 = digits.parse().map_err(|_| bad_size(size))?;
    Ok(match unit {
        'G' => number * 1024,
        'K' => number / 1024,
        _ => number,
    })
}

fn bad_size(size: &str) -> Error {
    Error::new(format!("bad size '{size}' (use 512M, 4G, ...)"))
}

pub fn port_in_use(port: u16) -> bool {
    let out = match Command::new("ss").args(["-ltn"]).output() {
        Ok(out) => out,
        Err(_) => return false,
    };
    let colon = format!(":{port}");
    let dot = format!(".{port}");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .any(|line| {
            line.split_whitespace()
                .nth(3)
                .map(|addr| addr.ends_with(&colon) || addr.ends_with(&dot))
                .unwrap_or(false)
        })
}

pub fn verify_sha512(path: &Path, expected: &str) -> Result<()> {
    let mut sum = Command::new("sha512sum");
    sum.arg(path);
    let out = capture_stdout(sum)?;
    let got = out
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if got != expected.to_ascii_lowercase() {
        return Err(Error::new(format!(
            "sha512 mismatch for {}: expected {}, got {}",
            path.display(),
            expected,
            got
        )));
    }
    Ok(())
}

pub fn qemu_img_is_qcow2(path: &Path) -> Result<bool> {
    let mut cmd = Command::new("qemu-img");
    cmd.args(["info", "--output=json"]).arg(path);
    let text = capture_stdout(cmd)?;
    Ok(text.contains("\"format\": \"qcow2\""))
}

pub fn strip_block(text: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for line in text.lines() {
        if line == "# >>> opencode-vm >>>" {
            skip = true;
            continue;
        }
        if line == "# <<< opencode-vm <<<" {
            skip = false;
            continue;
        }
        if !skip {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub fn fail(cfg: &Config, message: String) -> Result<()> {
    if cfg.dry_run {
        warn!("{message}");
        Ok(())
    } else {
        Err(Error::new(message))
    }
}
