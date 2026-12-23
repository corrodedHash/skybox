//! Host-side `skybox image` CLI for reviewing and approving suggestions.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use skybox_types::session::{ContainerfileSuggestion, ImageKind};

use crate::config::Config;
use crate::image_descriptor::describe_image;
use crate::image_suggestion;
use crate::images;
use crate::line_diff::render_line_diff;
use crate::paths::Paths;
use crate::session::{self, SessionRecord};
use crate::table;
use crate::{load_paths, load_paths_and_config, resolve_target_record, wants_help};

fn print_image_usage() {
    println!(
        "skybox image — review and approve or discard pending Containerfile suggestions\n\
         \n\
         Usage:\n\
         \x20\x20skybox image suggestions                     list pending suggestions across sessions\n\
         \x20\x20skybox image diff [project|id]               show a pending suggestion and line diff\n\
         \x20\x20skybox image approve [project|id] [--as <name>]  apply a pending suggestion on the host\n\
         \x20\x20skybox image reject [project|id]              discard a pending suggestion\n\
         \n\
         Agent tool `suggest_containerfile` records a proposal in the session's data\n\
         directory; only these human-run host commands modify image definitions. Approval\n\
         does not run Podman or build an image: the next `skybox` launch does."
    );
}

pub fn image_command(args: &[OsString]) -> Result<(), i32> {
    let Some(subcommand) = args.first() else {
        eprintln!(
            "skybox: `skybox image` requires a subcommand (`suggestions`, `diff`, `approve`, `reject`)"
        );
        return Err(2);
    };
    if wants_help(subcommand) {
        print_image_usage();
        return Ok(());
    }
    match subcommand.to_str() {
        Some("suggestions") => image_suggestions_command(&args[1..]),
        Some("diff") => image_diff_command(&args[1..]),
        Some("approve") => image_approve_command(&args[1..]),
        Some("reject") => image_reject_command(&args[1..]),
        Some(other) => {
            eprintln!(
                "skybox: unknown image subcommand `{other}` — use `skybox image suggestions|diff|approve|reject`"
            );
            Err(2)
        }
        None => {
            eprintln!("skybox: image subcommand must be valid UTF-8");
            Err(2)
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ImageTargetArgs {
    target: Option<OsString>,
    as_name: Option<String>,
    help: bool,
}

fn parse_image_target_args(args: &[OsString], allow_as: bool) -> Result<ImageTargetArgs, String> {
    let mut parsed = ImageTargetArgs::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.to_str() {
            Some("--help") | Some("-h") => {
                parsed.help = true;
                index += 1;
            }
            Some("--as") if allow_as => {
                if parsed.as_name.is_some() {
                    return Err("`--as` may be given only once".to_owned());
                }
                let Some(value) = args.get(index + 1) else {
                    return Err("`--as` requires an image name".to_owned());
                };
                let Some(text) = value.to_str().filter(|text| !text.is_empty()) else {
                    return Err("`--as` requires a non-empty UTF-8 image name".to_owned());
                };
                parsed.as_name = Some(text.to_owned());
                index += 2;
            }
            Some(text) if allow_as && text.starts_with("--as=") => {
                if parsed.as_name.is_some() {
                    return Err("`--as` may be given only once".to_owned());
                }
                let value = &text["--as=".len()..];
                if value.is_empty() {
                    return Err("`--as` requires a non-empty image name".to_owned());
                }
                parsed.as_name = Some(value.to_owned());
                index += 1;
            }
            Some(text) if text.starts_with('-') => {
                return Err(format!("unknown option `{text}`"));
            }
            _ => {
                if parsed.target.is_some() {
                    return Err("takes at most one project or session id".to_owned());
                }
                parsed.target = Some(arg.clone());
                index += 1;
            }
        }
    }
    Ok(parsed)
}

fn image_suggestions_command(args: &[OsString]) -> Result<(), i32> {
    if let Some(first) = args.first() {
        if wants_help(first) && args.len() == 1 {
            print_image_usage();
            return Ok(());
        }
    }
    if !args.is_empty() {
        eprintln!("skybox: `skybox image suggestions` takes no arguments");
        return Err(2);
    }
    let paths = load_paths()?;
    let records = session::list_records(&paths).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    let mut rows: Vec<Vec<String>> = Vec::new();
    for record in &records {
        let Some(suggestion) =
            session::load_pending_suggestion(&paths, &record.session_id).map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?
        else {
            continue;
        };
        let project = record
            .projects
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let summary = suggestion
            .summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        rows.push(vec![
            project,
            record.session_id.clone(),
            suggestion.target.name.clone(),
            summary,
        ]);
    }
    if rows.is_empty() {
        println!("skybox: no pending Containerfile suggestions");
        return Ok(());
    }
    table::print_table(&["PROJECT", "SESSION", "IMAGE", "SUMMARY"], &rows);
    println!(
        "inspect: skybox image diff <project|id>; apply: skybox image approve <project|id>"
    );
    Ok(())
}

struct ResolvedSessionImage {
    descriptor: skybox_types::session::ImageDescriptor,
    images_dir: PathBuf,
}

fn resolve_session_image(
    config: &Config,
    record: &SessionRecord,
) -> Result<ResolvedSessionImage, String> {
    let project = record
        .projects
        .first()
        .ok_or_else(|| "session record has no project path".to_owned())?;
    let effective_image = match &record.image_override {
        Some(name) => {
            config.validate_image_name(name)?;
            name.clone()
        }
        None => config.resolve_name(None, project)?,
    };
    let images_dir = images::images_dir();
    let version = env!("CARGO_PKG_VERSION");
    let plan = images::plan_image(config, &effective_image, &images_dir, version)?;
    let descriptor = describe_image(config, &effective_image, &plan, None)?;
    Ok(ResolvedSessionImage {
        descriptor,
        images_dir,
    })
}

struct PendingSuggestion {
    record: SessionRecord,
    suggestion: ContainerfileSuggestion,
}

impl PendingSuggestion {
    fn load(paths: &Paths, target: Option<&std::ffi::OsStr>) -> Result<Self, i32> {
        let record = resolve_target_record(paths, target)?;
        let suggestion = match session::load_pending_suggestion(paths, &record.session_id) {
            Ok(Some(suggestion)) => suggestion,
            Ok(None) => {
                eprintln!(
                    "skybox: no pending Containerfile suggestion for session {}",
                    record.session_id
                );
                return Err(1);
            }
            Err(error) => {
                eprintln!("skybox: {error}");
                return Err(1);
            }
        };
        Ok(Self { record, suggestion })
    }

    fn mismatch(&self, resolved: &ResolvedSessionImage) -> Option<String> {
        let editable = resolved.descriptor.editable_path().map(str::to_owned);
        let mut differences = Vec::new();
        if self.suggestion.target.name != resolved.descriptor.name {
            differences.push(format!(
                "image changed from `{}` to `{}`",
                self.suggestion.target.name, resolved.descriptor.name
            ));
        }
        if self.suggestion.target.reference != resolved.descriptor.reference {
            differences.push(format!(
                "reference changed from `{}` to `{}`",
                self.suggestion.target.reference, resolved.descriptor.reference
            ));
        }
        if self.suggestion.target.kind != resolved.descriptor.kind {
            differences.push(format!(
                "kind changed from `{}` to `{}`",
                self.suggestion.target.kind.as_str(),
                resolved.descriptor.kind.as_str()
            ));
        }
        if self.suggestion.target.source != editable {
            differences.push("editable Containerfile source path changed".to_owned());
        }
        if self.suggestion.digest != resolved.descriptor.digest {
            differences.push("Containerfile snapshot digest changed".to_owned());
        }
        if differences.is_empty() {
            None
        } else {
            Some(differences.join("; "))
        }
    }
}

enum SuggestionDestination {
    InPlace(PathBuf),
    NewUserImage { name: String, path: PathBuf },
}

fn suggestion_destination(
    paths: &Paths,
    resolved: &ResolvedSessionImage,
    as_name: Option<&str>,
) -> Result<SuggestionDestination, String> {
    match resolved.descriptor.kind {
        ImageKind::Containerfile => {
            if as_name.is_some() {
                return Err(
                    "`--as` is only used when approving a built-in or prebuilt image suggestion"
                        .to_owned(),
                );
            }
            let source = resolved
                .descriptor
                .editable_path()
                .ok_or_else(|| "current image plan has no editable Containerfile".to_owned())?;
            Ok(SuggestionDestination::InPlace(PathBuf::from(source)))
        }
        ImageKind::Builtin | ImageKind::Prebuilt => {
            let name = match as_name {
                Some(name) => name.to_owned(),
                None => format!("{}-custom", resolved.descriptor.name),
            };
            let path = paths.user_images_dir().join(&name).join("Containerfile");
            Ok(SuggestionDestination::NewUserImage { name, path })
        }
    }
}

fn print_stale_warning(details: &str) {
    println!(
        "warning: pending Containerfile suggestion is stale: {details}; \
         `skybox image approve` will refuse it until discarded with `skybox image reject` \
         and suggested again"
    );
}

fn image_diff_command(args: &[OsString]) -> Result<(), i32> {
    let parsed = parse_image_target_args(args, false).map_err(|error| {
        eprintln!("skybox: `skybox image diff` {error}");
        2
    })?;
    if parsed.help {
        print_image_usage();
        return Ok(());
    }
    let (paths, config) = load_paths_and_config()?;
    let pending = PendingSuggestion::load(&paths, parsed.target.as_deref())?;
    let resolved = resolve_session_image(&config, &pending.record);
    let mismatch = match &resolved {
        Ok(resolved) => pending.mismatch(resolved),
        Err(error) => Some(format!("current session image could not be resolved: {error}")),
    };
    let destination = match &resolved {
        Ok(resolved) => Some(suggestion_destination(&paths, resolved, None).map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?),
        Err(_) => None,
    };

    println!(
        "target image: {} ({}, {})",
        pending.suggestion.target.name,
        pending.suggestion.target.reference,
        pending.suggestion.target.kind.as_str()
    );
    match &destination {
        Some(SuggestionDestination::InPlace(path)) => {
            println!("destination: replace {} in place", path.display());
        }
        Some(SuggestionDestination::NewUserImage { name, path }) => {
            println!(
                "destination: new user image `{name}` at {}",
                path.display()
            );
        }
        None => match pending.suggestion.target.source.as_deref() {
            Some(source) => println!("destination: replace {source} in place"),
            None => println!(
                "destination: new user image `{}-custom` (current image unresolved)",
                pending.suggestion.target.name
            ),
        },
    }
    println!("summary: {}", pending.suggestion.summary);
    if let Some(details) = mismatch {
        print_stale_warning(&details);
    }

    let (old_content, old_label) = match &resolved {
        Ok(resolved) => {
            let editable = resolved
                .descriptor
                .containerfiles
                .iter()
                .find(|entry| entry.editable);
            if editable.is_some_and(|entry| entry.content.is_none()) {
                println!(
                    "note: the current editable Containerfile content is unavailable (exceeds the inline bound)"
                );
            }
            (
                editable.and_then(|entry| entry.content.as_deref()),
                editable
                    .map(|entry| entry.path.clone())
                    .or_else(|| pending.suggestion.target.source.clone())
                    .unwrap_or_else(|| "/dev/null".to_owned()),
            )
        }
        Err(_) => (
            None,
            pending
                .suggestion
                .target
                .source
                .clone()
                .unwrap_or_else(|| "/dev/null".to_owned()),
        ),
    };
    let new_label = match destination.as_ref() {
        Some(SuggestionDestination::InPlace(path)) => path.display().to_string(),
        Some(SuggestionDestination::NewUserImage { path, .. }) => path.display().to_string(),
        None => pending
            .suggestion
            .target
            .source
            .clone()
            .unwrap_or_else(|| {
                format!(
                    "{}/Containerfile",
                    pending.suggestion.target.name
                )
            }),
    };
    print!(
        "{}",
        render_line_diff(
            old_content.unwrap_or_default(),
            &pending.suggestion.containerfile,
            &old_label,
            &new_label
        )
    );
    Ok(())
}

fn image_reject_command(args: &[OsString]) -> Result<(), i32> {
    let parsed = parse_image_target_args(args, false).map_err(|error| {
        eprintln!("skybox: `skybox image reject` {error}");
        2
    })?;
    if parsed.help {
        print_image_usage();
        return Ok(());
    }
    let paths = load_paths()?;
    let pending = PendingSuggestion::load(&paths, parsed.target.as_deref())?;
    let removed = session::remove_pending_suggestion(&paths, &pending.record.session_id)
        .map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;
    if !removed {
        eprintln!(
            "skybox: no pending Containerfile suggestion for session {}",
            pending.record.session_id
        );
        return Err(1);
    }
    println!(
        "skybox: rejected pending Containerfile suggestion for session {} (no image files changed)",
        pending.record.session_id
    );
    Ok(())
}

fn image_approve_command(args: &[OsString]) -> Result<(), i32> {
    let parsed = parse_image_target_args(args, true).map_err(|error| {
        eprintln!("skybox: `skybox image approve` {error}");
        2
    })?;
    if parsed.help {
        print_image_usage();
        return Ok(());
    }
    let (paths, config) = load_paths_and_config()?;
    let pending = PendingSuggestion::load(&paths, parsed.target.as_deref())?;
    let resolved = resolve_session_image(&config, &pending.record).map_err(|error| {
        eprintln!("skybox: {error}");
        1
    })?;
    if let Some(details) = pending.mismatch(&resolved) {
        eprintln!(
            "skybox: pending Containerfile suggestion is stale: {details} — \
             discard it with `skybox image reject` and ask the agent to suggest again"
        );
        return Err(1);
    }
    image_suggestion::validate_containerfile_proposal(
        &pending.suggestion.containerfile,
        &resolved.images_dir,
    )
    .map_err(|error| {
        eprintln!("skybox: invalid proposed Containerfile: {error}");
        1
    })?;
    let destination = suggestion_destination(&paths, &resolved, parsed.as_name.as_deref())
        .map_err(|error| {
            eprintln!("skybox: {error}");
            1
        })?;

    match destination {
        SuggestionDestination::InPlace(path) => {
            image_suggestion::replace_user_containerfile(
                &path,
                &pending.suggestion.containerfile,
            )
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            session::remove_pending_suggestion(&paths, &pending.record.session_id).map_err(
                |error| {
                    eprintln!(
                        "skybox: Containerfile was updated, but the pending suggestion could not be removed: {error}"
                    );
                    1
                },
            )?;
            println!(
                "skybox: approved Containerfile suggestion for session {}: updated {}",
                pending.record.session_id,
                path.display()
            );
            println!(
                "skybox: the next `skybox` launch rebuilds the image and recreates the container if needed"
            );
            Ok(())
        }
        SuggestionDestination::NewUserImage { name, .. } => {
            image_suggestion::validate_new_user_image_name(
                &config,
                &paths.user_images_dir(),
                &name,
            )
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            let created = image_suggestion::materialize_user_image(
                &paths.user_images_dir(),
                &name,
                &pending.suggestion.containerfile,
            )
            .map_err(|error| {
                eprintln!("skybox: {error}");
                1
            })?;
            let state_dir = paths.session_state_dir(&pending.record.session_id);
            let mut updated = pending.record.clone();
            updated.image_override = Some(name.clone());
            if let Err(error) = session::write_record(&state_dir, &updated) {
                if let Some(directory) = created.parent() {
                    let _ = fs::remove_dir_all(directory);
                }
                eprintln!(
                    "skybox: could not record session image override: {error} — removed {}",
                    created
                        .parent()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "the new image directory".to_owned())
                );
                return Err(1);
            }
            session::remove_pending_suggestion(&paths, &pending.record.session_id).map_err(
                |error| {
                    eprintln!(
                        "skybox: new user image `{name}` was created and recorded, but the pending suggestion could not be removed: {error}"
                    );
                    1
                },
            )?;
            println!(
                "skybox: approved Containerfile suggestion for session {}: created new user image `{name}` at {}",
                pending.record.session_id,
                created.display()
            );
            println!(
                "skybox: this session's image is now `{name}` (stored as image_override); the next `skybox` launch builds it and recreates the container if needed"
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_target_args_parse_as_and_reject_extra_or_unknown_arguments() {
        let parsed = parse_image_target_args(
            &[
                OsString::from("my-app-0123456789ab"),
                OsString::from("--as"),
                OsString::from("custom"),
            ],
            true,
        )
        .unwrap();
        assert_eq!(parsed.target, Some(OsString::from("my-app-0123456789ab")));
        assert_eq!(parsed.as_name.as_deref(), Some("custom"));
        assert!(!parsed.help);

        let equals = parse_image_target_args(&[OsString::from("--as=other")], true).unwrap();
        assert_eq!(equals.as_name.as_deref(), Some("other"));
        assert!(parse_image_target_args(&[OsString::from("--as")], true).is_err());
        assert!(
            parse_image_target_args(&[OsString::from("--as"), OsString::from("a")], false)
                .unwrap_err()
                .contains("unknown option")
        );
        assert!(parse_image_target_args(
            &[OsString::from("one"), OsString::from("two")],
            true
        )
        .unwrap_err()
        .contains("at most one"));
    }
}
