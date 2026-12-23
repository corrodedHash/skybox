//! Host approval and descriptor integration tests for Containerfile suggestions.

mod common;

use common::*;
use std::fs;

#[test]
fn user_containerfile_suggestion_round_trip_approves_in_place_and_recreates() {
    let env = FakeEnv::new();
    let project = env.project("rust-app");
    let image_dir = env.config.join("skybox/images/rust");
    fs::create_dir_all(&image_dir).unwrap();
    let containerfile = image_dir.join("Containerfile");
    let original =
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN echo old\n";
    fs::write(&containerfile, original).unwrap();
    let config_path = env.config.join("skybox/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        serde_json::to_string(&serde_json::json!({
            "projects": { project.display().to_string(): "rust" }
        }))
        .unwrap(),
    )
    .unwrap();

    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let state_marker = data_dir.join("home/history");
    fs::write(&state_marker, "keep").unwrap();
    let invocations = env.podman_invocations();
    let first_run = run_invocations(&invocations, true)
        .last()
        .copied()
        .expect("persistent run");
    let descriptor = run_image_descriptor(first_run);
    assert_eq!(descriptor.name, "rust");
    assert_eq!(
        descriptor.kind,
        skybox_types::session::ImageKind::Containerfile
    );
    assert_eq!(
        descriptor.reference,
        format!("localhost/skybox/rust:{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(descriptor.context.as_deref(), Some(image_dir.to_str().unwrap()));
    assert_eq!(descriptor.containerfiles.len(), 2);
    let editable = descriptor
        .containerfiles
        .iter()
        .find(|entry| entry.editable)
        .expect("editable image containerfile");
    assert_eq!(editable.content.as_deref(), Some(original));
    assert_eq!(editable.path, containerfile.display().to_string());
    assert_eq!(
        descriptor.suggestion_path.as_deref(),
        Some(
            data_dir
                .join("suggestions/containerfile.json")
                .to_str()
                .unwrap()
        )
    );
    assert_eq!(value_after(first_run, "--volume").len(), 7);
    let build_count_before = env
        .podman_invocations()
        .iter()
        .filter(|args| args.first().map(String::as_str) == Some("build"))
        .count();

    let proposed =
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN echo new\n";
    let suggestion_path = write_suggestion(&descriptor, &data_dir, proposed, "update layer");
    let base_profile =
        env.temp.path().join("images/bases/arch-1/Containerfile");
    let base_original = fs::read_to_string(&base_profile).unwrap();

    let list = assert_ok(&env.skybox(&project, &["image", "suggestions"]));
    assert!(list.contains("rust-app"), "{list}");
    assert!(list.contains(&id), "{list}");
    assert!(list.contains("rust"), "{list}");
    assert!(list.contains("update layer"), "{list}");

    let podman_before = env.podman_invocations().len();
    let diff = assert_ok(&env.skybox(&project, &["image", "diff"]));
    assert!(diff.contains("target image: rust"), "{diff}");
    assert!(
        diff.contains(&containerfile.display().to_string()),
        "{diff}"
    );
    assert!(diff.contains("summary: update layer"), "{diff}");
    assert!(diff.contains("-RUN echo old"), "{diff}");
    assert!(diff.contains("+RUN echo new"), "{diff}");
    assert_eq!(fs::read_to_string(&containerfile).unwrap(), original);
    assert_eq!(env.podman_invocations().len(), podman_before);

    // `--as` is refused for a user Containerfile suggestion.
    let refused_as = env.skybox(&project, &["image", "approve", "--as", "other"]);
    assert!(!refused_as.status.success());
    assert!(stderr(&refused_as).contains("--as"), "{}", stderr(&refused_as));
    assert_eq!(fs::read_to_string(&containerfile).unwrap(), original);
    assert!(suggestion_path.exists());

    let approve = assert_ok(&env.skybox(&project, &["image", "approve"]));
    assert!(approve.contains("updated"), "{approve}");
    assert!(
        approve.contains(&containerfile.display().to_string()),
        "{approve}"
    );
    assert_eq!(fs::read_to_string(&containerfile).unwrap(), proposed);
    assert_eq!(fs::read_to_string(&base_profile).unwrap(), base_original);
    assert!(!suggestion_path.exists());
    assert_eq!(
        env.podman_invocations().len(),
        podman_before,
        "host approval must not invoke podman"
    );
    assert_eq!(env.record(&project)["image_override"], serde_json::Value::Null);

    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    let build_count_after = invocations
        .iter()
        .filter(|args| args.first().map(String::as_str) == Some("build"))
        .count();
    assert!(build_count_after > build_count_before);
    assert!(invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("rm")));
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 2);
    let updated = run_image_descriptor(runs.last().unwrap());
    let updated_editable = updated
        .containerfiles
        .iter()
        .find(|entry| entry.editable)
        .unwrap();
    assert_eq!(updated_editable.content.as_deref(), Some(proposed));
    assert_ne!(updated.digest, descriptor.digest);
    assert_eq!(fs::read_to_string(&state_marker).unwrap(), "keep");
    assert!(!suggestion_path.exists());

    // A suggestion whose snapshot no longer matches is refused as stale.
    let stale_path = write_suggestion(
        &updated,
        &data_dir,
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN echo stale\n",
        "stale change",
    );
    let externally_edited = format!("{proposed}RUN echo host-edit\n");
    fs::write(&containerfile, &externally_edited).unwrap();
    let podman_before_stale = env.podman_invocations().len();
    let stale_diff = assert_ok(&env.skybox(&project, &["image", "diff"]));
    assert!(
        stale_diff.contains("warning: pending Containerfile suggestion is stale"),
        "{stale_diff}"
    );
    assert!(
        stale_diff.contains("snapshot digest changed"),
        "{stale_diff}"
    );
    assert!(stale_diff.contains("target image: rust"), "{stale_diff}");
    assert!(stale_diff.contains("summary: stale change"), "{stale_diff}");
    assert!(stale_diff.contains("+RUN echo stale"), "{stale_diff}");
    assert_eq!(
        fs::read_to_string(&containerfile).unwrap(),
        externally_edited,
        "diff on a stale suggestion must not write"
    );
    assert_eq!(env.podman_invocations().len(), podman_before_stale);
    let stale = env.skybox(&project, &["image", "approve"]);
    assert!(!stale.status.success());
    assert!(stderr(&stale).contains("stale"), "{}", stderr(&stale));
    assert_eq!(
        fs::read_to_string(&containerfile).unwrap(),
        externally_edited
    );
    assert!(stale_path.exists());
    assert_eq!(env.podman_invocations().len(), podman_before_stale);
    assert_eq!(env.record(&project)["image_override"], serde_json::Value::Null);
}

