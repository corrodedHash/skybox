//! End-to-end CLI tests against a fake rootless Podman script in temporary
//! XDG directories. These exercise the real `skybox` binary without requiring
//! a working kernel user namespace.

mod common;
use common::*;
use std::fs;

#[test]
fn network_policy_host_only_argv_recreation_and_cli_overrides() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let marker = data_dir.join("home/history");
    fs::write(&marker, "keep").unwrap();

    let invocations = env.podman_invocations();
    let first = run_invocation(&invocations, true).expect("first persistent run");
    assert_eq!(network_arg_of(first), "--network=pasta:-T,4097-4197");

    write_skybox_config(
        &env,
        r#"{"network":"host-only","host_loopback_ports":[11434]}"#,
    );
    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(
        runs.len(),
        2,
        "network policy change must recreate container"
    );
    assert!(invocations.iter().any(|args| {
        args.first().map(String::as_str) == Some("rm") && args.contains(&format!("skybox-{id}"))
    }));
    assert_eq!(
        network_arg_of(runs[1]),
        "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434"
    );
    assert!(!runs[1].iter().any(|arg| arg.contains("4097-4197")));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");

    write_skybox_config(
        &env,
        r#"{"network":"host-only","host_loopback_ports":[11434,8080]}"#,
    );
    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 3, "host port change must recreate container");
    assert_eq!(
        network_arg_of(runs[2]),
        "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434,-T,8080"
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");

    // CLI --host-port replaces the configured port list for that launch.
    assert_ok(&env.skybox(&project, &["--host-port", "9000"]));
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 4);
    let network = network_arg_of(runs[3]);
    assert!(network.ends_with("-T,9000"), "{network}");
    assert!(!network.contains("-T,11434"), "{network}");
    assert!(!network.contains("-T,8080"), "{network}");

    // CLI --network open overrides the configured mode for one launch.
    assert_ok(&env.skybox(&project, &["--network", "open"]));
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 5);
    assert_eq!(network_arg_of(runs[4]), "--network=pasta:-T,4097-4197");
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");
}

#[test]
fn invalid_network_config_and_flags_refuse_before_image_or_state_work() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    let invalid_configs = [
        (r#"{"network":"lan"}"#, "unknown network mode"),
        (r#"{"host_loopback_ports":[0]}"#, "out of range"),
        (r#"{"host_loopback_ports":[65536]}"#, "out of range"),
        (
            r#"{"network":"host-only","host_loopback_ports":[11434,11434]}"#,
            "duplicate host loopback port",
        ),
        (r#"{"host_loopback_ports":["11434"]}"#, "integers"),
        (
            r#"{"network":"host-only","bogus":1}"#,
            "unknown field `bogus`",
        ),
    ];
    for (text, needle) in invalid_configs {
        write_skybox_config(&env, text);
        let output = env.skybox(&project, &[]);
        assert!(!output.status.success(), "{text}");
        assert!(
            stderr(&output).contains(needle),
            "{text}: {}",
            stderr(&output)
        );
        assert!(
            env.podman_invocations().is_empty(),
            "{text}: {:?}",
            env.podman_invocations()
        );
        assert!(!data_dir.exists());
        assert!(!state_dir.exists());
    }

    fs::remove_file(env.config.join("skybox/config.json")).unwrap();
    let cases: &[&[&str]] = &[
        &["--network", "lan"],
        &["--network", ""],
        &["--host-port", "0"],
        &["--host-port", "65536"],
        &["--host-port", "abc"],
        &["--host-port", "1.5"],
        &["--host-port", "11434"],
        &["--network", "open", "--host-port", "11434"],
        &["--host-port"],
    ];
    for args in cases {
        let output = env.skybox(&project, args);
        assert!(!output.status.success(), "{args:?}");
        assert!(env.podman_invocations().is_empty(), "{args:?}");
        assert!(!data_dir.exists(), "{args:?}");
        assert!(!state_dir.exists(), "{args:?}");
    }
}

#[test]
fn config_command_sets_gets_unsets_network_without_session_side_effects() {
    let env = FakeEnv::new();
    let project = env.project("config-network-app");
    let config_path = env.config.join("skybox/config.json");

    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "--global", "network"])).trim(),
        "open"
    );
    assert!(!config_path.exists());

    assert_ok(&env.skybox(
        &project,
        &["config", "set", "--global", "network", "host-only"],
    ));
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(document["network"], "host-only");
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "--global", "network"])).trim(),
        "host-only"
    );
    assert!(env.podman_invocations().is_empty());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.data.join("skybox/sessions").exists());

    let before = fs::read(&config_path).unwrap();
    let invalid = env.skybox(&project, &["config", "set", "--global", "network", "lan"]);
    assert!(!invalid.status.success());
    assert!(
        stderr(&invalid).contains("unknown network mode `lan`"),
        "{}",
        stderr(&invalid)
    );
    assert_eq!(fs::read(&config_path).unwrap(), before);

    assert_ok(&env.skybox(&project, &["config", "unset", "--global", "network"]));
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert!(document.get("network").is_none());
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "--global", "network"])).trim(),
        "open"
    );

    let before = fs::read(&config_path).unwrap();
    let missing = env.skybox(&project, &["config", "unset", "--global", "network"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("no explicit global network mode"),
        "{}",
        stderr(&missing)
    );
    assert_eq!(fs::read(&config_path).unwrap(), before);
    assert!(env.podman_invocations().is_empty());
}

