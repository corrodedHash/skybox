//! `/proc/self/mountinfo` parsing.
//!
//! The kernel escapes space, tab, newline and backslash in paths as `\040`,
//! `\011`, `\012` and `\134`. The allowlist is only as trustworthy as this
//! parse, so it is a separate, tested step.

use std::io;
use std::path::{Path, PathBuf};

/// One line of `/proc/self/mountinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// `major:minor` of the mounted device.
    pub dev: String,
    /// Path of the mount root inside the filesystem, unescaped.
    pub root: PathBuf,
    /// Where the mount is attached, unescaped.
    pub mountpoint: PathBuf,
    pub fstype: String,
    /// The filesystem source (`/dev/...`, `none`, ...), unescaped.
    pub source: String,
    /// The per-mount options (`left[5]`), split on commas.
    pub options: Vec<String>,
    /// The optional fields between the options and the ` - ` separator.
    pub optional: Vec<String>,
}

impl Mount {
    /// An idmapped mount is the export marker: `skybox` creates one, and the
    /// agent cannot.
    pub fn idmapped(&self) -> bool {
        self.options.iter().any(|option| option == "idmapped")
            || self.optional.iter().any(|option| option == "idmapped")
    }
}

/// Unescape the octal sequences the kernel uses in mountinfo paths.
fn unescape_mountinfo(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
                let code = digits
                    .iter()
                    .fold(0_u32, |acc, byte| acc * 8 + u32::from(byte - b'0'));
                if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                    index += 4;
                    continue;
                }
            }
        }
        // `value[index..]` starts at a UTF-8 boundary because every skipped
        // byte above is ASCII.
        let ch = value[index..]
            .chars()
            .next()
            .expect("index is inside the string");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Parse mountinfo text. Malformed lines are skipped, as in the Python
/// bridge: a line we cannot understand is not evidence for an export.
pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    let mut mounts = Vec::new();
    for raw in text.lines() {
        if raw.trim().is_empty() {
            continue;
        }
        let Some((before, after)) = raw.split_once(" - ") else {
            continue;
        };
        let left: Vec<&str> = before.split_whitespace().collect();
        let right: Vec<&str> = after.split_whitespace().collect();
        if left.len() < 6 || right.len() < 2 {
            continue;
        }
        mounts.push(Mount {
            dev: left[2].to_owned(),
            root: PathBuf::from(unescape_mountinfo(left[3])),
            mountpoint: PathBuf::from(unescape_mountinfo(left[4])),
            fstype: right[0].to_owned(),
            source: unescape_mountinfo(right[1]),
            options: left[5].split(',').map(str::to_owned).collect(),
            optional: left[6..].iter().map(|field| (*field).to_owned()).collect(),
        });
    }
    mounts
}

/// Read and parse a mountinfo file. The bridge passes
/// [`DEFAULT_MOUNTINFO`](crate::mountinfo::DEFAULT_MOUNTINFO); tests pass a
/// fixture.
pub fn read_mountinfo(path: &Path) -> io::Result<Vec<Mount>> {
    let bytes = std::fs::read(path)?;
    Ok(parse_mountinfo(&String::from_utf8_lossy(&bytes)))
}

/// The live mount table.
pub const DEFAULT_MOUNTINFO: &str = "/proc/self/mountinfo";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_escaped_paths_and_idmapped() {
        let text = concat!(
            "1 0 0:1 /home /tmp/home rw - btrfs /dev/x rw\n",
            "2 1 0:1 /home/a\\040b /tmp/coding/a\\040b ",
            "rw,idmapped - btrfs /dev/x rw\n",
        );
        let mounts = parse_mountinfo(text);
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].root, PathBuf::from("/home"));
        assert_eq!(mounts[1].root, PathBuf::from("/home/a b"));
        assert_eq!(mounts[1].mountpoint, PathBuf::from("/tmp/coding/a b"));
        assert!(mounts[1].idmapped());
        assert!(!mounts[0].idmapped());
    }

    #[test]
    fn detects_idmapped_in_the_optional_fields() {
        let text = "3 1 0:1 /home/c /tmp/coding/c rw shared:2 idmapped - btrfs /dev/x rw\n";
        let mounts = parse_mountinfo(text);
        assert_eq!(mounts.len(), 1);
        assert!(mounts[0].idmapped());
        assert_eq!(mounts[0].optional, vec!["shared:2", "idmapped"]);
    }

    #[test]
    fn unescapes_backslash_and_tab() {
        let text = "4 1 0:1 /a\\134b /c\\011d rw - tmpfs none rw\n";
        let mounts = parse_mountinfo(text);
        assert_eq!(mounts[0].root, PathBuf::from("/a\\b"));
        assert_eq!(mounts[0].mountpoint, PathBuf::from("/c\td"));
    }

    #[test]
    fn skips_malformed_lines() {
        let text = "not a mount\n1 0 0:1 /a /b rw\n\n";
        assert!(parse_mountinfo(text).is_empty());
    }

    #[test]
    fn reads_a_fixture_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mountinfo");
        std::fs::write(
            &path,
            "2 1 0:1 /home/a /tmp/coding/a rw,idmapped - btrfs /dev/x rw\n",
        )
        .unwrap();
        let mounts = read_mountinfo(&path).unwrap();
        assert_eq!(mounts.len(), 1);
        assert!(mounts[0].idmapped());
    }
}