#[test]
fn builtin_suggestion_materializes_user_image_and_sets_session_override() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let invocations = env.podman_invocations();
    let descriptor = run_image_descriptor(
        run_invocations(&invocations, true)
            .last()
            .copied()
            .expect("persistent run"),
    );
    assert_eq!(descriptor.name, "default");
    assert_eq!(descriptor.kind, skybox_types::session::ImageKind::Builtin);
    assert_eq!(descriptor.containerfiles.len(), 2);
    let builtin_path = descriptor.editable_path().unwrap().to_owned();
    let builtin_original = fs::read_to_string(&builtin_path).unwrap();
    let package_default = env.temp.path().join("images/default/Containerfile");
    let package_original = fs::read_to_string(&package_default).unwrap();

    let proposed =
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN echo built-in variant\n";
    let suggestion_path =
        write_suggestion(&descriptor, &data_dir, proposed, "custom built-in layer");
    let diff = assert_ok(&env.skybox(&project, &["image", "diff"]));
    assert!(diff.contains("default-custom"), "{diff}");
    assert!(diff.contains(&builtin_path), "{diff}");
    assert!(diff.contains("+RUN echo built-in variant"), "{diff}");

    let podman_before = env.podman_invocations().len();
    let approve = assert_ok(&env.skybox(&project, &["image", "approve"]));
    assert!(approve.contains("default-custom"), "{approve}");
    assert_eq!(env.podman_invocations().len(), podman_before);
    let created = env.config.join("skybox/images/default-custom/Containerfile");
    assert_eq!(fs::read_to_string(&created).unwrap(), proposed);
    assert_eq!(fs::read_to_string(&builtin_path).unwrap(), builtin_original);
    assert_eq!(fs::read_to_string(&package_default).unwrap(), package_original);
    assert!(!suggestion_path.exists());
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::String("default-custom".to_owned())
    );
    assert_eq!(env.record(&project)["session_id"], id);

    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    assert!(invocations.iter().any(|args| {
        args.first().map(String::as_str) == Some("build")
            && args.contains(&format!(
                "localhost/skybox/default-custom:{}",
                env!("CARGO_PKG_VERSION")
            ))
    }));
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 2);
    let updated = run_image_descriptor(runs.last().unwrap());
    assert_eq!(updated.name, "default-custom");
    assert_eq!(
        updated.kind,
        skybox_types::session::ImageKind::Containerfile
    );
    assert_eq!(updated.containerfiles.len(), 2);
    assert_eq!(
        updated
            .containerfiles
            .iter()
            .find(|entry| entry.editable)
            .and_then(|entry| entry.content.as_deref()),
        Some(proposed)
    );
}

