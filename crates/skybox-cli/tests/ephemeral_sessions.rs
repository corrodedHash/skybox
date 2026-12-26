//! End-to-end CLI tests against a fake rootless Podman script in temporary
//! XDG directories. These exercise the real `skybox` binary without requiring
//! a working kernel user namespace.

mod common;
use common::session;
use common::*;
use std::fs;

#[test]
fn ephemeral_launch_uses_runtime_paths_mounts_and_cleans_up_on_exit() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (id, persistent_data, persistent_state, _) = env.session_dirs(&project);
    let (eid, run_dir) = env.ephemeral(&project);
    let data_dir = run_dir.join("data");
    let home = data_dir.join("home");
    let runtime_dir = run_dir.join("runtime");

    assert_ok(&env.skybox(&project, &["--ephemeral"]));

    let invocations = env.podman_invocations();
    let run = run_invocation(&invocations, true).expect("ephemeral container run");
    assert_eq!(
        value_after(run, "--name"),
        vec![format!("skybox-{eid}").as_str()]
    );
    assert!(value_after(run, "--label").contains(&format!("skybox.session={eid}").as_str()));
    let volumes = value_after(run, "--volume");
    let project_s = project.display().to_string();
    let data_s = data_dir.display().to_string();
    assert!(volumes.contains(&format!("{project_s}:{project_s}:rw").as_str()));
    assert!(volumes.contains(&format!("{data_s}:{data_s}:rw").as_str()));
    assert!(volumes.contains(&format!("{}:/run/skybox:ro", runtime_dir.display()).as_str()));
    assert!(volumes.contains(
        &format!(
            "{}:{}/.config/opencode:ro",
            run_dir.join("bootstrap/opencode").display(),
            home.display()
        )
        .as_str()
    ));
    assert!(volumes.contains(
        &format!(
            "{}:{}/.local/share/opencode/auth.json:rw",
            run_dir.join("auth.json").display(),
            home.display()
        )
        .as_str()
    ));
    let persistent_data_s = persistent_data.display().to_string();
    let persistent_state_s = persistent_state.display().to_string();
    for volume in &volumes {
        assert!(!volume.contains(&persistent_data_s), "{volume}");
        assert!(!volume.contains(&persistent_state_s), "{volume}");
    }
    let envs = value_after(run, "--env");
    assert!(envs.contains(&format!("HOME={}", home.display()).as_str()));
    assert!(envs.contains(&format!("PWD={project_s}").as_str()));

    assert!(
        !run_dir.exists(),
        "ephemeral run dir must be deleted on exit"
    );
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{eid}"))
        .exists());
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{id}"))
        .exists());
    assert!(invocations.iter().any(|args| {
        args.first().map(String::as_str) == Some("rm") && args.contains(&format!("skybox-{eid}"))
    }));
    assert!(!persistent_data.exists());
    assert!(!persistent_state.exists());
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(
        !env.agent.exists(),
        "ephemeral bootstrap must not create the persistent shared agent layer"
    );
    assert_eq!(session::list_count(&env.state), 0);
    let list = assert_ok(&env.skybox(&project, &["list"]));
    assert!(list.contains("no sessions"), "{list}");
    let unmount = env.skybox(&project, &["unmount"]);
    assert!(!unmount.status.success());
    assert!(
        stderr(&unmount).contains("no skybox session"),
        "{}",
        stderr(&unmount)
    );
    let delete = env.skybox(&project, &["session", "delete"]);
    assert!(!delete.status.success());
    assert!(
        stderr(&delete).contains("no skybox session"),
        "{}",
        stderr(&delete)
    );
}

#[test]
fn ephemeral_refuses_bridge_before_image_or_state_work() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (_, run_dir) = env.ephemeral(&project);

    let output = env.skybox(&project, &["--ephemeral", "--bridge"]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("--ephemeral"), "{error}");
    assert!(error.contains("--bridge"), "{error}");
    assert!(env.podman_invocations().is_empty());
    assert!(!run_dir.exists());
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.agent.exists());
    assert!(env.invocations("setsid.log").is_empty());
}

