//! `skybox config get|set|unset [--global] <setting> [<value>]`.
//!
//! Logical settings map to storage fields in `$XDG_CONFIG_HOME/skybox/config.json`
//! with an explicit project or global scope. Every update loads the raw JSON
//! document, validates the existing document with the session-launch rules,
//! mutates only the targeted value, validates the candidate, and replaces the
//! file atomically. Config commands never touch Podman, containers, or session
//! records.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::config::NetworkMode;
use crate::config_store;
use crate::paths::{
    canonical_project, parse_absolute_path, session_id, validate_project_path, Paths,
};
use crate::session;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Project,
    Global,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    Get,
    Set,
    Unset,
}

impl Verb {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Set => "set",
            Self::Unset => "unset",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingKind {
    Image,
    Network,
}

#[derive(Clone, Copy, Debug)]
struct SettingSpec {
    name: &'static str,
    kind: SettingKind,
    scopes: &'static [Scope],
}

const SETTINGS: &[SettingSpec] = &[
    SettingSpec {
        name: "image",
        kind: SettingKind::Image,
        scopes: &[Scope::Project, Scope::Global],
    },
    SettingSpec {
        name: "network",
        kind: SettingKind::Network,
        scopes: &[Scope::Global],
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Get,
    Set(String),
    Unset,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    action: Action,
    setting: SettingKind,
    scope: Scope,
}

enum Target {
    Project(PathBuf),
    Global,
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    stdout: Option<String>,
    note: Option<String>,
}

/// Entry point used by `main` for `skybox config ...`.
pub fn config_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if crate::wants_help(first) {
            crate::print_usage();
            return Ok(());
        }
    }
    let request = parse_request(args).map_err(|message| {
        eprintln!("skybox: {message}");
        2
    })?;
    let paths = crate::load_paths()?;
    let cwd = crate::current_directory()?;
    let outcome = execute(&paths, &cwd, &request).map_err(|message| {
        eprintln!("skybox: {message}");
        1
    })?;
    if let Some(text) = outcome.stdout {
        print!("{text}");
    }
    if let Some(note) = outcome.note {
        eprintln!("skybox: note: {note}");
    }
    Ok(())
}

fn parse_request(args: &[OsString]) -> Result<Request, String> {
    let mut global = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in args {
        let Some(text) = arg.to_str() else {
            return Err("config arguments must be valid UTF-8".to_owned());
        };
        if text == "--global" {
            global = true;
        } else if text.starts_with('-') {
            return Err(format!(
                "unknown flag `{text}` — usage: `skybox config get|set|unset [--global] <setting> [<value>]`"
            ));
        } else {
            positional.push(text.to_owned());
        }
    }
    let Some(verb) = positional.first().map(String::as_str) else {
        return Err("`skybox config` requires a subcommand (`get`, `set`, or `unset`)".to_owned());
    };
    let verb = match verb {
        "get" => Verb::Get,
        "set" => Verb::Set,
        "unset" => Verb::Unset,
        other => {
            return Err(format!(
                "unknown config subcommand `{other}` — use `get`, `set`, or `unset`"
            ))
        }
    };
    let Some(setting_name) = positional.get(1).map(String::as_str) else {
        return Err(format!(
            "`skybox config {}` requires a setting name ({})",
            verb.name(),
            setting_names()
        ));
    };
    let spec = SETTINGS
        .iter()
        .find(|spec| spec.name == setting_name)
        .ok_or_else(|| {
            format!(
                "unknown config setting `{setting_name}` — available settings: {}",
                setting_names()
            )
        })?;
    let scope = resolve_scope(global, spec.scopes, spec.name)?;
    let action = match verb {
        Verb::Get => {
            if positional.len() > 2 {
                return Err("`skybox config get` takes exactly one setting name".to_owned());
            }
            Action::Get
        }
        Verb::Set => {
            let Some(value) = positional.get(2) else {
                return Err(format!(
                    "`skybox config set {}` requires a value",
                    spec.name
                ));
            };
            if positional.len() > 3 {
                return Err(
                    "`skybox config set` takes a setting name and exactly one value".to_owned(),
                );
            }
            Action::Set(value.clone())
        }
        Verb::Unset => {
            if positional.len() > 2 {
                return Err("`skybox config unset` takes exactly one setting name".to_owned());
            }
            Action::Unset
        }
    };
    Ok(Request {
        action,
        setting: spec.kind,
        scope,
    })
}