#[test]
fn approval_honors_as_name_and_refuses_reserved_existing_and_invalid_proposals() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &[]));
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    let invocations = env.podman_invocations();
    let descriptor = run_image_descriptor(
        run_invocations(&invocations, true)
            .last()
            .copied()
            .expect("persistent run"),
    );
    let proposed = "FROM scratch\n";
    write_suggestion(
        &descriptor,
        &data_dir,
        proposed,
        "materialize with explicit name",
    );
    let record_before = env.record(&project);
    let podman_before = env.podman_invocations().len();

    // Invalid base-profile directive is refused before any changes.
    let invalid_path = write_suggestion(
        &descriptor,
        &data_dir,
        "# skybox-base: nope\nFROM scratch\n",
        "bad base",
    );
    let invalid = env.skybox(&project, &["image", "approve"]);
    assert!(!invalid.status.success());
    assert!(
        stderr(&invalid).contains("unknown base profile"),
        "{}",
        stderr(&invalid)
    );
    assert!(invalid_path.exists());
    assert!(!env.config.join("skybox/images/default-custom").exists());
    assert_eq!(env.record(&project), record_before);

    // Restore the valid suggestion for name refusal checks.
    let suggestion_path =
        write_suggestion(&descriptor, &data_dir, proposed, "materialize with explicit name");
    let reserved = env.skybox(&project, &["image", "approve", "--as", "default"]);
    assert!(!reserved.status.success());
    assert!(stderr(&reserved).contains("reserved"), "{}", stderr(&reserved));
    assert!(suggestion_path.exists());
    assert_eq!(env.record(&project), record_before);

    let taken_dir = env.config.join("skybox/images/taken");
    fs::create_dir_all(&taken_dir).unwrap();
    fs::write(taken_dir.join("Containerfile"), "FROM scratch\n").unwrap();
    let taken = env.skybox(&project, &["image", "approve", "--as", "taken"]);
    assert!(!taken.status.success());
    assert!(stderr(&taken).contains("already exists"), "{}", stderr(&taken));
    assert!(suggestion_path.exists());
    assert_eq!(env.record(&project), record_before);
    // Existing user image directory with a valid name is refused too.
    let existing_dir = env.config.join("skybox/images/unconfigured");
    fs::create_dir_all(&existing_dir).unwrap();
    fs::write(existing_dir.join("Containerfile"), "FROM scratch\n").unwrap();
    let existing = env.skybox(&project, &["image", "approve", "--as", "unconfigured"]);
    assert!(!existing.status.success());
    assert!(
        stderr(&existing).contains("already exists"),
        "{}",
        stderr(&existing)
    );
    assert!(suggestion_path.exists());

    let extra = env.skybox(&project, &["image", "approve", "one", "two"]);
    assert_eq!(extra.status.code(), Some(2));
    let missing_value = env.skybox(&project, &["image", "approve", "--as"]);
    assert_eq!(missing_value.status.code(), Some(2));
    let unknown_option = env.skybox(&project, &["image", "approve", "--unknown"]);
    assert_eq!(unknown_option.status.code(), Some(2));
    assert_eq!(env.podman_invocations().len(), podman_before);

    // If recording the session override fails, the materialized image is
    // rolled back and the pending suggestion remains intact.
    let blocker = env.temp.path().join("record-blocker");
    fs::write(&blocker, "{}").unwrap();
    std::os::unix::fs::symlink(&blocker, state_dir.join("record.json.tmp")).unwrap();
    let rollback = env.skybox(&project, &["image", "approve", "--as", "rollback-test"]);
    assert!(!rollback.status.success());
    assert!(
        stderr(&rollback).contains("could not record session image override"),
        "{}",
        stderr(&rollback)
    );
    assert!(!env.config.join("skybox/images/rollback-test").exists());
    assert!(suggestion_path.exists());
    assert_eq!(env.record(&project), record_before);
    fs::remove_file(state_dir.join("record.json.tmp")).unwrap();

    let approve = assert_ok(&env.skybox(&project, &["image", "approve", "--as", "my-rust"]));
    assert!(approve.contains("my-rust"), "{approve}");
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::String("my-rust".to_owned())
    );
    let created = env.config.join("skybox/images/my-rust/Containerfile");
    assert_eq!(fs::read_to_string(&created).unwrap(), proposed);
    assert!(!suggestion_path.exists());
    assert_eq!(env.podman_invocations().len(), podman_before);
    let _ = invalid_path;
}

