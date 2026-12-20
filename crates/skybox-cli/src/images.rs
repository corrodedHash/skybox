//! Image definitions, discovery, planning, and local image preparation.
//!
//! Conventional images are discovered as
//! `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile` with the directory as
//! build context. Containerfile images may extend a shipped base profile by
//! declaring `# skybox-base: <profile>` in their leading comment block. Every
//! image name and path is validated before any session state or container is
//! touched.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde_json::Value;

use crate::config::Config;
use crate::install;
use crate::paths::parse_absolute_path;

pub const BUILTIN_DEFAULT: &str = "default";
pub const BUILTIN_IMAGES: &[&str] = &[BUILTIN_DEFAULT];
const BASE_DIRECTIVE_PREFIX: &str = "skybox-base:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageDefinition {
    /// Built-in image definition shipped by the package.
    BuiltinDefault,
    /// A prebuilt image reference pulled if absent.
    Prebuilt { reference: String },
    /// A user Containerfile built with the given context directory.
    Containerfile {
        containerfile: PathBuf,
        context: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseProfile {
    Arch1,
}

impl BaseProfile {
    const AVAILABLE: &'static str = "arch-1";

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "arch-1" => Ok(Self::Arch1),
            _ => Err(format!(
                "unknown base profile `{value}` (available: {})",
                Self::AVAILABLE
            )),
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Arch1 => "arch-1",
        }
    }
}

fn images_dir_from(value: Option<OsString>) -> PathBuf {
    value
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| install::layout().images_dir())
}

/// Built-in image definitions directory from the compiled install layout;
/// `SKYBOX_IMAGES_DIR` is a test/developer override.
pub fn images_dir() -> PathBuf {
    images_dir_from(env::var_os("SKYBOX_IMAGES_DIR"))
}

/// Local tag for built-in and user Containerfile images. Version-tagged so a
/// product upgrade builds a fresh image.
pub fn local_image_tag(name: &str, version: &str) -> String {
    format!("localhost/skybox/{name}:{version}")
}

/// Local tag for internal built-in base profile images. Uses a distinct
/// repository prefix from user/built-in image names.
pub fn base_image_tag(profile: &str, version: &str) -> String {
    format!("localhost/skybox-base/{profile}:{version}")
}

pub fn validate_image_name(name: &str) -> Result<(), String> {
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

/// Parse and validate one image entry from the `images` object in config.json.
pub fn parse_configured_image(name: &str, spec: &Value) -> Result<ImageDefinition, String> {
    validate_image_name(name)?;
    if BUILTIN_IMAGES.contains(&name) {
        return Err(format!(
            "image `{name}` is reserved for a built-in image; choose another name"
        ));
    }
    parse_image_definition(name, spec)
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
        return containerfile_definition(name, containerfile, context);
    }
    Err(format!(
        "image `{name}` must define either `image` or `containerfile` + `context`"
    ))
}

fn containerfile_definition(
    name: &str,
    containerfile: PathBuf,
    context: PathBuf,
) -> Result<ImageDefinition, String> {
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
    Ok(ImageDefinition::Containerfile {
        containerfile,
        context,
    })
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

/// Read the optional `# skybox-base: <profile>` directive from a
/// Containerfile's leading comment block.
pub fn containerfile_base_profile(containerfile: &Path) -> Result<Option<BaseProfile>, String> {
    let text = fs::read_to_string(containerfile).map_err(|error| {
        format!(
            "could not read Containerfile {}: {error}",
            containerfile.display()
        )
    })?;
    parse_base_profile_directive(&text)
        .map_err(|error| format!("Containerfile {}: {error}", containerfile.display()))
}

/// Parse only the leading block of blank/comment lines. Directives after the
/// first non-comment instruction are treated as ordinary comments.
pub fn parse_base_profile_directive(text: &str) -> Result<Option<BaseProfile>, String> {
    let mut profile = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(comment) = trimmed.strip_prefix('#') else {
            break;
        };
        let body = comment.trim();
        let Some(value) = body.strip_prefix(BASE_DIRECTIVE_PREFIX) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            return Err("`# skybox-base:` requires a profile name".to_owned());
        }
        if profile.is_some() {
            return Err("multiple `# skybox-base:` directives".to_owned());
        }
        profile = Some(BaseProfile::parse(value)?);
    }
    Ok(profile)
}

