use super::*;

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
