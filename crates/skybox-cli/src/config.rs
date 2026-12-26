//! Skybox user configuration: `$XDG_CONFIG_HOME/skybox/config.json`.
//!
//! Schema:
//! ```json
//! {
//!   "default_image": "default",
//!   "projects": { "/abs/project/tree": "rust" },
//!   "images": {
//!     "rust": {
//!       "containerfile": "/abs/images/rust/Containerfile",
//!       "context": "/abs/images/rust"
//!     },
//!     "node": { "image": "docker.io/library/node:24-bookworm-slim" }
//!   },
//!   "network": "open",
//!   "host_loopback_ports": [11434]
//! }
//! ```
//!
//! Image definitions and strict conventional discovery under
//! `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile` are handled by
//! `images`; every image name and path is validated before any session state
//! or container is touched.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::images::{self, ImageDefinition, BUILTIN_DEFAULT, BUILTIN_IMAGES};
use crate::paths::{parse_absolute_path, Paths};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkMode {
    Open,
    HostOnly,
}

impl NetworkMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "open" => Ok(Self::Open),
            "host-only" => Ok(Self::HostOnly),
            other => Err(format!(
                "unknown network mode `{other}` — use `open` or `host-only`"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::HostOnly => "host-only",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkPolicy {
    pub mode: NetworkMode,
    pub host_loopback_ports: Vec<u16>,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self {
            mode: NetworkMode::Open,
            host_loopback_ports: Vec::new(),
        }
    }
}

pub fn parse_host_port_text(text: &str) -> Result<u16, String> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!(
            "invalid host port `{text}` — must be an integer in 1..=65535"
        ));
    }
    let port: u32 = text
        .parse()
        .map_err(|_| format!("invalid host port `{text}` — must be an integer in 1..=65535"))?;
    if port == 0 || port > u16::MAX as u32 {
        return Err(format!("host port `{text}` is out of range 1..=65535"));
    }
    Ok(port as u16)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub default_image: String,
    pub projects: Vec<(PathBuf, String)>,
    pub images: BTreeMap<String, ImageDefinition>,
    pub network: NetworkPolicy,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_image: BUILTIN_DEFAULT.to_owned(),
            projects: Vec::new(),
            images: BTreeMap::new(),
            network: NetworkPolicy::default(),
        }
    }
}

impl Config {
    pub fn network_policy(&self) -> NetworkPolicy {
        self.network.clone()
    }

