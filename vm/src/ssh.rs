use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};

use anyhow::{anyhow, Result};

fn ssh_command(key: &Path, port: u16, remote: &[&str]) -> Command {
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
    cmd
}

/// Run one ssh command with its output captured. Probes and status queries use
/// this so ssh stderr (for example `kex_exchange_identification: read:
/// Connection reset by peer` before the guest is ready) cannot leak into the
/// terminal on every poll.
pub fn vm_ssh_output(key: &Path, port: u16, remote: &[&str]) -> Result<Output> {
    let mut cmd = ssh_command(key, port, remote);
    cmd.stdin(Stdio::null())
        .output()
        .map_err(|error| anyhow!("ssh: {error}"))
}

pub fn vm_ssh(key: &Path, port: u16, remote: &[&str]) -> Result<ExitStatus> {
    vm_ssh_output(key, port, remote).map(|output| output.status)
}

/// Return up to `max` non-empty, trimmed trailing lines of a text blob.
pub fn tail_lines(text: &str, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    if lines.len() > max {
        lines.drain(..lines.len() - max);
    }
    lines
}

/// Keep the last non-empty probe stderr tail. An empty attempt must not erase
/// useful earlier stderr (for example a connection-reset message).
pub fn record_probe_stderr(last: &mut Vec<String>, stderr: &str, max: usize) {
    let tail = tail_lines(stderr, max);
    if !tail.is_empty() {
        *last = tail;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_lines_keeps_the_last_few_nonempty_lines() {
        let text = "line 1\n\n  line 2  \nline 3\nline 4\n";
        assert_eq!(
            tail_lines(text, 2),
            vec!["line 3".to_owned(), "line 4".to_owned()]
        );
        assert_eq!(tail_lines(text, 10).len(), 4);
        assert!(tail_lines(" \n\n", 3).is_empty());
        assert!(tail_lines(text, 0).is_empty());
    }

    #[test]
    fn nonempty_probe_tail_replaces_earlier_lines_and_empty_keeps_them() {
        let mut last = Vec::new();
        record_probe_stderr(
            &mut last,
            "kex_exchange_identification: read: Connection reset by peer\n",
            5,
        );
        assert_eq!(
            last,
            vec!["kex_exchange_identification: read: Connection reset by peer"]
        );

        record_probe_stderr(&mut last, "   \n\n", 5);
        assert_eq!(
            last,
            vec!["kex_exchange_identification: read: Connection reset by peer"]
        );

        record_probe_stderr(&mut last, "new failure\nline 2\n", 1);
        assert_eq!(last, vec!["line 2"]);
    }
}