/// Strictly discover `$XDG_CONFIG_HOME/skybox/images/<name>/Containerfile`
/// definitions and merge them into the config image map.
pub fn discover_images(
    images: &mut BTreeMap<String, ImageDefinition>,
    images_dir: &Path,
) -> Result<(), String> {
    let entries = match fs::read_dir(images_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "could not read image directory {}: {error}",
                images_dir.display()
            ))
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not read image directory {}: {error}",
                images_dir.display()
            )
        })?;
        paths.push(entry.path());
    }
    paths.sort();
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(format!(
                "invalid image directory name at {}: must be valid UTF-8",
                path.display()
            ));
        };
        let name = name.to_owned();
        validate_image_name(&name)
            .map_err(|error| format!("image directory {}: {error}", path.display()))?;
        if BUILTIN_IMAGES.contains(&name.as_str()) {
            return Err(format!(
                "image directory {} uses reserved built-in image name `{name}`; choose another name",
                path.display()
            ));
        }
        if images.contains_key(&name) {
            return Err(format!(
                "image `{name}` is defined both in config.json and as directory {}",
                path.display()
            ));
        }
        let metadata = fs::metadata(&path).map_err(|error| {
            format!(
                "could not inspect entry {} in image directory {}: {error}",
                path.display(),
                images_dir.display()
            )
        })?;
        if !metadata.is_dir() {
            return Err(format!(
                "unexpected entry {} in image directory {}: expected an image directory containing Containerfile",
                path.display(),
                images_dir.display()
            ));
        }
        let containerfile = path.join("Containerfile");
        let definition = containerfile_definition(&name, containerfile, path)?;
        images.insert(name, definition);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseProfilePlan {
    pub profile: BaseProfile,
    pub tag: String,
    pub containerfile: PathBuf,
    pub context: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalBuildPlan {
    pub tag: String,
    pub containerfile: PathBuf,
    pub context: PathBuf,
    pub base: Option<BaseProfilePlan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImagePlan {
    LocalBuild(LocalBuildPlan),
    Prebuilt { reference: String },
}

impl ImagePlan {
    pub fn reference(&self) -> &str {
        match self {
            ImagePlan::LocalBuild(plan) => &plan.tag,
            ImagePlan::Prebuilt { reference } => reference,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedImage {
    pub reference: String,
    pub id: String,
}

fn plan_base_profile(
    profile: BaseProfile,
    images_dir: &Path,
    version: &str,
) -> Result<BaseProfilePlan, String> {
    let context = images_dir.join("bases").join(profile.id());
    let containerfile = context.join("Containerfile");
    if !containerfile.is_file() {
        return Err(format!(
            "base profile `{}` definition {} is missing; reinstall opencode-skybox or set \
             SKYBOX_IMAGES_DIR",
            profile.id(),
            containerfile.display()
        ));
    }
    Ok(BaseProfilePlan {
        profile,
        tag: base_image_tag(profile.id(), version),
        containerfile,
        context,
    })
}

fn plan_local_build(
    name: &str,
    containerfile: PathBuf,
    context: PathBuf,
    images_dir: &Path,
    version: &str,
) -> Result<LocalBuildPlan, String> {
    let base = match containerfile_base_profile(&containerfile)? {
        Some(profile) => Some(plan_base_profile(profile, images_dir, version)?),
        None => None,
    };
    Ok(LocalBuildPlan {
        tag: local_image_tag(name, version),
        containerfile,
        context,
        base,
    })
}

/// Validate an image definition and compute local build inputs without
/// touching Podman storage or session state.
pub fn plan_image(
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<ImagePlan, String> {
    config.validate_image_name(name)?;
    match config
        .image_definition(name)
        .ok_or_else(|| format!("unknown image `{name}`"))?
    {
        ImageDefinition::BuiltinDefault => {
            let context = images_dir.join(BUILTIN_DEFAULT);
            let containerfile = context.join("Containerfile");
            if !containerfile.is_file() {
                return Err(format!(
                    "built-in image definition {} is missing; reinstall opencode-skybox or set \
                     SKYBOX_IMAGES_DIR",
                    containerfile.display()
                ));
            }
            Ok(ImagePlan::LocalBuild(plan_local_build(
                name,
                containerfile,
                context,
                images_dir,
                version,
            )?))
        }
        ImageDefinition::Containerfile {
            containerfile,
            context,
        } => Ok(ImagePlan::LocalBuild(plan_local_build(
            name,
            containerfile,
            context,
            images_dir,
            version,
        )?)),
        ImageDefinition::Prebuilt { reference } => Ok(ImagePlan::Prebuilt { reference }),
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

fn report<T>(result: Result<T, String>) -> Result<T, i32> {
    result.map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })
}

pub fn image_exists(podman: &Path, reference: &str) -> Result<bool, String> {
    let status = Command::new(podman)
        .args(["image", "exists", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    Ok(status.success())
}

/// Resolve the local image ID/digest used to detect rebuilt tags.
pub fn image_id(podman: &Path, reference: &str) -> Result<String, String> {
    let output = Command::new(podman)
        .args(["image", "inspect", "--format", "{{.Id}}", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("podman image inspect failed");
        return Err(format!("could not inspect image `{reference}`: {detail}"));
    }
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if id.is_empty() {
        return Err(format!(
            "podman image inspect returned no ID for `{reference}`"
        ));
    }
    Ok(id)
}

fn run_podman_display(
    podman: &Path,
    args: &[OsString],
    program: &str,
    failure: &str,
) -> Result<(), i32> {
    match Command::new(podman).args(args).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            eprintln!(
                "skybox: {failure} (exit {}) — project and session state were not changed",
                exit_code(status)
            );
            Err(exit_code(status).max(1))
        }
        Err(error) => {
            eprintln!("skybox: could not run {program}: {error}");
            Err(127)
        }
    }
}

fn build_local_image(
    podman: &Path,
    tag: &str,
    containerfile: &Path,
    context: &Path,
    base: Option<&BaseProfilePlan>,
    label: &str,
) -> Result<(), i32> {
    eprintln!(
        "skybox: building {label} ({tag}) from {}",
        containerfile.display()
    );
    let mut args: Vec<OsString> = vec![
        OsString::from("build"),
        OsString::from("--tag"),
        OsString::from(tag),
    ];
    if let Some(base) = base {
        args.push(OsString::from("--build-arg"));
        args.push(OsString::from(format!("SKYBOX_BASE={}", base.tag)));
    }
    args.push(OsString::from("--file"));
    args.push(containerfile.as_os_str().to_owned());
    args.push(context.as_os_str().to_owned());
    run_podman_display(
        podman,
        &args,
        "podman build",
        &format!("image build failed for `{label}`"),
    )
}

/// Prepare an image locally. Local Containerfile builds always invoke
/// `podman build` so Podman's layer cache detects Containerfile, context, and
/// base changes. Any failure is fatal before session/project state is modified.
pub fn prepare_image(
    podman: &Path,
    config: &Config,
    name: &str,
    images_dir: &Path,
    version: &str,
) -> Result<PreparedImage, i32> {
    let plan = report(plan_image(config, name, images_dir, version))?;
    match plan {
        ImagePlan::LocalBuild(local) => {
            if let Some(base) = &local.base {
                build_local_image(
                    podman,
                    &base.tag,
                    &base.containerfile,
                    &base.context,
                    None,
                    &format!("base profile `{}`", base.profile.id()),
                )?;
            }
            build_local_image(
                podman,
                &local.tag,
                &local.containerfile,
                &local.context,
                local.base.as_ref(),
                &format!("image `{name}`"),
            )?;
            let id = report(image_id(podman, &local.tag))?;
            Ok(PreparedImage {
                reference: local.tag,
                id,
            })
        }
        ImagePlan::Prebuilt { reference } => {
            if !report(image_exists(podman, &reference))? {
                eprintln!("skybox: pulling image `{name}` ({reference})");
                let args = vec![OsString::from("pull"), OsString::from(reference.clone())];
                run_podman_display(
                    podman,
                    &args,
                    "podman pull",
                    &format!("image pull failed for `{name}`"),
                )?;
            }
            let id = report(image_id(podman, &reference))?;
            Ok(PreparedImage { reference, id })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn images_dir_defaults_to_the_compiled_layout_and_accepts_override() {
        let default = install::layout().images_dir();
        assert_eq!(images_dir_from(None), default);
        assert_eq!(images_dir_from(Some(OsString::from(""))), default);
        assert_eq!(
            images_dir_from(Some(OsString::from("/tmp/dev-images"))),
            PathBuf::from("/tmp/dev-images")
        );
    }

    #[test]
    fn base_profile_directive_parses_only_leading_comment_block() {
        assert_eq!(
            parse_base_profile_directive(
                "# description\n\n# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n"
            )
            .unwrap(),
            Some(BaseProfile::Arch1)
        );
        assert_eq!(
            parse_base_profile_directive("FROM scratch\n").unwrap(),
            None
        );
        assert_eq!(
            parse_base_profile_directive("FROM scratch\n# skybox-base: arch-1\n").unwrap(),
            None
        );
        assert!(parse_base_profile_directive("# skybox-base:\n")
            .unwrap_err()
            .contains("requires a profile name"));
        assert!(
            parse_base_profile_directive("# skybox-base: arch-1\n# skybox-base: arch-1\n")
                .unwrap_err()
                .contains("multiple")
        );
        let unknown = parse_base_profile_directive("# skybox-base: debian-1\n").unwrap_err();
        assert!(
            unknown.contains("unknown base profile `debian-1`"),
            "{unknown}"
        );
        assert!(unknown.contains("arch-1"), "{unknown}");
    }

    #[test]
    fn directory_discovery_is_strict_and_merges_images() {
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

        let mut images = BTreeMap::new();
        discover_images(&mut images, &root).unwrap();
        assert_eq!(
            images.get("rust"),
            Some(&ImageDefinition::Containerfile {
                containerfile: containerfile.clone(),
                context: rust_dir.clone(),
            })
        );

        // Missing images directory means no discovered images.
        let missing = temp.path().join("missing");
        discover_images(&mut images, &missing).unwrap();
    }

    #[test]
    fn directory_discovery_rejects_stray_invalid_reserved_empty_and_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("images");
        fs::create_dir_all(&root).unwrap();

        write_file(&root.join("stray.txt"), "not an image");
        let mut images = BTreeMap::new();
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("expected an image directory"), "{error}");
        fs::remove_file(root.join("stray.txt")).unwrap();

        fs::create_dir_all(root.join("Bad")).unwrap();
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("invalid image name"), "{error}");
        fs::remove_dir_all(root.join("Bad")).unwrap();

        fs::create_dir_all(root.join("default")).unwrap();
        write_file(&root.join("default/Containerfile"), "FROM scratch\n");
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("reserved"), "{error}");
        fs::remove_dir_all(root.join("default")).unwrap();

        fs::create_dir_all(root.join("empty")).unwrap();
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("Containerfile"), "{error}");
        fs::remove_dir_all(root.join("empty")).unwrap();

        fs::create_dir_all(root.join("rust")).unwrap();
        write_file(&root.join("rust/Containerfile"), "FROM scratch\n");
        images.insert(
            "rust".to_owned(),
            ImageDefinition::Prebuilt {
                reference: "docker.io/library/rust:1".to_owned(),
            },
        );
        let error = discover_images(&mut images, &root).unwrap_err();
        assert!(error.contains("defined both"), "{error}");
    }

    #[test]
    fn missing_config_file_still_discovers_images() {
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
        let image_dir = paths.user_images_dir().join("rust");
        fs::create_dir_all(&image_dir).unwrap();
        write_file(&image_dir.join("Containerfile"), "FROM scratch\n");
        let config = Config::load(&paths).unwrap();
        assert_eq!(config.default_image, "default");
        assert!(config.image_definition("rust").is_some());
    }

    #[test]
    fn image_plan_uses_version_tag_and_validates_builtin_base_profile() {
        let temp = tempfile::tempdir().unwrap();
        let images = temp.path().join("images");
        let default_dir = images.join("default");
        let base_dir = images.join("bases/arch-1");
        fs::create_dir_all(&default_dir).unwrap();
        fs::create_dir_all(&base_dir).unwrap();
        fs::write(
            default_dir.join("Containerfile"),
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        )
        .unwrap();
        fs::write(base_dir.join("Containerfile"), "FROM scratch\n").unwrap();

        let config = Config::default();
        assert_eq!(
            plan_image(&config, "default", &images, "9.9.9").unwrap(),
            ImagePlan::LocalBuild(LocalBuildPlan {
                tag: "localhost/skybox/default:9.9.9".to_owned(),
                containerfile: default_dir.join("Containerfile"),
                context: default_dir.clone(),
                base: Some(BaseProfilePlan {
                    profile: BaseProfile::Arch1,
                    tag: "localhost/skybox-base/arch-1:9.9.9".to_owned(),
                    containerfile: base_dir.join("Containerfile"),
                    context: base_dir.clone(),
                }),
            })
        );
        let error = plan_image(&Config::default(), "missing", &images, "9.9.9").unwrap_err();
        assert!(error.contains("unknown image"), "{error}");

        fs::remove_file(base_dir.join("Containerfile")).unwrap();
        let error = plan_image(&config, "default", &images, "9.9.9").unwrap_err();
        assert!(error.contains("base profile `arch-1`"), "{error}");

        fs::remove_file(default_dir.join("Containerfile")).unwrap();
        let error = plan_image(&config, "default", &images, "9.9.9").unwrap_err();
        assert!(error.contains("Containerfile"), "{error}");
    }

    #[test]
    fn image_plan_supports_standalone_base_profile_and_prebuilt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("config-images");
        let rust_context = root.join("rust");
        fs::create_dir_all(&rust_context).unwrap();
        let containerfile = rust_context.join("Containerfile");
        fs::write(
            &containerfile,
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        )
        .unwrap();
        let standalone_context = root.join("standalone");
        fs::create_dir_all(&standalone_context).unwrap();
        let standalone_file = standalone_context.join("Containerfile");
        fs::write(&standalone_file, "FROM scratch\n").unwrap();
        let images = temp.path().join("installed-images");
        let base_dir = images.join("bases/arch-1");
        fs::create_dir_all(&base_dir).unwrap();
        fs::write(base_dir.join("Containerfile"), "FROM scratch\n").unwrap();
        let text = format!(
            r#"{{"images":{{"rust":{{"containerfile":"{}","context":"{}"}},"standalone":{{"containerfile":"{}","context":"{}"}},"node":{{"image":"docker.io/library/node:24"}}}}}}"#,
            containerfile.display(),
            rust_context.display(),
            standalone_file.display(),
            standalone_context.display()
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(
            plan_image(&config, "rust", &images, "1.0.0").unwrap(),
            ImagePlan::LocalBuild(LocalBuildPlan {
                tag: "localhost/skybox/rust:1.0.0".to_owned(),
                containerfile,
                context: rust_context,
                base: Some(BaseProfilePlan {
                    profile: BaseProfile::Arch1,
                    tag: "localhost/skybox-base/arch-1:1.0.0".to_owned(),
                    containerfile: base_dir.join("Containerfile"),
                    context: base_dir,
                }),
            })
        );
        assert_eq!(
            plan_image(&config, "standalone", &images, "1.0.0").unwrap(),
            ImagePlan::LocalBuild(LocalBuildPlan {
                tag: "localhost/skybox/standalone:1.0.0".to_owned(),
                containerfile: standalone_file,
                context: standalone_context,
                base: None,
            })
        );
        assert_eq!(
            plan_image(&config, "node", &images, "1.0.0").unwrap(),
            ImagePlan::Prebuilt {
                reference: "docker.io/library/node:24".to_owned(),
            }
        );
        assert_eq!(
            base_image_tag("arch-1", "1.0.0"),
            "localhost/skybox-base/arch-1:1.0.0"
        );
    }
}
