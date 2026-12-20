//! Skybox user configuration: `$XDG_CONFIG_HOME/skybox/config.json`.
//!
//! Schema:
//! ```json
//! {
//!   "default_image": "default",
//!   "default_harness": "opencode",
//!   "projects": { "/abs/project/tree": "rust" },
//!   "images": {
//!     "rust": {
//!       "containerfile": "/abs/images/rust/Containerfile",
//!       "context": "/abs/images/rust"
//!     },
//!     "node": { "image": "docker.io/library/node:24-bookworm-slim" }
//!   }
//! }
//! ```
//!
//! Every image name and path is validated before any session state or
//! container is touched.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::harness::{self, Harness, DEFAULT_HARNESS};
use crate::paths::Paths;

pub const BUILTIN_DEFAULT: &str = "default";
pub const BUILTIN_PI: &str = "pi";
pub const BUILTIN_IMAGES: &[&str] = &[BUILTIN_DEFAULT, BUILTIN_PI];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageDefinition {
    /// Built-in image definition shipped by the package.
    Builtin { name: String },
    /// A prebuilt image reference pulled if absent.
    Prebuilt { reference: String },
    /// A user Containerfile built with the given context directory.
    Containerfile {
        containerfile: PathBuf,
        context: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub default_image: String,
    pub default_harness: String,
    pub projects: Vec<(PathBuf, String)>,
    pub images: BTreeMap<String, ImageDefinition>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_image: BUILTIN_DEFAULT.to_owned(),
            default_harness: DEFAULT_HARNESS.to_owned(),
            projects: Vec::new(),
            images: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Load and validate the config file. A missing file means defaults.
    pub fn load(paths: &Paths) -> Result<Self, String> {
        let path = paths.config_file();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => {
                return Err(format!(
                    "could not read skybox config {}: {error}",
                    path.display()
                ))
            }
        };
        Self::parse(&text)
            .map_err(|error| format!("invalid skybox config {}: {error}", path.display()))
    }

    /// Parse, validate and filesystem-check a config document.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| format!("invalid JSON: {error}"))?;
        let Some(object) = value.as_object() else {
            return Err("expected a JSON object".to_owned());
        };
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "default_image" | "default_harness" | "projects" | "images"
            ) {
                return Err(format!("unknown field `{key}`"));
            }
        }

        // Validate the configured harness before any image filesystem checks.
        let default_harness = match object.get("default_harness") {
            None | Some(Value::Null) => DEFAULT_HARNESS.to_owned(),
            Some(Value::String(name)) => {
                validate_harness_name(name)?;
                name.clone()
            }
            Some(_) => return Err("`default_harness` must be a string".to_owned()),
        };

        let mut images = BTreeMap::new();
        if let Some(images_value) = object.get("images") {
            let Some(images_object) = images_value.as_object() else {
                return Err("`images` must be an object".to_owned());
            };
            for (name, spec) in images_object {
                validate_image_name(name)?;
                if BUILTIN_IMAGES.contains(&name.as_str()) {
                    return Err(format!(
                        "image `{name}` is reserved for a built-in image; choose another name"
                    ));
                }
                let definition = parse_image_definition(name, spec)?;
                images.insert(name.clone(), definition);
            }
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
                validate_image_name(image)?;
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
                validate_image_name(name)?;
                name.clone()
            }
            Some(_) => return Err("`default_image` must be a string".to_owned()),
        };

        let config = Self {
            default_image,
            default_harness,
            projects,
            images,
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
        validate_image_name(name)?;
        if BUILTIN_IMAGES.contains(&name) || self.images.contains_key(name) {
            Ok(())
        } else {
            Err(format!(
                "unknown image `{name}` — define it under `images` in {} or use a built-in image ({})",
                "config.json",
                BUILTIN_IMAGES.join(", ")
            ))
        }
    }

    pub fn image_definition(&self, name: &str) -> Option<ImageDefinition> {
        if BUILTIN_IMAGES.contains(&name) {
            return Some(ImageDefinition::Builtin {
                name: name.to_owned(),
            });
        }
        self.images.get(name).cloned()
    }

    /// Validate a harness selection name against the built-in registry.
    pub fn validate_harness_name(&self, name: &str) -> Result<&'static Harness, String> {
        validate_harness_name(name)
    }

    /// Effective harness precedence: explicit/session override, configured
    /// default, then the built-in opencode default.
    pub fn resolve_harness(&self, override_name: Option<&str>) -> Result<&'static Harness, String> {
        let name = override_name.unwrap_or(&self.default_harness);
        validate_harness_name(name)
    }

    /// Project-tree image selection: longest matching absolute path prefix;
    /// otherwise the configured default image.
    pub fn select_project_image(&self, project: &Path) -> String {
        let project = normalize_existing(project);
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

/// Local tag for built-in and user Containerfile images. Version-tagged so a
/// product upgrade builds a fresh image.
pub fn local_image_tag(name: &str, version: &str) -> String {
    format!("localhost/skybox/{name}:{version}")
}

fn validate_harness_name(name: &str) -> Result<&'static Harness, String> {
    harness::validate_name(name)
}

fn validate_image_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("image name must not be empty".to_owned());
    }
    if name.len() > 128 {
        return Err("image name is too long".to_owned());
    }
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return Err("image name must not be empty".to_owned());
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "invalid image name `{name}`: must start with a lowercase letter or digit"
        ));
    }
    if !bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
    }) {
        return Err(format!(
            "invalid image name `{name}`: use lowercase letters, digits, `.`, `_` or `-`"
        ));
    }
    Ok(())
}

