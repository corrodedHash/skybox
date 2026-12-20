//! Compile-time install layout.
//!
//! Default paths are derived from the install prefix compiled into the binary
//! through `SKYBOX_PREFIX` (an unset or empty prefix defaults to `/usr`, the
//! Arch package layout). Distributions that install elsewhere can build with
//! their own prefix instead of relying on runtime overrides.

use std::path::{Path, PathBuf};

/// Default install prefix when `SKYBOX_PREFIX` is unset or empty at build time.
pub const DEFAULT_PREFIX: &str = "/usr";

const COMPILED_PREFIX: Option<&str> = option_env!("SKYBOX_PREFIX");

/// Paths installed relative to one prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallLayout {
    prefix: PathBuf,
}

impl InstallLayout {
    /// Build a layout for an explicit prefix; pure, for tests and callers that
    /// need a non-compiled prefix.
    pub fn from_prefix(prefix: impl AsRef<Path>) -> Self {
        Self {
            prefix: prefix.as_ref().to_path_buf(),
        }
    }

    /// The layout compiled into this binary from `SKYBOX_PREFIX` (default
    /// `/usr`).
    pub fn compiled() -> Self {
        let prefix = COMPILED_PREFIX
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_PREFIX);
        Self::from_prefix(prefix)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_from_prefix_derives_all_binary_and_image_paths() {
        let usr = InstallLayout::from_prefix("/usr");
        assert_eq!(usr, InstallLayout::from_prefix("/usr"));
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

        let store = InstallLayout::from_prefix("/nix/store/abc-skybox");
        assert_eq!(store, InstallLayout::from_prefix("/nix/store/abc-skybox"));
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
    fn compiled_layout_uses_skybox_prefix_or_usr_default() {
        let expected = option_env!("SKYBOX_PREFIX")
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_PREFIX);
        assert_eq!(layout(), InstallLayout::from_prefix(expected));
        assert_eq!(InstallLayout::compiled(), layout());
    }
}