#[test]
fn opencode_one_off_uses_host_only_policy_and_running_exec_inherits_it() {
    let env = FakeEnv::new();
    let standalone = env.project("standalone");
    let app = env.project("app");
    write_skybox_config(
        &env,
        r#"{"network":"host-only","host_loopback_ports":[11434]}"#,
    );

    assert_ok(&env.skybox(&standalone, &["opencode", "--help"]));
    let invocations = env.podman_invocations();
    let one_offs = run_invocations(&invocations, false);
    assert_eq!(one_offs.len(), 1);
    assert_eq!(
        network_arg_of(one_offs[0]),
        "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434"
    );

    assert_ok(&env.skybox(&app, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&app);
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 1);
    assert_eq!(
        network_arg_of(runs[0]),
        "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434"
    );

    let before_one_offs = run_invocations(&env.podman_invocations(), false).len();
    assert_ok(&env.skybox(&app, &["opencode", "auth", "list"]));
    let invocations = env.podman_invocations();
    assert_eq!(
        run_invocations(&invocations, false).len(),
        before_one_offs,
        "running session exec must not create a new one-off container"
    );
    let exec = invocations
        .iter()
        .find(|args| {
            args.first().map(String::as_str) == Some("exec") && args.iter().any(|arg| arg == "auth")
        })
        .expect("opencode exec into running restricted container");
    assert_eq!(
        exec,
        &vec![
            "exec".to_owned(),
            "--interactive".to_owned(),
            "--workdir".to_owned(),
            app.display().to_string(),
            format!("skybox-{id}"),
            "opencode".to_owned(),
            "auth".to_owned(),
            "list".to_owned(),
        ]
    );

    // A stopped session falls back to a one-off container using the configured
    // host-only policy and the session state mounts.
    let container = env.fake.join("containers").join(format!("skybox-{id}"));
    fs::write(container.join("running"), "false\n").unwrap();
    assert_ok(&env.skybox(&app, &["opencode", "mcp", "list"]));
    let invocations = env.podman_invocations();
    let one_offs = run_invocations(&invocations, false);
    assert_eq!(one_offs.len(), before_one_offs + 1);
    let run = one_offs.last().unwrap();
    assert_eq!(
        network_arg_of(run),
        "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434"
    );
    let volumes = value_after(run, "--volume");
    let data_s = data_dir.display().to_string();
    assert!(volumes.contains(&format!("{data_s}:{data_s}:rw").as_str()));
}

#[test]
fn host_only_capability_guard_fails_closed_while_open_and_supported_paths_work() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let unsupported = env.temp.path().join("old-pasta");
    write_executable(
        &unsupported,
        "#!/bin/sh\nprintf '%s\\n' 'Usage: pasta' ' -T, --tcp-ports SPEC' ' --no-icmp' ' --no-udp'\n",
    );
    write_skybox_config(
        &env,
        r#"{"network":"host-only","host_loopback_ports":[11434]}"#,
    );
    let unsupported_s = unsupported.display().to_string();
    let output = env.skybox_env(&project, &[], &[("SKYBOX_PASTA", &unsupported_s)]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("host-only network policy"), "{error}");
    assert!(error.contains("refusing host-only fail-closed"), "{error}");
    assert!(error.contains("--ipv4-only"), "{error}");
    assert!(error.contains("--network open"), "{error}");
    assert!(
        env.podman_invocations().is_empty(),
        "capability guard must run before podman/image/state work: {:?}",
        env.podman_invocations()
    );
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());

    let missing = env.temp.path().join("missing-pasta");
    let missing_s = missing.display().to_string();
    let output = env.skybox_env(
        &project,
        &["--network", "host-only", "--host-port", "11434"],
        &[("SKYBOX_PASTA", &missing_s)],
    );
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("pasta"), "{error}");
    assert!(error.contains("refusing host-only fail-closed"), "{error}");
    assert!(env.podman_invocations().is_empty());
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());

    // Open mode does not depend on the host-only pasta capability guard.
    assert_ok(&env.skybox_env(
        &project,
        &["--network", "open"],
        &[("SKYBOX_PASTA", &unsupported_s)],
    ));
    assert!(data_dir.exists());
    assert!(state_dir.exists());

    // `skybox opencode` one-off creation under unsupported host-only also
    // fails before image/container/state work (no build/pull/run).
    let standalone = env.project("standalone");
    let before = env.podman_invocations().len();
    let output = env.skybox_env(
        &standalone,
        &["opencode", "--help"],
        &[("SKYBOX_PASTA", &unsupported_s)],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("refusing host-only fail-closed"),
        "{}",
        stderr(&output)
    );
    let after = env.podman_invocations();
    assert!(after[before..].iter().all(|args| {
        !matches!(
            args.first().map(String::as_str),
            Some("build") | Some("pull") | Some("run")
        )
    }));
    assert!(!env
        .data
        .join("skybox/sessions")
        .join(env.session_dirs(&standalone).0)
        .exists());
}