#[test]
fn ephemeral_runs_honor_the_effective_network_policy() {
    let env = FakeEnv::new();
    let project = env.project("app");
    write_skybox_config(
        &env,
        r#"{"network":"host-only","host_loopback_ports":[11434]}"#,
    );
    assert_ok(&env.skybox(&project, &["--ephemeral"]));
    let invocations = env.podman_invocations();
    let run = run_invocation(&invocations, true).expect("ephemeral run");
    assert_eq!(
        network_arg_of(run),
        "--network=pasta:--ipv4-only,-o,127.0.0.1,-D,none,--no-icmp,--no-udp,-T,11434"
    );
    assert!(!run.iter().any(|arg| arg.contains("4097-4197")));
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
}

#[test]
fn ephemeral_shared_config_is_read_only_and_persistent_auth_is_not_mounted() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let shared_config = env.agent.join("config/opencode");
    fs::create_dir_all(&shared_config).unwrap();
    fs::write(
        shared_config.join("opencode.json"),
        r#"{"provider":{"ollama":{"options":{"baseURL":"http://127.0.0.1:11434/v1"}}}}"#,
    )
    .unwrap();
    fs::write(shared_config.join("AGENTS.md"), "global rules\n").unwrap();
    let shared_auth = env.agent.join("opencode/auth.json");
    fs::create_dir_all(shared_auth.parent().unwrap()).unwrap();
    fs::write(&shared_auth, "{\"token\":\"persistent-secret\"}\n").unwrap();
    let agent_before = snapshot_tree(&env.agent);
    let (eid, run_dir) = env.ephemeral(&project);
    let home = run_dir.join("data/home");

    assert_ok(&env.skybox(&project, &["--ephemeral"]));
    let invocations = env.podman_invocations();
    let run = run_invocation(&invocations, true).expect("ephemeral run");
    let volumes = value_after(run, "--volume");
    assert!(volumes.contains(
        &format!(
            "{}:{}/.config/opencode:ro",
            shared_config.display(),
            home.display()
        )
        .as_str()
    ));
    assert!(volumes.contains(
        &format!(
            "{}:{}/.local/share/opencode/auth.json:rw",
            run_dir.join("auth.json").display(),
            home.display()
        )
        .as_str()
    ));
    for arg in run {
        assert!(
            !arg.contains(&shared_auth.display().to_string()),
            "persistent shared auth must not be mounted or passed: {arg}"
        );
    }
    assert_eq!(snapshot_tree(&env.agent), agent_before);
    assert!(shared_auth.is_file());
    assert!(!run_dir.exists());
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{eid}"))
        .exists());
}