    /// Load and validate the config file. A missing file means default config,
    /// but conventional image directories are still discovered.
    pub fn load(paths: &Paths) -> Result<Self, String> {
        let path = paths.config_file();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            Err(error) => {
                return Err(format!(
                    "could not read skybox config {}: {error}",
                    path.display()
                ))
            }
        };
        Self::parse_for_paths(&text, paths)
            .map_err(|error| format!("invalid skybox config {}: {error}", path.display()))
    }

    /// Parse and validate a config document using the same rules as session
    /// launch, including strict discovery under the user images directory.
    pub fn parse_for_paths(text: &str, paths: &Paths) -> Result<Self, String> {
        Self::parse_with_images_dir(text, Some(&paths.user_images_dir()))
    }

    /// Parse and validate a config document without conventional image
    /// discovery (used by unit tests).
    #[cfg(test)]
    pub fn parse(text: &str) -> Result<Self, String> {
        Self::parse_with_images_dir(text, None)
    }

    fn parse_with_images_dir(text: &str, user_images_dir: Option<&Path>) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
        let Some(object) = value.as_object() else {
            return Err("expected a JSON object".to_owned());
        };
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "default_image" | "projects" | "images" | "network" | "host_loopback_ports"
            ) {
                return Err(format!("unknown field `{key}`"));
            }
        }

        let network_mode = match object.get("network") {
            None | Some(Value::Null) => NetworkMode::Open,
            Some(Value::String(value)) => NetworkMode::parse(value)?,
            Some(_) => return Err("`network` must be a string (`open` or `host-only`)".to_owned()),
        };

        let mut host_loopback_ports = Vec::new();
        match object.get("host_loopback_ports") {
            None | Some(Value::Null) => {}
            Some(Value::Array(entries)) => {
                for entry in entries {
                    let Some(number) = entry.as_i64() else {
                        return Err(
                            "`host_loopback_ports` entries must be integers between 1 and 65535"
                                .to_owned(),
                        );
                    };
                    if !(1..=65535).contains(&number) {
                        return Err(format!(
                            "host loopback port {number} is out of range 1..=65535"
                        ));
                    }
                    let port = number as u16;
                    if host_loopback_ports.contains(&port) {
                        return Err(format!("duplicate host loopback port {port}"));
                    }
                    host_loopback_ports.push(port);
                }
            }
            Some(_) => return Err("`host_loopback_ports` must be an array".to_owned()),
        }

        let mut images_map = BTreeMap::new();
        if let Some(images_value) = object.get("images") {
            let Some(images_object) = images_value.as_object() else {
                return Err("`images` must be an object".to_owned());
            };
            for (name, spec) in images_object {
                let definition = images::parse_configured_image(name, spec)?;
                images_map.insert(name.clone(), definition);
            }
        }

        if let Some(images_dir) = user_images_dir {
            images::discover_images(&mut images_map, images_dir)?;
        }

        let mut projects = Vec::new();
        if let Some(projects_value) = object.get("projects") {
            let Some(projects_object) = projects_value.as_object() else {
                return Err("`projects` must be an object".to_owned());
            };
            for (prefix, image) in projects_object {
                let Some(image) = image.as_str() else {
                    return Err(format!(
                        "project entry `{prefix}` must name an image string"
                    ));
                };
                images::validate_image_name(image)?;
                let prefix = parse_absolute_path(prefix, "project path")?;
                if projects
                    .iter()
                    .any(|(existing, _): &(PathBuf, String)| *existing == prefix)
                {
                    return Err(format!(
                        "duplicate project path prefix `{}`",
                        prefix.display()
                    ));
                }
                projects.push((prefix, image.to_owned()));
            }
        }

        let default_image = match object.get("default_image") {
            None | Some(Value::Null) => BUILTIN_DEFAULT.to_owned(),
            Some(Value::String(name)) => {
                images::validate_image_name(name)?;
                name.clone()
            }
            Some(_) => return Err("`default_image` must be a string".to_owned()),
        };

        let config = Self {
            default_image,
            projects,
            images: images_map,
            network: NetworkPolicy {
                mode: network_mode,
                host_loopback_ports,
            },
        };

        config.validate_image_name(&config.default_image)?;
        for (prefix, image) in &config.projects {
            config.validate_image_name(image).map_err(|error| {
                format!(
                    "project path `{}` selects an unknown image: {error}",
                    prefix.display()
                )
            })?;
        }
        Ok(config)
    }

    pub fn validate_image_name(&self, name: &str) -> Result<(), String> {
        images::validate_image_name(name)?;
        if BUILTIN_IMAGES.contains(&name) || self.images.contains_key(name) {
            Ok(())
        } else {
            Err(format!(
                "unknown image `{name}` — define it under `images` in config.json, create \
                 $XDG_CONFIG_HOME/skybox/images/{name}/Containerfile, or use a built-in image ({})",
                BUILTIN_IMAGES.join(", ")
            ))
        }
    }

    pub fn image_definition(&self, name: &str) -> Option<ImageDefinition> {
        if name == BUILTIN_DEFAULT {
            return Some(ImageDefinition::BuiltinDefault);
        }
        self.images.get(name).cloned()
    }

    /// Project-tree image selection: longest matching absolute path prefix;
    /// otherwise the configured default image.
    pub fn select_project_image(&self, project: &Path) -> String {
        let project = crate::paths::normalize_or_canonical(project);
        let mut best: Option<(usize, &str)> = None;
        for (prefix, image) in &self.projects {
            if skybox_policy::path_is_under(&project, prefix) {
                let length = prefix.as_os_str().len();
                if best.is_none_or(|(best_length, _)| length > best_length) {
                    best = Some((length, image));
                }
            }
        }
        best.map(|(_, image)| image.to_owned())
            .unwrap_or_else(|| self.default_image.clone())
    }

    /// Precedence: explicit/session override, project tree selection, default.
    pub fn resolve_name(
        &self,
        override_name: Option<&str>,
        project: &Path,
    ) -> Result<String, String> {
        let name = match override_name {
            Some(name) => name.to_owned(),
            None => self.select_project_image(project),
        };
        self.validate_image_name(&name)?;
        Ok(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::local_image_tag;

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn default_config_uses_builtin_default() {
        let config = Config::default();
        assert_eq!(config.default_image, "default");
        assert_eq!(
            config.resolve_name(None, Path::new("/work/p")).unwrap(),
            "default"
        );
        assert_eq!(
            config.image_definition("default"),
            Some(ImageDefinition::BuiltinDefault)
        );
    }

    #[test]
    fn missing_config_file_is_defaults_and_config_location_follows_xdg() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let paths = Paths::from_lookup(
            |name| match name {
                "HOME" => Some(home.as_os_str().to_owned()),
                "XDG_CONFIG_HOME" => Some(temp.path().join("cfg").into_os_string()),
                _ => None,
            },
            1000,
            temp.path(),
            None,
        )
        .unwrap();
        assert_eq!(Config::load(&paths).unwrap(), Config::default());
        write_file(
            &paths.config_file(),
            r#"{"default_image":"default","projects":{},"images":{}}"#,
        );
        assert_eq!(Config::load(&paths).unwrap(), Config::default());
    }

    #[test]
    fn documented_example_parses_and_longest_prefix_wins() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("work/rust");
        let subdir = project.join("crates/a");
        let context = temp.path().join("images/rust");
        fs::create_dir_all(&subdir).unwrap();
        fs::create_dir_all(&context).unwrap();
        let containerfile = context.join("Containerfile");
        write_file(&containerfile, "FROM scratch\n");
        let text = format!(
            r#"{{
              "default_image": "default",
              "projects": {{
                "{}": "rust",
                "{}": "rust"
              }},
              "images": {{
                "rust": {{
                  "containerfile": "{}",
                  "context": "{}"
                }},
                "node": {{ "image": "docker.io/library/node:24-bookworm-slim" }},
                "alias": "docker.io/library/archlinux:base"
              }}
            }}"#,
            temp.path().join("work").display(),
            project.display(),
            containerfile.display(),
            context.display()
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.select_project_image(&subdir), "rust");
        assert_eq!(config.resolve_name(None, &subdir).unwrap(), "rust");
        assert_eq!(config.resolve_name(Some("node"), &subdir).unwrap(), "node");
        assert_eq!(
            config.image_definition("node").unwrap(),
            ImageDefinition::Prebuilt {
                reference: "docker.io/library/node:24-bookworm-slim".to_owned()
            }
        );
        assert_eq!(
            local_image_tag("rust", "1.2.3"),
            "localhost/skybox/rust:1.2.3"
        );
    }

    #[test]
    fn longest_prefix_is_component_wise_not_string_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("src");
        let other = temp.path().join("src-other");
        let project = root.join("sub");
        let unrelated = other.join("thing");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&unrelated).unwrap();
        let text = format!(
            r#"{{"projects":{{"{}":"default","{}":"rust"}},"images":{{"rust":"docker.io/library/rust:1"}}}}"#,
            root.display(),
            project.display()
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.select_project_image(&project), "rust");
        // `/src-other` must not match `/src`.
        assert_eq!(config.select_project_image(&unrelated), "default");
    }

    #[test]
    fn invalid_schemas_are_rejected_with_actionable_errors() {
        let temp = tempfile::tempdir().unwrap();
        let cases = [
            ("not json", "invalid JSON"),
            ("[]", "expected a JSON object"),
            (r#"{"extra":1}"#, "unknown field"),
            (r#"{"default_image":"nope"}"#, "unknown image"),
            (r#"{"images":{"default":"x"}}"#, "reserved"),
            (r#"{"images":{"bad name":"x"}}"#, "invalid image name"),
            (r#"{"images":{"Bad":"x"}}"#, "invalid image name"),
            (r#"{"images":{"x":{}}}"#, "must define either"),
            (r#"{"images":{"x":{"image":""}}}"#, "empty image reference"),
            (r#"{"images":{"x":{"image":"-bad"}}}"#, "must not start"),
            (r#"{"images":{"x":{"image":"a b"}}}"#, "whitespace"),
            (
                r#"{"images":{"x":{"containerfile":"/no/such","context":"/tmp"}}}"#,
                "not readable",
            ),
            (
                r#"{"images":{"x":{"containerfile":"relative","context":"/tmp"}}}"#,
                "absolute",
            ),
            (r#"{"projects":{"relative":"default"}}"#, "absolute"),
            (r#"{"projects":{"/a":"missing"}}"#, "unknown image"),
            (r#"{"projects":{"/a/../b":"default"}}"#, "must not contain"),
            (
                r#"{"default_image":"default","projects":{"/a":1}}"#,
                "image string",
            ),
        ];
        for (text, needle) in cases {
            let error = Config::parse(text).unwrap_err();
            assert!(error.contains(needle), "{text}: {error}");
        }
        let context = temp.path();
        let file = context.join("C");
        fs::write(&file, "x").unwrap();
        let text = format!(
            r#"{{"images":{{"x":{{"containerfile":"{}","context":"{}"}}}}}}"#,
            file.display(),
            context.display()
        );
        assert!(Config::parse(&text).is_ok());
    }

    #[test]
    fn directory_discovery_coexists_with_config_and_resolves_projects() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("config/skybox/images");
        let rust_dir = root.join("rust");
        fs::create_dir_all(&rust_dir).unwrap();
        let containerfile = rust_dir.join("Containerfile");
        write_file(
            &containerfile,
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        );
        write_file(&rust_dir.join("config.toml"), "x = 1\n");
        let project = temp.path().join("work/rust");
        fs::create_dir_all(&project).unwrap();
        let text = format!(
            r#"{{"projects":{{"{}":"rust"}},"images":{{"node":"docker.io/library/node:24"}}}}"#,
            project.parent().unwrap().display()
        );
        let config = Config::parse_with_images_dir(&text, Some(&root)).unwrap();
        assert_eq!(config.resolve_name(None, &project).unwrap(), "rust");
        assert_eq!(
            config.image_definition("rust").unwrap(),
            ImageDefinition::Containerfile {
                containerfile,
                context: rust_dir,
            }
        );
        assert_eq!(
            config.image_definition("node").unwrap(),
            ImageDefinition::Prebuilt {
                reference: "docker.io/library/node:24".to_owned()
            }
        );
    }

    #[test]
    fn directory_discovery_rejects_conflict_with_config_definition() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("images");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(root.join("rust")).unwrap();
        write_file(&root.join("rust/Containerfile"), "FROM scratch\n");
        let context = root.join("rust");
        let error = Config::parse_with_images_dir(
            &format!(
                r#"{{"images":{{"rust":{{"containerfile":"{}","context":"{}"}}}}}}"#,
                root.join("rust/Containerfile").display(),
                context.display()
            ),
            Some(&root),
        )
        .unwrap_err();
        assert!(error.contains("defined both"), "{error}");
    }

    #[test]
    fn wrong_types_in_projects_and_images_are_rejected() {
        assert!(Config::parse(r#"{"images":[]}"#)
            .unwrap_err()
            .contains("object"));
        assert!(Config::parse(r#"{"projects":[]}"#)
            .unwrap_err()
            .contains("object"));
        assert!(Config::parse(r#"{"default_image":3}"#)
            .unwrap_err()
            .contains("string"));
        assert!(Config::parse(r#"{"images":{"x":1}}"#)
            .unwrap_err()
            .contains("string reference or an object"));
    }

    #[test]
    fn network_defaults_to_open_and_parses_host_only_with_unique_ports() {
        let default = Config::parse("{}").unwrap();
        assert_eq!(default.network, NetworkPolicy::default());
        assert_eq!(default.network.mode, NetworkMode::Open);
        assert!(default.network.host_loopback_ports.is_empty());

        let config =
            Config::parse(r#"{"network":"host-only","host_loopback_ports":[11434,8080]}"#).unwrap();
        assert_eq!(config.network.mode, NetworkMode::HostOnly);
        assert_eq!(config.network.host_loopback_ports, vec![11434, 8080]);

        let explicit = Config::parse(r#"{"network":"open","host_loopback_ports":[]}"#).unwrap();
        assert_eq!(explicit.network.mode, NetworkMode::Open);
        assert!(explicit.network.host_loopback_ports.is_empty());
    }

    #[test]
    fn invalid_network_modes_and_host_ports_are_rejected() {
        let cases = [
            (r#"{"network":"lan"}"#, "unknown network mode `lan`"),
            (r#"{"network":true}"#, "must be a string"),
            (r#"{"host_loopback_ports":"11434"}"#, "must be an array"),
            (r#"{"host_loopback_ports":[0]}"#, "out of range"),
            (r#"{"host_loopback_ports":[65536]}"#, "out of range"),
            (r#"{"host_loopback_ports":[-1]}"#, "out of range"),
            (r#"{"host_loopback_ports":[1.5]}"#, "integer"),
            (r#"{"host_loopback_ports":["11434"]}"#, "integer"),
            (
                r#"{"network":"host-only","host_loopback_ports":[11434,11434]}"#,
                "duplicate host loopback port 11434",
            ),
            (
                r#"{"network":"host-only","extra":1}"#,
                "unknown field `extra`",
            ),
        ];
        for (text, needle) in cases {
            let error = Config::parse(text).unwrap_err();
            assert!(error.contains(needle), "{text}: {error}");
        }
        for text in ["0", "65536", "abc", "1.5", ""] {
            assert!(
                parse_host_port_text(text).is_err(),
                "{text:?} must be refused"
            );
        }
        assert_eq!(parse_host_port_text("11434").unwrap(), 11434);
    }
}