fn parse_image_definition(name: &str, spec: &Value) -> Result<ImageDefinition, String> {
    if let Some(reference) = spec.as_str() {
        return validate_reference(name, reference)
            .map(|reference| ImageDefinition::Prebuilt { reference });
    }
    let Some(object) = spec.as_object() else {
        return Err(format!(
            "image `{name}` must be a string reference or an object with `image` or `containerfile` and `context`"
        ));
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "image" | "containerfile" | "context") {
            return Err(format!("image `{name}` has unknown field `{key}`"));
        }
    }
    let has_image = object.contains_key("image");
    let has_containerfile = object.contains_key("containerfile");
    let has_context = object.contains_key("context");
    if has_image && (has_containerfile || has_context) {
        return Err(format!(
            "image `{name}` must define either `image` or `containerfile` + `context`, not both"
        ));
    }
    if has_image {
        let Some(reference) = object.get("image").and_then(Value::as_str) else {
            return Err(format!("image `{name}`: `image` must be a string"));
        };
        return validate_reference(name, reference)
            .map(|reference| ImageDefinition::Prebuilt { reference });
    }
    if has_containerfile || has_context {
        let Some(containerfile) = object.get("containerfile").and_then(Value::as_str) else {
            return Err(format!(
                "image `{name}`: `containerfile` and `context` must both be absolute paths"
            ));
        };
        let Some(context) = object.get("context").and_then(Value::as_str) else {
            return Err(format!(
                "image `{name}`: `containerfile` and `context` must both be absolute paths"
            ));
        };
        let containerfile =
            parse_absolute_path(containerfile, &format!("image `{name}` containerfile"))?;
        let context = parse_absolute_path(context, &format!("image `{name}` context"))?;
        let file_meta = fs::metadata(&containerfile).map_err(|error| {
            format!(
                "image `{name}` containerfile {} is not readable: {error}",
                containerfile.display()
            )
        })?;
        if !file_meta.is_file() {
            return Err(format!(
                "image `{name}` containerfile {} is not a regular file",
                containerfile.display()
            ));
        }
        let context_meta = fs::metadata(&context).map_err(|error| {
            format!(
                "image `{name}` context {} is not accessible: {error}",
                context.display()
            )
        })?;
        if !context_meta.is_dir() {
            return Err(format!(
                "image `{name}` context {} is not a directory",
                context.display()
            ));
        }
        return Ok(ImageDefinition::Containerfile {
            containerfile,
            context,
        });
    }
    Err(format!(
        "image `{name}` must define either `image` or `containerfile` + `context`"
    ))
}

fn validate_reference(name: &str, reference: &str) -> Result<String, String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(format!("image `{name}` has an empty image reference"));
    }
    if reference.starts_with('-') {
        return Err(format!(
            "image `{name}` reference `{reference}` must not start with `-`"
        ));
    }
    if reference
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!(
            "image `{name}` reference `{reference}` must not contain whitespace or control characters"
        ));
    }
    Ok(reference.to_owned())
}

/// Absolute path without `.`/`..` tricks, canonicalized when it exists.
fn parse_absolute_path(value: &str, label: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if value.is_empty() || !path.is_absolute() {
        return Err(format!("{label} `{value}` must be an absolute path"));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!("{label} `{value}` must not contain `..`"));
    }
    Ok(normalize_existing(path))
}

fn normalize_existing(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| skybox_policy::normalize_path(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn default_config_uses_builtin_default_and_opencode_harness() {
        let config = Config::default();
        assert_eq!(config.default_image, "default");
        assert_eq!(config.default_harness, "opencode");
        assert_eq!(
            config.resolve_name(None, Path::new("/work/p")).unwrap(),
            "default"
        );
        assert_eq!(
            config.image_definition("default"),
            Some(ImageDefinition::Builtin {
                name: "default".to_owned()
            })
        );
        assert_eq!(
            config.resolve_harness(None).unwrap(),
            &crate::harness::OPENCODE
        );
    }

    #[test]
    fn configured_default_harness_and_override_precedence_are_validated() {
        let config = Config::parse(r#"{"default_harness":"pi"}"#).unwrap();
        assert_eq!(config.default_harness, "pi");
        assert_eq!(config.resolve_harness(None).unwrap().name, "pi");
        assert_eq!(
            config.resolve_harness(Some("opencode")).unwrap().name,
            "opencode"
        );
        assert!(config.validate_harness_name("pi").is_ok());
        let error = config.resolve_harness(Some("nope")).unwrap_err();
        assert!(error.contains("unknown harness"), "{error}");
        assert!(error.contains("opencode, pi"), "{error}");

        // Invalid default_harness is refused before image filesystem checks.
        let error = Config::parse(
            r#"{"default_harness":"nope","images":{"broken":{"containerfile":"/no/such","context":"/tmp"}}}"#,
        )
        .unwrap_err();
        assert!(error.contains("unknown harness"), "{error}");
        assert!(!error.contains("not readable"), "{error}");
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
            r#"{"default_image":"default","default_harness":"opencode","projects":{},"images":{}}"#,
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
            (r#"{"default_harness":"nope"}"#, "unknown harness"),
            (
                r#"{"default_harness":3}"#,
                "`default_harness` must be a string",
            ),
            (r#"{"images":{"default":"x"}}"#, "reserved"),
            (r#"{"images":{"pi":"x"}}"#, "reserved"),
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
        assert!(Config::parse(r#"{"default_harness":3}"#)
            .unwrap_err()
            .contains("`default_harness` must be a string"));
        assert!(Config::parse(r#"{"images":{"x":1}}"#)
            .unwrap_err()
            .contains("string reference or an object"));
    }
}