#[test]
fn ephemeral_cleanup_runs_on_chat_error_and_stale_residue_is_replaced() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (eid, run_dir) = env.ephemeral(&project);
    let output = env.skybox_env(
        &project,
        &["--ephemeral"],
        &[("FAKE_PODMAN_EXEC_EXIT", "7")],
    );
    assert_eq!(output.status.code(), Some(7), "{}", stderr(&output));
    assert!(!run_dir.exists());
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{eid}"))
        .exists());
    assert!(env.podman_invocations().iter().any(|args| {
        args.first().map(String::as_str) == Some("rm") && args.contains(&format!("skybox-{eid}"))
    }));
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.agent.exists());

    let env = FakeEnv::new();
    let project = env.project("app");
    let (eid, run_dir) = env.ephemeral(&project);
    let container = env.fake.join("containers").join(format!("skybox-{eid}"));
    let name = format!("skybox-{eid}");
    let plant_stale = || {
        fs::create_dir_all(&container).unwrap();
        fs::write(container.join("running"), "true\n").unwrap();
        fs::write(container.join("session"), &eid).unwrap();
        fs::create_dir_all(run_dir.join("data/home")).unwrap();
        fs::write(run_dir.join("data/home/stale-marker"), "old").unwrap();
    };

    plant_stale();
    let failed = env.skybox_env(
        &project,
        &["--ephemeral"],
        &[("FAKE_PODMAN_FAIL_BUILD", "1")],
    );
    assert!(!failed.status.success());
    assert!(
        !run_dir.exists(),
        "stale ephemeral runtime directory must be removed before image work"
    );
    assert!(!container.exists());
    assert!(env
        .podman_invocations()
        .iter()
        .any(|args| { args.first().map(String::as_str) == Some("rm") && args.contains(&name) }));

    plant_stale();
    assert_ok(&env.skybox(&project, &["--ephemeral"]));
    assert!(!run_dir.exists());
    assert!(!container.exists());
    let invocations = env.podman_invocations();
    let rm_index = invocations
        .iter()
        .position(|args| args.first().map(String::as_str) == Some("rm") && args.contains(&name))
        .expect("stale container removal");
    let run_index = invocations
        .iter()
        .position(|args| {
            args.first().map(String::as_str) == Some("run")
                && args.iter().any(|arg| arg == "--detach")
                && args.contains(&name)
        })
        .expect("fresh ephemeral container run");
    assert!(
        rm_index < run_index,
        "stale container must be removed before starting the fresh run"
    );
    assert!(
        invocations
            .iter()
            .filter(|args| args.first().map(String::as_str) == Some("rm") && args.contains(&name))
            .count()
            >= 2,
        "cleanup must also remove the fresh container after exit"
    );
}

#[test]
fn ephemeral_explicit_image_is_non_sticky_and_leaves_persistent_record_untouched() {
    let env = FakeEnv::new();
    let project = env.project("app");
    discovered_image(&env, "rust");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, state_dir, _) = env.session_dirs(&project);
    let marker = data_dir.join("home/history");
    fs::write(&marker, "keep").unwrap();
    let record_path = state_dir.join("record.json");
    let record_before = fs::read(&record_path).unwrap();
    let container_dir = env.fake.join("containers").join(format!("skybox-{id}"));
    let container_before = snapshot_tree(&container_dir);
    let (eid, _) = env.ephemeral(&project);

    assert_ok(&env.skybox(&project, &["--ephemeral", "--image", "rust"]));
    assert_eq!(fs::read(&record_path).unwrap(), record_before);
    assert_eq!(snapshot_tree(&container_dir), container_before);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 2);
    assert_eq!(
        value_after(runs[1], "--name"),
        vec![format!("skybox-{eid}").as_str()]
    );
    assert!(runs[1]
        .iter()
        .any(|arg| arg.starts_with("localhost/skybox/rust:")));
    assert!(value_after(runs[1], "--label").contains(&"skybox.image=rust".to_owned().as_str()));
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{eid}"))
        .exists());

    assert_ok(&env.skybox(&project, &[]));
    assert_eq!(run_invocations(&env.podman_invocations(), true).len(), 2);
    assert_eq!(fs::read(&record_path).unwrap(), record_before);

    let fresh = FakeEnv::new();
    discovered_image(&fresh, "rust");
    let fresh_project = fresh.project("app");
    assert_ok(&fresh.skybox(&fresh_project, &["--ephemeral", "--image", "rust"]));
    let (_, fresh_data, fresh_state, _) = fresh.session_dirs(&fresh_project);
    assert!(!fresh_data.exists());
    assert!(!fresh_state.exists());
    assert!(!fresh.agent.exists());
    let invocations = fresh.podman_invocations();
    let run = run_invocation(&invocations, true).expect("ephemeral run");
    assert!(run
        .iter()
        .any(|arg| arg.starts_with("localhost/skybox/rust:")));
}

