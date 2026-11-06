use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{Local, SecondsFormat};
use rand::RngCore;
use sha2::{Digest, Sha512};

use crate::config::Config;
use crate::exec::capture_stdout;

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn default_id() -> String {
    format!("{}-{}", Local::now().format("%Y%m%d-%H%M%S"), random_hex(2))
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn now_iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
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

fn bad_size(size: &str) -> anyhow::Error {
    anyhow!("bad size '{size}' (use 512M, 4G, ...)")
}

/// Every TCP port currently listening on the host.
///
/// `ss` is optional; when it is missing this returns an empty list and libvirt
/// is left to reject a colliding forward at start time.
pub fn ports_in_use() -> Vec<u16> {
    let out = match Command::new("ss").args(["-ltn"]).output() {
        Ok(out) => out,
        Err(_) => return Vec::new(),
    };
    let mut ports: Vec<u16> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().nth(3))
        .filter_map(port_of)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn port_of(address: &str) -> Option<u16> {
    let index = address.rfind(':').or_else(|| address.rfind('.'))?;
    address[index + 1..].parse().ok()
}

pub fn verify_sha512(path: &Path, expected: &str) -> Result<()> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .with_context(|| format!("read {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let got = hex::encode(hasher.finalize());
    if got != expected.to_ascii_lowercase() {
        bail!(
            "sha512 mismatch for {}: expected {}, got {}",
            path.display(),
            expected,
            got
        );
    }
    Ok(())
}

pub fn qemu_img_is_qcow2(path: &Path) -> Result<bool> {
    let mut cmd = Command::new("qemu-img");
    cmd.args(["info", "--output=json"]).arg(path);
    let text = capture_stdout(cmd)?;
    let info: serde_json::Value =
        serde_json::from_str(&text).context("qemu-img info returned invalid JSON")?;
    Ok(info.get("format").and_then(|value| value.as_str()) == Some("qcow2"))
}

/// Remove every block that `skybox vm` manages, leaving the human's config.
///
/// Blocks are marked by a `# >>> opencode-vm…` / `# <<< opencode-vm…` pair.
/// The prefix covers both the per-run blocks and the legacy single block, so
/// upgrades do not leave a stale `Host vm` behind.
pub fn strip_managed(text: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for line in text.lines() {
        if line.starts_with("# >>> opencode-vm") {
            skip = true;
            continue;
        }
        if line.starts_with("# <<< opencode-vm") {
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
        Err(anyhow!(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_parsed_in_mib() {
        assert_eq!(to_mb("4G").unwrap(), 4096);
        assert_eq!(to_mb("512M").unwrap(), 512);
        assert_eq!(to_mb("2048K").unwrap(), 2);
        assert_eq!(to_mb("1024").unwrap(), 1024);
        assert!(to_mb("4T").is_err());
        assert!(to_mb("").is_err());
    }

    #[test]
    fn ids_are_restricted() {
        assert!(valid_id("20261103-223000-ab"));
        assert!(!valid_id(""));
        assert!(!valid_id("-leading"));
        assert!(!valid_id("has space"));
        assert!(!valid_id(&"a".repeat(49)));
    }

    #[test]
    fn managed_blocks_are_removed_and_other_lines_kept() {
        let text = concat!(
            "Host other\n",
            "    User me\n",
            "# >>> opencode-vm:run:a >>>\n",
            "Host vm-a\n",
            "# <<< opencode-vm:run:a <<<\n",
            "# >>> opencode-vm:latest >>>\n",
            "Host vm\n",
            "# <<< opencode-vm:latest <<<\n",
            "# >>> opencode-vm >>>\n",
            "Host vm\n",
            "# <<< opencode-vm <<<\n",
            "Host last\n",
        );
        assert_eq!(strip_managed(text), "Host other\n    User me\nHost last\n");
    }

    #[test]
    fn address_ports_are_parsed() {
        assert_eq!(port_of("127.0.0.1:4097"), Some(4097));
        assert_eq!(port_of("[::]:4097"), Some(4097));
        assert_eq!(port_of("[::1]:4097"), Some(4097));
        assert_eq!(port_of("0.0.0.0:*"), None);
    }
}
