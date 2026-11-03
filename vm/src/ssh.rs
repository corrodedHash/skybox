use std::path::Path;
use std::process::{Command, ExitStatus};

use anyhow::{anyhow, Result};

pub fn vm_ssh(key: &Path, port: u16, remote: &[&str]) -> Result<ExitStatus> {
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
        .map_err(|error| anyhow!("ssh: {error}"))
}

pub fn vm_ssh_ok(key: &Path, port: u16, remote: &[&str]) -> bool {
    matches!(vm_ssh(key, port, remote), Ok(status) if status.success())
}
