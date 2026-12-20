//! Compile-time install layout.
//!
//! Default paths are derived from the install prefix compiled into the binary
//! through `SKYBOX_PREFIX` (an unset or empty prefix defaults to `/usr`, the
//! Arch package layout). Distributions that install elsewhere can build with
//! their own prefix instead of relying on runtime overrides.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

/// Default install prefix when `SKYBOX_PREFIX` is unset or empty at build time.
pub const DEFAULT_PREFIX: &str = "/usr";

const COMPILED_PREFIX: Option<&str> = option_env!("SKYBOX_PREFIX");

const EFFECTIVE_PREFIX: &str = match COMPILED_PREFIX {
    Some(value) if !value.is_empty() => value,
    _ => DEFAULT_PREFIX,
};

/// An install prefix must be absolute and free of `.`/`..` components so
/// derived paths never depend on the process working directory.
const fn valid_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes[0] != b'/' {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index] == b'/' {
            index += 1;
        }
        let start = index;
        while index < bytes.len() && bytes[index] != b'/' {
            index += 1;
        }
        let length = index - start;
        if (length == 1 && bytes[start] == b'.')
            || (length == 2 && bytes[start] == b'.' && bytes[start + 1] == b'.')
        {
            return false;
        }
    }
    true
}

const _: () = assert!(
    valid_prefix(EFFECTIVE_PREFIX),
    "SKYBOX_PREFIX must be an absolute path without `.` or `..` components"
);

/// Paths installed relative to one prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallLayout {
    prefix: PathBuf,
}

impl InstallLayout {
    /// Build a layout for an explicit valid prefix; pure, for tests.
    pub fn from_prefix(prefix: &str) -> Result<Self, String> {
        if !valid_prefix(prefix) {
            return Err(format!(
                "install prefix `{prefix}` must be an absolute path without `.` or `..` components"
            ));
        }
        Ok(Self {
            prefix: PathBuf::from(prefix),
        })
    }

    /// The layout compiled into this binary from `SKYBOX_PREFIX` (default
    /// `/usr`).
    pub fn compiled() -> Self {
        Self::from_prefix(EFFECTIVE_PREFIX)
            .expect("compile-time SKYBOX_PREFIX is validated by the assertion above")
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.prefix.join("bin")
    }

    pub fn binary_path(&self, name: &str) -> PathBuf {
        self.bin_dir().join(name)
    }

    pub fn skybox_bridge_binary(&self) -> PathBuf {
        self.binary_path("skybox-bridge")
    }

    pub fn skybox_mcp_binary(&self) -> PathBuf {
        self.binary_path("skybox-mcp")
    }

    pub fn skybox_vm_binary(&self) -> PathBuf {
        self.binary_path("skybox-vm")
    }

    pub fn images_dir(&self) -> PathBuf {
        self.prefix.join("share/skybox/images")
    }
}

/// The install layout compiled into this binary.
pub fn layout() -> InstallLayout {
    InstallLayout::compiled()
}

/// Resolve a runtime developer/test override, treating an empty value as unset
/// and lazily falling back to the compiled default.
pub fn path_override_or(value: Option<OsString>, default: impl FnOnce() -> PathBuf) -> PathBuf {
    value
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default)
}

/// Resolve `var` from the environment as a developer/test path override,
/// otherwise use the compiled default.
pub fn env_path_override_or(var: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    path_override_or(env::var_os(var), default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_from_prefix_derives_all_binary_and_image_paths() {
        let usr = InstallLayout::from_prefix("/usr").unwrap();
        assert_eq!(usr.bin_dir(), PathBuf::from("/usr/bin"));
        assert_eq!(usr.binary_path("skybox"), PathBuf::from("/usr/bin/skybox"));
        assert_eq!(
            usr.skybox_bridge_binary(),
            PathBuf::from("/usr/bin/skybox-bridge")
        );
        assert_eq!(
            usr.skybox_mcp_binary(),
            PathBuf::from("/usr/bin/skybox-mcp")
        );
        assert_eq!(usr.skybox_vm_binary(), PathBuf::from("/usr/bin/skybox-vm"));
        assert_eq!(usr.images_dir(), PathBuf::from("/usr/share/skybox/images"));

        let store = InstallLayout::from_prefix("/nix/store/abc-skybox").unwrap();
        assert_eq!(
            store.binary_path("skybox"),
            PathBuf::from("/nix/store/abc-skybox/bin/skybox")
        );
        assert_eq!(
            store.skybox_bridge_binary(),
            PathBuf::from("/nix/store/abc-skybox/bin/skybox-bridge")
        );
        assert_eq!(
            store.skybox_mcp_binary(),
            PathBuf::from("/nix/store/abc-skybox/bin/skybox-mcp")
        );
        assert_eq!(
            store.skybox_vm_binary(),
            PathBuf::from("/nix/store/abc-skybox/bin/skybox-vm")
        );
        assert_eq!(
            store.images_dir(),
            PathBuf::from("/nix/store/abc-skybox/share/skybox/images")
        );
    }

    #[test]
    fn layout_rejects_relative_or_traversal_prefixes() {
        for invalid in ["", "usr", "./usr", "/usr/../opt", "/usr/./bin"] {
            assert!(
                InstallLayout::from_prefix(invalid).is_err(),
                "prefix `{invalid}` should be rejected"
            );
        }
        assert!(InstallLayout::from_prefix("/usr//local/").is_ok());
    }

    #[test]
    fn compiled_layout_uses_the_effective_compile_time_prefix() {
        let expected = PathBuf::from(EFFECTIVE_PREFIX);
        let layout = layout();
        assert_eq!(layout.bin_dir(), expected.join("bin"));
        assert_eq!(layout.images_dir(), expected.join("share/skybox/images"));
    }

    #[test]
    fn path_override_treats_empty_as_unset_and_prefers_non_empty() {
        let default = || PathBuf::from("/usr/bin/tool");
        assert_eq!(path_override_or(None, default), default());
        assert_eq!(path_override_or(Some(OsString::new()), default), default());
        assert_eq!(
            path_override_or(Some(OsString::from("/tmp/dev-tool")), default),
            PathBuf::from("/tmp/dev-tool")
        );
    }
}