#[test]
fn ephemeral_coexists_with_persistent_session_and_stays_out_of_list() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, state_dir, runtime_dir) = env.session_dirs(&project);
    let marker = data_dir.join("home/history");
    fs::write(&marker, "persistent").unwrap();
    let record_path = state_dir.join("record.json");
    let record_before = fs::read(&record_path).unwrap();
    let container_dir = env.fake.join("containers").join(format!("skybox-{id}"));
    let container_before = snapshot_tree(&container_dir);
    let (eid, run_dir) = env.ephemeral(&project);

    assert_ok(&env.skybox(&project, &["--ephemeral"]));
    assert_eq!(fs::read(&record_path).unwrap(), record_before);
    assert_eq!(snapshot_tree(&container_dir), container_before);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "persistent");
    assert!(data_dir.exists());
    assert!(state_dir.exists());
    assert!(runtime_dir.exists());
    assert!(!run_dir.exists());
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{eid}"))
        .exists());
    let invocations = env.podman_invocations();
    assert!(!invocations.iter().any(|args| {
        args.first().map(String::as_str) == Some("rm") && args.contains(&format!("skybox-{id}"))
    }));
    assert!(invocations.iter().any(|args| {
        args.first().map(String::as_str) == Some("rm") && args.contains(&format!("skybox-{eid}"))
    }));
    let list = assert_ok(&env.skybox(&project, &["list"]));
    assert!(list.contains(&id), "{list}");
    assert!(!list.contains(&eid), "{list}");
    assert_eq!(session::list_count(&env.state), 1);
}

#[test]
fn ephemeral_cleanup_keeps_runtime_dir_when_container_removal_fails() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (eid, run_dir) = env.ephemeral(&project);
    let output = env.skybox_env(&project, &["--ephemeral"], &[("FAKE_PODMAN_RM_FAIL", "1")]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(
        error.contains("could not remove ephemeral container"),
        "{error}"
    );
    assert!(error.contains("runtime directory left in place"), "{error}");
    assert!(
        run_dir.exists(),
        "runtime directory must not be deleted while the container may still exist"
    );
    assert!(env
        .fake
        .join("containers")
        .join(format!("skybox-{eid}"))
        .exists());
}

#[test]
fn stale_cleanup_keeps_runtime_dir_when_stale_container_removal_fails() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (eid, run_dir) = env.ephemeral(&project);
    let container = env.fake.join("containers").join(format!("skybox-{eid}"));
    fs::create_dir_all(&container).unwrap();
    fs::write(container.join("running"), "true\n").unwrap();
    fs::create_dir_all(run_dir.join("data/home")).unwrap();
    fs::write(run_dir.join("data/home/stale-marker"), "old").unwrap();

    let output = env.skybox_env(&project, &["--ephemeral"], &[("FAKE_PODMAN_RM_FAIL", "1")]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(
        error.contains("could not remove ephemeral container"),
        "{error}"
    );
    assert!(error.contains("runtime directory left in place"), "{error}");
    assert_eq!(
        fs::read_to_string(run_dir.join("data/home/stale-marker")).unwrap(),
        "old"
    );
    assert!(container.exists());
    assert!(env.podman_invocations().iter().all(|args| !matches!(
        args.first().map(String::as_str),
        Some("build") | Some("pull") | Some("run")
    )));
}