#[test]
fn image_reject_removes_only_suggestion_and_refuses_unknown_or_ambiguous_targets() {
    let env = FakeEnv::new();
    let first = env.project("one/app");
    let second = env.project("two/app");
    assert_ok(&env.skybox(&first, &[]));
    assert_ok(&env.skybox(&second, &[]));
    let (first_id, first_data, first_state, _) = env.session_dirs(&first);
    let invocations = env.podman_invocations();
    let descriptor = run_image_descriptor(
        run_invocations(&invocations, true)
            .last()
            .copied()
            .expect("persistent run"),
    );
    let proposed =
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\nRUN echo rejected\n";
    let suggestion_path =
        write_suggestion(&descriptor, &first_data, proposed, "to be rejected");
    let record_before = env.record(&first);
    let podman_before = env.podman_invocations().len();

    let reject = assert_ok(&env.skybox(&first, &["image", "reject"]));
    assert!(reject.contains("rejected"), "{reject}");
    assert!(!suggestion_path.exists());
    assert_eq!(env.record(&first), record_before);
    assert_eq!(env.podman_invocations().len(), podman_before);
    assert!(first_state.join("record.json").is_file());
    assert!(!env.config.join("skybox/images").exists());

    // No pending suggestion now.
    for args in [
        &["image", "diff"][..],
        &["image", "approve"][..],
        &["image", "reject"][..],
    ] {
        let output = env.skybox(&first, args);
        assert!(!output.status.success(), "{args:?}");
        assert!(
            stderr(&output).contains("no pending Containerfile suggestion"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    assert_eq!(env.podman_invocations().len(), podman_before);

    // Unknown target, ambiguous basename, and extra arguments refuse.
    let unknown = env.skybox(&first, &["image", "diff", "does-not-exist"]);
    assert!(!unknown.status.success());
    assert!(stderr(&unknown).contains("no skybox session"), "{}", stderr(&unknown));
    let ambiguous = env.skybox(env.temp.path(), &["image", "diff", "app"]);
    assert!(!ambiguous.status.success());
    assert!(stderr(&ambiguous).contains("ambiguous"), "{}", stderr(&ambiguous));
    let extra = env.skybox(&first, &["image", "diff", first_id.as_str(), "extra"]);
    assert_eq!(extra.status.code(), Some(2));
    let suggestions_extra = env.skybox(&first, &["image", "suggestions", "extra"]);
    assert_eq!(suggestions_extra.status.code(), Some(2));
    let no_pending = assert_ok(&env.skybox(&first, &["image", "suggestions"]));
    assert!(
        no_pending.contains("no pending Containerfile suggestions"),
        "{no_pending}"
    );
}

#[test]
fn one_off_opencode_descriptor_includes_suggestion_path_only_for_known_sessions() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let standalone = env.project("standalone");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let container = env.fake.join("containers").join(format!("skybox-{id}"));
    fs::write(container.join("running"), "false\n").unwrap();

    assert_ok(&env.skybox(&project, &["opencode", "--help"]));
    let invocations = env.podman_invocations();
    let known_run = run_invocations(&invocations, false)
        .last()
        .copied()
        .expect("known-session one-off run");
    let known_descriptor = run_image_descriptor(known_run);
    assert_eq!(
        known_descriptor.suggestion_path.as_deref(),
        Some(
            data_dir
                .join("suggestions/containerfile.json")
                .to_str()
                .unwrap()
        )
    );
    assert_eq!(known_descriptor.name, "default");
    assert_eq!(
        known_descriptor.kind,
        skybox_types::session::ImageKind::Builtin
    );
    assert_eq!(known_descriptor.containerfiles.len(), 2);
    assert!(
        known_descriptor
            .containerfiles
            .iter()
            .any(|entry| entry.editable)
    );

    assert_ok(&env.skybox(&standalone, &["opencode", "--help"]));
    let invocations = env.podman_invocations();
    let standalone_run = run_invocations(&invocations, false)
        .last()
        .copied()
        .expect("standalone one-off run");
    let standalone_descriptor = run_image_descriptor(standalone_run);
    assert_eq!(standalone_descriptor.suggestion_path, None);
    assert_eq!(standalone_descriptor.name, "default");
    assert_eq!(
        standalone_descriptor.containerfiles.len(),
        2,
        "one-off containers still receive visibility of the image definition"
    );
    let (_, standalone_data, standalone_state, _) = env.session_dirs(&standalone);
    assert!(!standalone_data.exists());
    assert!(!standalone_state.exists());
}

#[test]
fn prebuilt_suggestion_materializes_user_image_and_records_override() {
    let env = FakeEnv::new();
    let project = env.project("node-app");
    let config_path = env.config.join("skybox/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        serde_json::to_string(&serde_json::json!({
            "images": {
                "node": { "image": "docker.io/library/node:24" }
            },
            "projects": { project.display().to_string(): "node" }
        }))
        .unwrap(),
    )
    .unwrap();
    assert_ok(&env.skybox(&project, &[]));
    let (_, data_dir, _, _) = env.session_dirs(&project);
    let invocations = env.podman_invocations();
    let descriptor = run_image_descriptor(
        run_invocations(&invocations, true)
            .last()
            .copied()
            .expect("persistent run"),
    );
    assert_eq!(descriptor.name, "node");
    assert_eq!(descriptor.kind, skybox_types::session::ImageKind::Prebuilt);
    assert_eq!(descriptor.reference, "docker.io/library/node:24");
    assert_eq!(descriptor.context, None);
    assert!(descriptor.containerfiles.is_empty());
    assert!(descriptor.editable_path().is_none());

    let proposed = "FROM docker.io/library/node:24\nRUN echo prebuilt variant\n";
    let suggestion_path =
        write_suggestion(&descriptor, &data_dir, proposed, "customize prebuilt image");
    let diff = assert_ok(&env.skybox(&project, &["image", "diff"]));
    assert!(diff.contains("node-custom"), "{diff}");
    assert!(diff.contains("--- /dev/null"), "{diff}");
    assert!(diff.contains("+RUN echo prebuilt variant"), "{diff}");

    let podman_before = env.podman_invocations().len();
    let approve = assert_ok(&env.skybox(&project, &["image", "approve"]));
    assert!(approve.contains("node-custom"), "{approve}");
    assert_eq!(env.podman_invocations().len(), podman_before);
    let created = env.config.join("skybox/images/node-custom/Containerfile");
    assert_eq!(fs::read_to_string(&created).unwrap(), proposed);
    assert!(!suggestion_path.exists());
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::String("node-custom".to_owned())
    );

    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    assert!(invocations.iter().any(|args| {
        args.first().map(String::as_str) == Some("build")
            && args.contains(&format!(
                "localhost/skybox/node-custom:{}",
                env!("CARGO_PKG_VERSION")
            ))
    }));
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 2);
    let updated = run_image_descriptor(runs.last().unwrap());
    assert_eq!(updated.name, "node-custom");
    assert_eq!(
        updated.kind,
        skybox_types::session::ImageKind::Containerfile
    );
    assert_eq!(
        updated
            .containerfiles
            .iter()
            .find(|entry| entry.editable)
            .and_then(|entry| entry.content.as_deref()),
        Some(proposed)
    );
}