fn setting_names() -> String {
    SETTINGS
        .iter()
        .map(|spec| format!("`{}`", spec.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn resolve_scope(global: bool, scopes: &[Scope], setting: &str) -> Result<Scope, String> {
    if global {
        if scopes.contains(&Scope::Global) {
            Ok(Scope::Global)
        } else {
            Err(format!(
                "setting `{setting}` does not support global scope (allowed scopes: {})",
                scope_names(scopes)
            ))
        }
    } else if scopes.contains(&Scope::Project) {
        Ok(Scope::Project)
    } else if scopes.contains(&Scope::Global) {
        Ok(Scope::Global)
    } else {
        Err(format!(
            "setting `{setting}` has no supported scopes (allowed scopes: {})",
            scope_names(scopes)
        ))
    }
}

fn scope_names(scopes: &[Scope]) -> String {
    let names: Vec<&str> = scopes
        .iter()
        .map(|scope| match scope {
            Scope::Project => "project",
            Scope::Global => "global",
        })
        .collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

fn execute(paths: &Paths, cwd: &Path, request: &Request) -> Result<Outcome, String> {
    let target = resolve_target(paths, cwd, request.scope)?;
    let document = config_store::load_document(paths)?;
    match request.setting {
        SettingKind::Image => match &request.action {
            Action::Get => {
                let image = match &target {
                    Target::Project(project) => document.config.select_project_image(project),
                    Target::Global => document.config.default_image.clone(),
                };
                Ok(Outcome {
                    stdout: Some(format!("{image}\n")),
                    note: None,
                })
            }
            Action::Set(image) => update(paths, &target, &document.value, |document| {
                set_image(document, &target, image)
            }),
            Action::Unset => update(paths, &target, &document.value, |document| {
                unset_image(document, &target)
            }),
        },
        SettingKind::Network => match &request.action {
            Action::Get => Ok(Outcome {
                stdout: Some(format!("{}\n", document.config.network.mode.as_str())),
                note: None,
            }),
            Action::Set(mode) => update(paths, &target, &document.value, |document| {
                set_network(document, mode)
            }),
            Action::Unset => update(paths, &target, &document.value, |document| {
                unset_network(document)
            }),
        },
    }
}

fn resolve_target(paths: &Paths, cwd: &Path, scope: Scope) -> Result<Target, String> {
    match scope {
        Scope::Global => Ok(Target::Global),
        Scope::Project => Ok(Target::Project(project_context(paths, cwd)?)),
    }
}

fn project_context(paths: &Paths, cwd: &Path) -> Result<PathBuf, String> {
    let project = canonical_project(cwd)?;
    validate_project_path(paths, &project)?;
    Ok(project)
}

fn update<F>(paths: &Paths, target: &Target, existing: &Value, mutate: F) -> Result<Outcome, String>
where
    F: FnOnce(&mut Value) -> Result<(), String>,
{
    let mut document = existing.clone();
    mutate(&mut document)?;
    config_store::write_document(paths, &document)?;
    Ok(Outcome {
        stdout: None,
        note: override_note(paths, target),
    })
}

fn object_mut(value: &mut Value) -> Result<&mut Map<String, Value>, String> {
    value
        .as_object_mut()
        .ok_or_else(|| "config document must be a JSON object".to_owned())
}

fn project_key(project: &Path) -> Result<String, String> {
    project
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("project path {} is not valid UTF-8", project.display()))
}

fn project_entry_matches(key: &str, project: &Path) -> bool {
    parse_absolute_path(key, "project path").is_ok_and(|parsed| parsed == project)
}

fn set_image(document: &mut Value, target: &Target, image: &str) -> Result<(), String> {
    let object = object_mut(document)?;
    match target {
        Target::Global => {
            object.insert("default_image".to_owned(), Value::String(image.to_owned()));
            Ok(())
        }
        Target::Project(project) => {
            let key = project_key(project)?;
            if !object.contains_key("projects") {
                object.insert("projects".to_owned(), Value::Object(Map::new()));
            }
            let projects = object
                .get_mut("projects")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| "`projects` must be an object".to_owned())?;
            let existing: Vec<String> = projects
                .keys()
                .filter(|existing| project_entry_matches(existing, project))
                .cloned()
                .collect();
            for existing in existing {
                projects.remove(&existing);
            }
            projects.insert(key, Value::String(image.to_owned()));
            Ok(())
        }
    }
}

fn unset_image(document: &mut Value, target: &Target) -> Result<(), String> {
    let object = object_mut(document)?;
    match target {
        Target::Global => {
            if !object.get("default_image").is_some_and(Value::is_string) {
                return Err(
                    "no explicit global default image is configured (`default_image` is unset)"
                        .to_owned(),
                );
            }
            object.remove("default_image");
            Ok(())
        }
        Target::Project(project) => {
            let Some(projects) = object.get_mut("projects").and_then(Value::as_object_mut) else {
                return Err(format!(
                    "project {} has no explicit image setting under `projects`",
                    project.display()
                ));
            };
            let existing: Vec<String> = projects
                .keys()
                .filter(|existing| project_entry_matches(existing, project))
                .cloned()
                .collect();
            if existing.is_empty() {
                return Err(format!(
                    "project {} has no explicit image setting under `projects`",
                    project.display()
                ));
            }
            for existing in existing {
                projects.remove(&existing);
            }
            Ok(())
        }
    }
}

fn set_network(document: &mut Value, mode: &str) -> Result<(), String> {
    let mode = NetworkMode::parse(mode)?;
    let object = object_mut(document)?;
    object.insert(
        "network".to_owned(),
        Value::String(mode.as_str().to_owned()),
    );
    Ok(())
}

fn unset_network(document: &mut Value) -> Result<(), String> {
    let object = object_mut(document)?;
    if !object.get("network").is_some_and(Value::is_string) {
        return Err(
            "no explicit global network mode is configured (`network` is unset)".to_owned(),
        );
    }
    object.remove("network");
    Ok(())
}

fn override_note(paths: &Paths, target: &Target) -> Option<String> {
    let Target::Project(project) = target else {
        return None;
    };
    let id = session_id(project);
    let state_dir = paths.session_state_dir(&id);
    let record = session::read_record(&state_dir).ok().flatten()?;
    let override_name = record.image_override?;
    Some(format!(
        "session `{id}` has an image override `{override_name}` that takes precedence over project \
         configuration; the session record and container are unchanged"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn temp_paths(temp: &tempfile::TempDir) -> Paths {
        Paths {
            home: temp.path().join("home"),
            data_home: temp.path().join("data"),
            state_home: temp.path().join("state"),
            config_home: temp.path().join("config"),
            runtime_home: temp.path().join("run"),
        }
    }

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn run(paths: &Paths, cwd: &Path, args: &[&str]) -> Result<Outcome, String> {
        let request = parse_request(&os_args(args))?;
        execute(paths, cwd, &request)
    }

    fn add_discovered_image(paths: &Paths, name: &str) {
        let directory = paths.user_images_dir().join(name);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("Containerfile"), "FROM scratch\n").unwrap();
    }

    fn write_config(paths: &Paths, text: &str) {
        let path = paths.config_file();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read_config(paths: &Paths) -> Value {
        serde_json::from_str(&fs::read_to_string(paths.config_file()).unwrap()).unwrap()
    }

    #[test]
    fn parser_accepts_global_flag_before_or_after_verb() {
        let setting = SettingKind::Image;
        let project = |action| Request {
            action,
            setting,
            scope: Scope::Project,
        };
        let global = |action| Request {
            action,
            setting,
            scope: Scope::Global,
        };

        assert_eq!(
            parse_request(&os_args(&["get", "image"])).unwrap(),
            project(Action::Get)
        );
        assert_eq!(
            parse_request(&os_args(&["--global", "get", "image"])).unwrap(),
            global(Action::Get)
        );
        assert_eq!(
            parse_request(&os_args(&["get", "--global", "image"])).unwrap(),
            global(Action::Get)
        );
        assert_eq!(
            parse_request(&os_args(&["get", "image", "--global"])).unwrap(),
            global(Action::Get)
        );
        assert_eq!(
            parse_request(&os_args(&["set", "image", "rust"])).unwrap(),
            project(Action::Set("rust".to_owned()))
        );
        assert_eq!(
            parse_request(&os_args(&["set", "--global", "image", "rust"])).unwrap(),
            global(Action::Set("rust".to_owned()))
        );
        assert_eq!(
            parse_request(&os_args(&["--global", "set", "image", "rust"])).unwrap(),
            global(Action::Set("rust".to_owned()))
        );
        assert_eq!(
            parse_request(&os_args(&["set", "image", "rust", "--global"])).unwrap(),
            global(Action::Set("rust".to_owned()))
        );
        assert_eq!(
            parse_request(&os_args(&["unset", "image"])).unwrap(),
            project(Action::Unset)
        );
        assert_eq!(
            parse_request(&os_args(&["unset", "--global", "image"])).unwrap(),
            global(Action::Unset)
        );
    }

    #[test]
    fn parser_rejects_unknown_flags_settings_and_bad_argument_counts() {
        let cases: &[(&[&str], &str)] = &[
            (&["--bogus", "get", "image"], "unknown flag `--bogus`"),
            (&["get", "image", "--wat"], "unknown flag `--wat`"),
            (&["get", "nope"], "unknown config setting `nope`"),
            (&["set", "nope", "x"], "unknown config setting `nope`"),
            (&["get", "nope"], "available settings: `image`"),
            (&[], "requires a subcommand"),
            (
                &["frobnicate", "image"],
                "unknown config subcommand `frobnicate`",
            ),
            (&["get"], "requires a setting name"),
            (&["unset"], "requires a setting name"),
            (&["set", "image"], "requires a value"),
            (&["get", "image", "extra"], "exactly one setting name"),
            (&["set", "image", "rust", "extra"], "exactly one value"),
            (&["unset", "image", "extra"], "exactly one setting name"),
        ];
        for (args, needle) in cases {
            let error = parse_request(&os_args(args)).unwrap_err();
            assert!(error.contains(needle), "{args:?}: {error}");
        }
    }

    #[test]
    fn single_scope_settings_refuse_unsupported_scope_flags() {
        let project_only = [Scope::Project];
        let error = resolve_scope(true, &project_only, "project-only").unwrap_err();
        assert!(error.contains("does not support global"), "{error}");
        assert!(error.contains("project"), "{error}");
        assert_eq!(
            resolve_scope(false, &project_only, "project-only").unwrap(),
            Scope::Project
        );

        let global_only = [Scope::Global];
        assert_eq!(
            resolve_scope(false, &global_only, "global-only").unwrap(),
            Scope::Global
        );
        assert_eq!(
            resolve_scope(true, &global_only, "global-only").unwrap(),
            Scope::Global
        );

        let both = [Scope::Project, Scope::Global];
        assert_eq!(
            resolve_scope(false, &both, "image").unwrap(),
            Scope::Project
        );
        assert_eq!(resolve_scope(true, &both, "image").unwrap(), Scope::Global);
    }

    #[test]
    fn image_set_get_unset_project_and_global_with_canonical_and_symlink_paths() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project_dir = temp.path().join("projects/app");
        fs::create_dir_all(&project_dir).unwrap();
        let project = fs::canonicalize(&project_dir).unwrap();
        let link = temp.path().join("link-app");
        symlink(&project, &link).unwrap();
        add_discovered_image(&paths, "rust");
        add_discovered_image(&paths, "node");

        assert_eq!(
            run(&paths, &link, &["set", "image", "rust"]).unwrap(),
            Outcome {
                stdout: None,
                note: None
            }
        );
        let document = read_config(&paths);
        let key = project.to_str().unwrap();
        assert_eq!(document["projects"][key], "rust");
        assert!(document.get("default_image").is_none());
        assert_eq!(
            run(&paths, &project, &["get", "image"]).unwrap().stdout,
            Some("rust\n".to_owned())
        );
        assert_eq!(
            run(&paths, &link, &["get", "image"]).unwrap().stdout,
            Some("rust\n".to_owned())
        );

        run(&paths, &project, &["set", "--global", "image", "node"]).unwrap();
        let document = read_config(&paths);
        assert_eq!(document["default_image"], "node");
        assert_eq!(document["projects"][key], "rust");
        assert_eq!(
            run(&paths, &project, &["get", "--global", "image"])
                .unwrap()
                .stdout,
            Some("node\n".to_owned())
        );
        assert_eq!(
            run(&paths, &project, &["get", "image"]).unwrap().stdout,
            Some("rust\n".to_owned())
        );

        run(&paths, &link, &["unset", "image"]).unwrap();
        let document = read_config(&paths);
        assert!(document["projects"].as_object().unwrap().is_empty());
        assert_eq!(document["default_image"], "node");
        assert_eq!(
            run(&paths, &project, &["get", "image"]).unwrap().stdout,
            Some("node\n".to_owned())
        );

        let before = fs::read(paths.config_file()).unwrap();
        let error = run(&paths, &project, &["unset", "image"]).unwrap_err();
        assert!(error.contains("no explicit image setting"), "{error}");
        assert_eq!(fs::read(paths.config_file()).unwrap(), before);

        run(&paths, &project, &["unset", "--global", "image"]).unwrap();
        let document = read_config(&paths);
        assert!(document.get("default_image").is_none());
        assert_eq!(
            run(&paths, &project, &["get", "image"]).unwrap().stdout,
            Some("default\n".to_owned())
        );
        assert_eq!(
            run(&paths, &project, &["get", "--global", "image"])
                .unwrap()
                .stdout,
            Some("default\n".to_owned())
        );
        let before = fs::read(paths.config_file()).unwrap();
        let error = run(&paths, &project, &["unset", "--global", "image"]).unwrap_err();
        assert!(
            error.contains("no explicit global default image"),
            "{error}"
        );
        assert_eq!(fs::read(paths.config_file()).unwrap(), before);
        assert!(!paths.sessions_data_root().exists());
        assert!(!paths.sessions_state_root().exists());
    }

    #[test]
    fn project_get_uses_longest_prefix_and_unset_removes_only_exact_entry() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let parent = temp.path().join("projects");
        let project = parent.join("rust-app");
        let sibling = parent.join("node-app");
        let other = temp.path().join("other/app");
        for directory in [&project, &sibling, &other] {
            fs::create_dir_all(directory).unwrap();
        }
        let parent = fs::canonicalize(&parent).unwrap();
        let project = fs::canonicalize(&project).unwrap();
        let sibling = fs::canonicalize(&sibling).unwrap();
        let other = fs::canonicalize(&other).unwrap();
        add_discovered_image(&paths, "rust");
        add_discovered_image(&paths, "node");
        let document = serde_json::json!({
            "projects": {
                parent.display().to_string(): "node",
                project.display().to_string(): "rust",
                other.display().to_string(): "node"
            }
        });
        write_config(&paths, &serde_json::to_string_pretty(&document).unwrap());

        assert_eq!(
            run(&paths, &project, &["get", "image"]).unwrap().stdout,
            Some("rust\n".to_owned())
        );
        assert_eq!(
            run(&paths, &sibling, &["get", "image"]).unwrap().stdout,
            Some("node\n".to_owned())
        );

        run(&paths, &project, &["unset", "image"]).unwrap();
        let after = read_config(&paths);
        let projects = after["projects"].as_object().unwrap();
        assert!(!projects.contains_key(project.to_str().unwrap()));
        assert_eq!(projects[parent.to_str().unwrap()], "node");
        assert_eq!(projects[other.to_str().unwrap()], "node");
        assert_eq!(
            run(&paths, &project, &["get", "image"]).unwrap().stdout,
            Some("node\n".to_owned())
        );

        run(&paths, &sibling, &["set", "image", "rust"]).unwrap();
        let after = read_config(&paths);
        let projects = after["projects"].as_object().unwrap();
        assert_eq!(projects[parent.to_str().unwrap()], "node");
        assert_eq!(projects[other.to_str().unwrap()], "node");
        assert_eq!(projects[sibling.to_str().unwrap()], "rust");
    }

    #[test]
    fn protected_or_missing_project_directories_are_refused_without_touching_config() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        fs::create_dir_all(&paths.home).unwrap();
        add_discovered_image(&paths, "rust");
        let initial = r#"{"projects":{"/keep":"rust"}}"#;
        write_config(&paths, initial);
        let missing = temp.path().join("does-not-exist");

        for args in [
            &["get", "image"][..],
            &["set", "image", "rust"][..],
            &["unset", "image"][..],
        ] {
            let error = run(&paths, &missing, args).unwrap_err();
            assert!(error.contains("could not read"), "{args:?}: {error}");
            let error = run(&paths, &paths.home, args).unwrap_err();
            assert!(
                error.contains("refusing to export protected host path"),
                "{args:?}: {error}"
            );
            assert_eq!(fs::read_to_string(paths.config_file()).unwrap(), initial);
            assert!(!paths.sessions_data_root().exists());
            assert!(!paths.sessions_state_root().exists());
        }
    }

    #[test]
    fn valid_update_preserves_unrelated_settings_and_failures_leave_bytes_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = temp.path().join("projects/app");
        fs::create_dir_all(&project).unwrap();
        let project = fs::canonicalize(&project).unwrap();
        let initial = r#"{
  "default_image": "node",
  "projects": {
    "/other/tree": "node"
  },
  "images": {
    "node": {
      "image": "docker.io/library/node:24-bookworm-slim"
    },
    "rust": "docker.io/library/rust:1"
  }
}
"#;
        write_config(&paths, initial);

        run(&paths, &project, &["set", "image", "rust"]).unwrap();
        let document = read_config(&paths);
        assert_eq!(document["default_image"], "node");
        assert_eq!(document["projects"]["/other/tree"], "node");
        assert_eq!(document["projects"][project.to_str().unwrap()], "rust");
        assert_eq!(
            document["images"]["node"]["image"],
            "docker.io/library/node:24-bookworm-slim"
        );
        assert_eq!(document["images"]["rust"], "docker.io/library/rust:1");

        let before = fs::read(paths.config_file()).unwrap();
        let error = run(&paths, &project, &["set", "image", "missing"]).unwrap_err();
        assert!(error.contains("unknown image `missing`"), "{error}");
        assert_eq!(fs::read(paths.config_file()).unwrap(), before);

        // Existing malformed configs are refused even when the targeted entry
        // would be removed or replaced.
        let malformed_cases: &[(&str, &[&str], &str)] = &[
            ("not json", &["set", "image", "rust"], "invalid JSON"),
            (
                r#"{"bogus":1,"images":{"rust":"docker.io/library/rust:1"}}"#,
                &["set", "image", "rust"],
                "unknown field `bogus`",
            ),
            (
                r#"{"projects":{"/a":"missing"}}"#,
                &["set", "image", "rust"],
                "unknown image `missing`",
            ),
        ];
        for (content, args, needle) in malformed_cases {
            write_config(&paths, content);
            let error = run(&paths, &project, args).unwrap_err();
            assert!(error.contains(needle), "{content}: {error}");
            assert_eq!(fs::read_to_string(paths.config_file()).unwrap(), *content);
        }

        let invalid_exact = serde_json::json!({
            "projects": { project.display().to_string(): "missing" }
        });
        let invalid_exact = serde_json::to_string_pretty(&invalid_exact).unwrap();
        write_config(&paths, &invalid_exact);
        for args in [
            &["unset", "image"][..],
            &["set", "image", "rust"][..],
            &["get", "image"][..],
        ] {
            let error = run(&paths, &project, args).unwrap_err();
            assert!(error.contains("unknown image `missing`"), "{error}");
            assert_eq!(
                fs::read_to_string(paths.config_file()).unwrap(),
                invalid_exact
            );
        }
    }

    #[test]
    fn missing_config_is_created_only_on_success_and_symlink_target_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = temp.path().join("projects/app");
        fs::create_dir_all(&project).unwrap();
        let project = fs::canonicalize(&project).unwrap();
        add_discovered_image(&paths, "rust");

        let before = temp.path().join("before.json");
        write_config(&paths, "not json");
        fs::rename(paths.config_file(), &before).unwrap();
        let error = run(&paths, &project, &["set", "image", "missing"]).unwrap_err();
        assert!(error.contains("unknown image"), "{error}");
        assert!(!paths.config_file().exists());
        assert!(!paths.sessions_data_root().exists());
        assert!(!paths.sessions_state_root().exists());

        run(&paths, &project, &["set", "image", "rust"]).unwrap();
        let document = read_config(&paths);
        assert_eq!(
            document,
            serde_json::json!({
                "projects": { project.display().to_string(): "rust" }
            })
        );
        let mut directory_entries: Vec<_> = fs::read_dir(paths.config_file().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        directory_entries.sort();
        assert_eq!(
            directory_entries,
            vec!["config.json".to_owned(), "images".to_owned()]
        );

        fs::remove_dir_all(paths.user_images_dir()).unwrap();
        let target = temp.path().join("real-config.json");
        fs::write(
            &target,
            r#"{"images":{"rust":"docker.io/library/rust:1","node":"docker.io/library/node:24"}}"#,
        )
        .unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        fs::remove_file(paths.config_file()).unwrap();
        let link = paths.config_file();
        symlink(&target, &link).unwrap();
        run(&paths, &project, &["set", "--global", "image", "node"]).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), target);
        let document: Value = serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(document["default_image"], "node");
        assert_eq!(document["images"]["rust"], "docker.io/library/rust:1");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );

        // Reading a directory config path is refused with a read error; `get`
        // does not resolve a replacement target or emit replacement errors.
        fs::remove_file(&link).unwrap();
        fs::create_dir(&link).unwrap();
        let error = run(&paths, &project, &["set", "--global", "image", "node"]).unwrap_err();
        assert!(error.contains("could not read skybox config"), "{error}");
        assert!(!error.contains("refusing to replace"), "{error}");
        let get_error = run(&paths, &project, &["get", "--global", "image"]).unwrap_err();
        assert!(
            get_error.contains("could not read skybox config"),
            "{get_error}"
        );
        assert!(!get_error.contains("refusing to replace"), "{get_error}");
        assert!(paths.config_file().is_dir());
    }

    #[test]
    fn project_update_notes_existing_override_without_modifying_record() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = temp.path().join("projects/app");
        fs::create_dir_all(&project).unwrap();
        let project = fs::canonicalize(&project).unwrap();
        add_discovered_image(&paths, "rust");
        add_discovered_image(&paths, "node");
        let id = session_id(&project);
        let state_dir = paths.session_state_dir(&id);
        let record = session::SessionRecord::new(&id, &project, Some("node".to_owned()));
        session::write_record(&state_dir, &record).unwrap();
        let record_path = session::record_path(&state_dir);
        let before = fs::read(&record_path).unwrap();

        let outcome = run(&paths, &project, &["set", "image", "rust"]).unwrap();
        let note = outcome.note.expect("override note");
        assert!(note.contains(&id), "{note}");
        assert!(note.contains("override `node`"), "{note}");
        assert_eq!(fs::read(&record_path).unwrap(), before);

        let loaded = Config::load(&paths).unwrap();
        let stored = session::read_record(&state_dir).unwrap().unwrap();
        assert_eq!(stored.image_override.as_deref(), Some("node"));
        assert_eq!(loaded.select_project_image(&project), "rust");
        let effective = stored
            .image_override
            .clone()
            .unwrap_or_else(|| loaded.select_project_image(&project));
        assert_eq!(effective, "node");

        let outcome = run(&paths, &project, &["unset", "image"]).unwrap();
        assert!(outcome.note.unwrap().contains("override `node`"));
        assert_eq!(fs::read(&record_path).unwrap(), before);
        let outcome = run(&paths, &project, &["set", "--global", "image", "rust"]).unwrap();
        assert_eq!(outcome.note, None);
        assert_eq!(fs::read(&record_path).unwrap(), before);
    }

    #[test]
    fn network_parser_accepts_global_scope_and_rejects_project_scope() {
        assert_eq!(
            parse_request(&os_args(&["get", "--global", "network"])).unwrap(),
            Request {
                action: Action::Get,
                setting: SettingKind::Network,
                scope: Scope::Global,
            }
        );
        assert_eq!(
            parse_request(&os_args(&["set", "--global", "network", "host-only"])).unwrap(),
            Request {
                action: Action::Set("host-only".to_owned()),
                setting: SettingKind::Network,
                scope: Scope::Global,
            }
        );
        assert_eq!(
            parse_request(&os_args(&["get", "network"])).unwrap().scope,
            Scope::Global
        );
        let network = SETTINGS.iter().find(|spec| spec.name == "network").unwrap();
        assert_eq!(network.scopes, &[Scope::Global]);
        assert_eq!(
            resolve_scope(false, network.scopes, "network").unwrap(),
            Scope::Global
        );
        assert_eq!(
            resolve_scope(true, network.scopes, "network").unwrap(),
            Scope::Global
        );
    }

    #[test]
    fn network_set_get_unset_reports_default_and_refuses_unset_when_missing() {
        let temp = tempfile::tempdir().unwrap();
        let paths = temp_paths(&temp);
        let project = temp.path().join("projects/app");
        fs::create_dir_all(&project).unwrap();
        let project = fs::canonicalize(&project).unwrap();

        assert_eq!(
            run(&paths, &project, &["get", "--global", "network"])
                .unwrap()
                .stdout,
            Some("open\n".to_owned())
        );
        assert!(!paths.config_file().exists());

        let before = fs::read(paths.config_file()).unwrap_or_default();
        let error = run(&paths, &project, &["unset", "--global", "network"]).unwrap_err();
        assert!(error.contains("no explicit global network mode"), "{error}");
        assert_eq!(fs::read(paths.config_file()).unwrap_or_default(), before);

        run(
            &paths,
            &project,
            &["set", "--global", "network", "host-only"],
        )
        .unwrap();
        let document = read_config(&paths);
        assert_eq!(document["network"], "host-only");
        assert_eq!(
            run(&paths, &project, &["get", "--global", "network"])
                .unwrap()
                .stdout,
            Some("host-only\n".to_owned())
        );

        let before = fs::read(paths.config_file()).unwrap();
        let error = run(&paths, &project, &["set", "--global", "network", "lan"]).unwrap_err();
        assert!(error.contains("unknown network mode `lan`"), "{error}");
        assert_eq!(fs::read(paths.config_file()).unwrap(), before);

        run(&paths, &project, &["unset", "--global", "network"]).unwrap();
        let document = read_config(&paths);
        assert!(document.get("network").is_none());
        assert_eq!(
            run(&paths, &project, &["get", "--global", "network"])
                .unwrap()
                .stdout,
            Some("open\n".to_owned())
        );

        // Existing host_loopback_ports survive mode edits and stay validated.
        write_config(
            &paths,
            r#"{"network":"host-only","host_loopback_ports":[11434]}"#,
        );
        run(&paths, &project, &["set", "--global", "network", "open"]).unwrap();
        let document = read_config(&paths);
        assert_eq!(document["network"], "open");
        assert_eq!(document["host_loopback_ports"], serde_json::json!([11434]));
        assert!(!paths.sessions_data_root().exists());
        assert!(!paths.sessions_state_root().exists());
    }
}
