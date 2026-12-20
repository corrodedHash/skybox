//! Built-in agent harness descriptors.
//!
//! One descriptor owns everything harness-specific in the launcher: the
//! binary/argv, the shared agent layer layout and bootstrap files, the
//! container mount targets and placeholders, harness environment variables,
//! and the suggested built-in image. The container boundary itself remains
//! harness-neutral.

use std::ffi::OsString;
use std::path::Path;

pub const DEFAULT_HARNESS: &str = "opencode";
pub const CONTAINER_MCP_PATH: &str = "/usr/local/bin/skybox-mcp";

pub const GLOBAL_AGENTS_MD: &str = "# Global agent instructions\n\n\
    Edit this file on the host; it is mounted read-only into every skybox session.\n";

const OPENCODE_CONFIG_JSON: &str = r#"{
  "mcp": {
    "servers": {
      "skybox": {
        "type": "local",
        "command": [
          "/usr/local/bin/skybox-mcp"
        ]
      }
    }
  }
}
"#;

const PI_MCP_JSON: &str = r#"{
  "mcpServers": {
    "skybox": {
      "command": "/usr/local/bin/skybox-mcp"
    }
  }
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedFile {
    /// Path relative to `$XDG_DATA_HOME/skybox/agent`.
    pub path: &'static str,
    /// Initial content when the file is missing; existing files are kept.
    pub initial: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedMount {
    /// Host path relative to `$XDG_DATA_HOME/skybox/agent`.
    pub host_rel: &'static str,
    /// Container path relative to the container `$HOME`.
    pub target_rel: &'static str,
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnvSpec {
    pub key: &'static str,
    /// Value is `<container-home>/<home_rel>`.
    pub home_rel: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Harness {
    pub name: &'static str,
    pub binary: &'static str,
    /// Built-in image name that provides this harness binary.
    pub suggested_image: &'static str,
    /// Directories under the shared agent root to create.
    pub shared_dirs: &'static [&'static str],
    /// Files under the shared agent root to bootstrap.
    pub shared_files: &'static [SharedFile],
    /// Mounts derived from the shared agent root into the container home.
    pub mounts: &'static [SharedMount],
    /// Session-home directories that must exist as mount targets.
    pub placeholder_dirs: &'static [&'static str],
    /// Session-home files that must exist as mount targets.
    pub placeholder_files: &'static [&'static str],
    /// Harness-specific container environment computed from the container home.
    pub env: &'static [EnvSpec],
}

impl Harness {
    /// Build the in-container argv. With no arguments the harness CLI gets
    /// `--help`, matching the explicit agent-side CLI behavior.
    pub fn command(&self, args: &[OsString]) -> Vec<OsString> {
        let mut command: Vec<OsString> = vec![self.binary.into()];
        if args.is_empty() {
            command.push("--help".into());
        } else {
            command.extend(args.iter().cloned());
        }
        command
    }

    /// Chat launch argv inside an already-running session container.
    pub fn chat_command(&self) -> Vec<OsString> {
        vec![self.binary.into()]
    }
}

pub static OPENCODE: Harness = Harness {
    name: "opencode",
    binary: "opencode",
    suggested_image: "default",
    shared_dirs: &["config/opencode", "opencode"],
    shared_files: &[
        SharedFile {
            path: "config/opencode/opencode.json",
            initial: OPENCODE_CONFIG_JSON,
        },
        SharedFile {
            path: "config/opencode/AGENTS.md",
            initial: GLOBAL_AGENTS_MD,
        },
        SharedFile {
            path: "opencode/auth.json",
            initial: "{}\n",
        },
    ],
    mounts: &[
        SharedMount {
            host_rel: "config/opencode",
            target_rel: ".config/opencode",
            read_only: false,
        },
        SharedMount {
            host_rel: "opencode/auth.json",
            target_rel: ".local/share/opencode/auth.json",
            read_only: false,
        },
        SharedMount {
            host_rel: "config/opencode/AGENTS.md",
            target_rel: ".config/opencode/AGENTS.md",
            read_only: true,
        },
    ],
    placeholder_dirs: &[".config/opencode", ".local/share/opencode"],
    placeholder_files: &[
        ".local/share/opencode/auth.json",
        ".config/opencode/AGENTS.md",
    ],
    env: &[],
};