#[test]
fn setup_failure_overlapping_a_newer_launch_stays_serialized_and_owned() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (eid, run_dir) = env.ephemeral(&project);
    let container = env.fake.join("containers").join(format!("skybox-{eid}"));
    let run_gate_a = env.temp.path().join("run-a");
    let run_gate_a_s = run_gate_a.display().to_string();
    let exec_gate_b = env.temp.path().join("exec-b");
    let exec_gate_b_s = exec_gate_b.display().to_string();

    // First launch pauses inside container ensure (while holding the slot lock
    // and after writing its run token), then will fail.
    let mut first = env
        .skybox_command(
            &project,
            &["--ephemeral"],
            &[
                ("FAKE_PODMAN_RUN_GATE", &run_gate_a_s),
                ("FAKE_PODMAN_RUN_FAIL", "1"),
            ],
        )
        .spawn()
        .unwrap();
    wait_for_file(&env.temp.path().join("run-a.started"));
    let first_token = fs::read_to_string(run_dir.join("run-token"))
        .unwrap()
        .trim()
        .to_owned();
    assert!(!first_token.is_empty());
    assert!(
        !container.exists(),
        "failing run must not have created a container"
    );

    // Second launch starts while the first holds the slot lock and must wait
    // rather than replacing the active slot.
    let mut second = env
        .skybox_command(
            &project,
            &["--ephemeral"],
            &[("FAKE_PODMAN_EXEC_GATE", &exec_gate_b_s)],
        )
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while env
        .podman_invocations()
        .iter()
        .filter(|args| args.first().map(String::as_str) == Some("info"))
        .count()
        < 2
    {
        assert!(
            std::time::Instant::now() < deadline,
            "second launch did not reach preflight"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        fs::read_to_string(run_dir.join("run-token"))
            .unwrap()
            .trim(),
        first_token,
        "second launch must wait for the held slot lock"
    );
    assert!(!container.exists());

    // The failing first run cleans only its own slot and releases the lock.
    fs::write(env.temp.path().join("run-a.release"), "go").unwrap();
    let first_status = first.wait().unwrap();
    assert!(!first_status.success(), "paused run was configured to fail");

    // Second launch now owns the slot; the older failure cleanup must not
    // remove its container or runtime directory.
    wait_for_file(&env.temp.path().join("exec-b.started"));
    assert!(container.exists());
    assert!(run_dir.exists());
    let second_token = fs::read_to_string(run_dir.join("run-token"))
        .unwrap()
        .trim()
        .to_owned();
    assert_ne!(second_token, first_token);

    fs::write(env.temp.path().join("exec-b.release"), "go").unwrap();
    assert!(second.wait().unwrap().success());
    assert!(!container.exists());
    assert!(!run_dir.exists());
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
}

fn wait_for_file(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn newer_ephemeral_run_replaces_active_prior_and_old_cleanup_does_not_remove_it() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (eid, run_dir) = env.ephemeral(&project);
    let container = env.fake.join("containers").join(format!("skybox-{eid}"));
    let gate_a = env.temp.path().join("gate-a");
    let gate_b = env.temp.path().join("gate-b");
    let gate_a_s = gate_a.display().to_string();
    let gate_b_s = gate_b.display().to_string();

    let mut first = env
        .skybox_command(
            &project,
            &["--ephemeral"],
            &[("FAKE_PODMAN_EXEC_GATE", &gate_a_s)],
        )
        .spawn()
        .unwrap();
    wait_for_file(&env.temp.path().join("gate-a.started"));

    let mut second = env
        .skybox_command(
            &project,
            &["--ephemeral"],
            &[("FAKE_PODMAN_EXEC_GATE", &gate_b_s)],
        )
        .spawn()
        .unwrap();
    wait_for_file(&env.temp.path().join("gate-b.started"));
    assert!(run_dir.exists());
    assert!(container.exists());

    // The older run exits after the newer launch replaced its container and
    // runtime directory; its cleanup must not remove the newer run's slot.
    fs::write(env.temp.path().join("gate-a.release"), "go").unwrap();
    assert!(first.wait().unwrap().success());
    assert!(run_dir.exists(), "old cleanup removed newer runtime dir");
    assert!(container.exists(), "old cleanup removed newer container");

    fs::write(env.temp.path().join("gate-b.release"), "go").unwrap();
    assert!(second.wait().unwrap().success());
    assert!(!run_dir.exists());
    assert!(!container.exists());
    assert!(!env.data.join("skybox/sessions").exists());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.agent.exists());
}
