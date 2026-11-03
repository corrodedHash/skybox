use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;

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
    format!(
        "{}-{}",
        Local::now().format("%Y%m%d-%H%M%S"),
        random_hex(2)
    )
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn now_iso() -> String {
    Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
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
    fn managed_block_is_removed_and_other_lines_kept() {
        let text = "Host other\n    User me\n# >>> opencode-vm >>>\nHost vm\n# <<< opencode-vm <<<\nHost last\n";
        assert_eq!(strip_block(text), "Host other\n    User me\nHost last\n");
    }
}