pub static PI: Harness = Harness {
    name: "pi",
    binary: "pi",
    suggested_image: "pi",
    shared_dirs: &["pi"],
    shared_files: &[
        SharedFile {
            path: "pi/mcp.json",
            initial: PI_MCP_JSON,
        },
        SharedFile {
            path: "pi/auth.json",
            initial: "{}\n",
        },
        SharedFile {
            path: "pi/AGENTS.md",
            initial: GLOBAL_AGENTS_MD,
        },
    ],
    mounts: &[
        SharedMount {
            host_rel: "pi",
            target_rel: ".pi/agent",
            read_only: false,
        },
        SharedMount {
            host_rel: "pi/AGENTS.md",
            target_rel: ".pi/agent/AGENTS.md",
            read_only: true,
        },
    ],
    placeholder_dirs: &[".pi/agent", ".local/share/pi/sessions"],
    placeholder_files: &[".pi/agent/AGENTS.md"],
    env: &[EnvSpec {
        key: "PI_CODING_AGENT_SESSION_DIR",
        home_rel: ".local/share/pi/sessions",
    }],
};

const ALL: &[&Harness] = &[&OPENCODE, &PI];

#[allow(dead_code)]
pub fn all() -> &'static [&'static Harness] {
    ALL
}

pub fn names() -> String {
    ALL.iter()
        .map(|harness| harness.name)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn get(name: &str) -> Option<&'static Harness> {
    ALL.iter().copied().find(|harness| harness.name == name)
}

pub fn validate_name(name: &str) -> Result<&'static Harness, String> {
    get(name).ok_or_else(|| {
        format!(
            "unknown harness `{name}` — built-in harnesses are {}",
            names()
        )
    })
}

impl Harness {
    pub fn environment(&self, home: &Path) -> Vec<(String, String)> {
        self.env
            .iter()
            .map(|spec| {
                (
                    spec.key.to_owned(),
                    home.join(spec.home_rel).display().to_string(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_descriptor_preserves_existing_layout_and_commands() {
        let harness = get("opencode").unwrap();
        assert_eq!(harness, &OPENCODE);
        assert_eq!(harness.binary, "opencode");
        assert_eq!(harness.suggested_image, "default");
        assert_eq!(
            harness.command(&[]),
            vec![OsString::from("opencode"), OsString::from("--help")]
        );
        assert_eq!(
            harness.command(&[OsString::from("mcp"), OsString::from("list")]),
            vec![
                OsString::from("opencode"),
                OsString::from("mcp"),
                OsString::from("list")
            ]
        );
        assert_eq!(harness.chat_command(), vec![OsString::from("opencode")]);
        assert!(harness.env.is_empty());
        assert_eq!(
            harness
                .mounts
                .iter()
                .map(|mount| (mount.host_rel, mount.target_rel, mount.read_only))
                .collect::<Vec<_>>(),
            vec![
                ("config/opencode", ".config/opencode", false),
                (
                    "opencode/auth.json",
                    ".local/share/opencode/auth.json",
                    false
                ),
                (
                    "config/opencode/AGENTS.md",
                    ".config/opencode/AGENTS.md",
                    true
                ),
            ]
        );
        assert_eq!(
            harness.placeholder_dirs,
            &[".config/opencode", ".local/share/opencode"]
        );
        assert_eq!(
            harness.placeholder_files,
            &[
                ".local/share/opencode/auth.json",
                ".config/opencode/AGENTS.md"
            ]
        );
    }

    #[test]
    fn pi_descriptor_owns_shared_layer_mounts_env_and_command() {
        let harness = get("pi").unwrap();
        assert_eq!(harness.binary, "pi");
        assert_eq!(harness.suggested_image, "pi");
        assert_eq!(
            harness
                .mounts
                .iter()
                .map(|mount| (mount.host_rel, mount.target_rel, mount.read_only))
                .collect::<Vec<_>>(),
            vec![
                ("pi", ".pi/agent", false),
                ("pi/AGENTS.md", ".pi/agent/AGENTS.md", true),
            ]
        );
        let env = harness.environment(Path::new("/data/session/home"));
        assert_eq!(
            env,
            vec![(
                "PI_CODING_AGENT_SESSION_DIR".to_owned(),
                "/data/session/home/.local/share/pi/sessions".to_owned()
            )]
        );
        assert_eq!(
            harness.command(&[OsString::from("--version")]),
            vec![OsString::from("pi"), OsString::from("--version")]
        );
        assert_eq!(
            harness.command(&[]),
            vec![OsString::from("pi"), OsString::from("--help")]
        );
    }

    #[test]
    fn registry_lists_builtins_and_rejects_unknown_names() {
        assert_eq!(names(), "opencode, pi");
        assert!(all().contains(&&OPENCODE));
        assert!(all().contains(&&PI));
        assert!(get("nope").is_none());
        let error = validate_name("Opencode").unwrap_err();
        assert!(error.contains("unknown harness"), "{error}");
        assert!(error.contains("opencode, pi"), "{error}");
    }
}
