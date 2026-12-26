//! End-to-end CLI tests against a fake rootless Podman script in temporary
//! XDG directories. These exercise the real `skybox` binary without requiring
//! a working kernel user namespace.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct FakeEnv {
    temp: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
    state: PathBuf,
    config: PathBuf,
    runtime: PathBuf,
    agent: PathBuf,
    fake: PathBuf,
    bin: PathBuf,
    project_root: PathBuf,
}

const PODMAN_SCRIPT: &str = r#"#!/bin/sh
state="$FAKE_PODMAN_STATE"
mkdir -p "$state"
{
  for a in "$@"; do printf '%s\n' "$a"; done
  printf '=====\n'
} >> "$state/argv.log"

case "$1" in
  info)
    if [ "${FAKE_PODMAN_INFO_FAIL:-0}" = "1" ]; then echo "cannot clone: Operation not permitted" >&2; exit 1; fi
    if [ "${FAKE_PODMAN_ROOTLESS:-true}" = "false" ]; then echo false; exit 0; fi
    echo true
    exit 0
    ;;
  image)
    case "$2" in
      exists)
        ref="$3"
        key=$(printf '%s' "$ref" | tr -c 'A-Za-z0-9' '_')
        [ -f "$state/images/$key" ] && exit 0 || exit 1
        ;;
      inspect)
        ref="$5"
        key=$(printf '%s' "$ref" | tr -c 'A-Za-z0-9' '_')
        [ -f "$state/images/$key" ] || exit 1
        cat "$state/images/$key"
        exit 0
        ;;
    esac
    exit 1
    ;;
  build)
    if [ "${FAKE_PODMAN_FAIL_BUILD:-0}" = "1" ]; then
      echo "STEP 1/1: FROM scratch" >&2
      echo "Containerfile failed" >&2
      exit 1
    fi
    shift
    ref=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --tag) ref="$2"; shift 2;;
        --file|--build-arg) shift 2;;
        *) shift;;
      esac
    done
    if [ "${FAKE_PODMAN_CHATTY:-0}" = "1" ]; then
      echo "STEP 1/1: FROM scratch" >&2
      echo "--> Using cache" >&2
      echo "Successfully tagged $ref" >&2
    fi
    key=$(printf '%s' "$ref" | tr -c 'A-Za-z0-9' '_')
    mkdir -p "$state/images"
    echo "${FAKE_PODMAN_IMAGE_ID:-sha256:fake-image}" > "$state/images/$key"
    exit 0
    ;;
  pull)
    if [ "${FAKE_PODMAN_FAIL_PULL:-0}" = "1" ]; then
      echo "Trying to pull $2" >&2
      echo "pull failed" >&2
      exit 1
    fi
    ref="$2"
    if [ "${FAKE_PODMAN_CHATTY:-0}" = "1" ]; then
      echo "Trying to pull $ref" >&2
      echo "Writing manifest to image destination" >&2
    fi
    key=$(printf '%s' "$ref" | tr -c 'A-Za-z0-9' '_')
    mkdir -p "$state/images"
    echo "${FAKE_PODMAN_IMAGE_ID:-sha256:fake-image}" > "$state/images/$key"
    exit 0
    ;;
  container)
    if [ "$2" = "exists" ]; then
      name="$3"
      [ -d "$state/containers/$name" ] && exit 0 || exit 1
    fi
    exit 1
    ;;
  inspect)
    if [ "$2" = "--type" ] && [ "$3" = "container" ]; then
      name="$4"
    else
      name="$2"
    fi
    dir="$state/containers/$name"
    [ -d "$dir" ] || exit 1
    running=$(cat "$dir/running" 2>/dev/null || echo false)
    image=$(cat "$dir/image" 2>/dev/null)
    image_ref_label=$(cat "$dir/image_ref_label" 2>/dev/null)
    config_label=$(cat "$dir/config_label" 2>/dev/null)
    session=$(cat "$dir/session" 2>/dev/null)
    project=$(cat "$dir/project" 2>/dev/null)
    printf '[{"Config":{"Labels":{"skybox.managed":"true","skybox.session":"%s","skybox.image":"%s","skybox.image_ref":"%s","skybox.config":"%s","skybox.project":"%s"}},"State":{"Running":%s}}]\n' "$session" "$image" "$image_ref_label" "$config_label" "$project" "$running"
    exit 0
    ;;
  run)
    detach=0
    name=""
    image_label=""
    image_ref_label=""
    config_label=""
    session=""
    project=""
    image_ref=""
    shift
    while [ $# -gt 0 ]; do
      case "$1" in
        --detach) detach=1; shift;;
        --rm|--interactive|--tty) shift;;
        --name) name="$2"; shift 2;;
        --label)
          case "$2" in
            skybox.image=*) image_label="${2#skybox.image=}";;
            skybox.image_ref=*) image_ref_label="${2#skybox.image_ref=}";;
            skybox.config=*) config_label="${2#skybox.config=}";;
            skybox.session=*) session="${2#skybox.session=}";;
            skybox.project=*) project="${2#skybox.project=}";;
          esac
          shift 2
          ;;
        --tmpfs|--workdir|--env|--volume|--user) shift 2;;
        --*) shift;;
        *) image_ref="$1"; shift; break;;
      esac
    done
    if [ "$detach" = 1 ]; then
      dir="$state/containers/$name"
      mkdir -p "$dir"
      echo true > "$dir/running"
      echo "$image_label" > "$dir/image"
      echo "$image_ref_label" > "$dir/image_ref_label"
      echo "$config_label" > "$dir/config_label"
      echo "$session" > "$dir/session"
      echo "$project" > "$dir/project"
      echo "$image_ref" > "$dir/ref"
    fi
    exit 0
    ;;
  start)
    name="$2"
    dir="$state/containers/$name"
    [ -d "$dir" ] || exit 1
    echo true > "$dir/running"
    exit 0
    ;;
  rm)
    name=""
    for a in "$@"; do
      case "$a" in
        rm|--*) ;;
        *) name="$a";;
      esac
    done
    rm -rf "$state/containers/$name"
    exit 0
    ;;
  exec)
    pwd > "$state/last-exec.cwd"
    ps -o pgid= -p "$PPID" | tr -d ' ' > "$state/last-exec.parent.pgid"
    ps -o pgid= -p "$$" | tr -d ' ' > "$state/last-exec.child.pgid"
    if [ -n "${FAKE_PODMAN_EXEC_EXIT:-}" ]; then exit "$FAKE_PODMAN_EXEC_EXIT"; fi
    exit 0
    ;;
  *)
    exit 0
    ;;
esac
"#;

impl FakeEnv {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let home = root.join("home");
        let data = root.join("data");
        let state = root.join("state");
        let config = root.join("config");
        let runtime = root.join("runtime");
        let agent = data.join("skybox/agent");
        let fake = root.join("fake");
        let bin = root.join("bin");
        let project_root = root.join("projects");
        for directory in [
            &home,
            &data,
            &state,
            &config,
            &runtime,
            &fake,
            &bin,
            &project_root,
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();

        let podman = bin.join("podman");
        write_executable(&podman, PODMAN_SCRIPT);

        let getcap = bin.join("getcap");
        write_executable(
            &getcap,
            "#!/bin/sh\ncase \"$1\" in *newgidmap) echo \"$1 cap_setgid=ep\";; *) echo \"$1 cap_setuid=ep\";; esac\n",
        );

        // Fake privilege helpers so preflight does not depend on host shadow/uidmap.
        for name in ["newuidmap", "newgidmap"] {
            write_executable(&bin.join(name), "#!/bin/sh\nexit 0\n");
        }

        let setsid = bin.join("setsid");
        write_executable(
            &setsid,
            r#"#!/bin/sh
state="$FAKE_PODMAN_STATE"
mkdir -p "$state"
{
  for a in "$@"; do printf '%s\n' "$a"; done
  printf '=====\n'
} >> "$state/setsid.log"
gate_dir=""
while [ $# -gt 0 ]; do
  case "$1" in
    --state-dir) gate_dir="$2"; shift 2;;
    *) shift;;
  esac
done
if [ -n "$gate_dir" ]; then
  mkdir -p "$gate_dir"
  printf '%s\n' "$$" > "$gate_dir/bridge.pid"
fi
exit 0
"#,
        );

        let bridge = bin.join("skybox-bridge");
        write_executable(&bridge, "#!/bin/sh\nexit 0\n");

        let skybox_mcp = bin.join("skybox-mcp");
        write_executable(&skybox_mcp, "#!/bin/sh\nexit 0\n");

        let images = root.join("images");
        let base = images.join("bases/arch-1");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("Containerfile"), "FROM scratch\n").unwrap();
        let default = images.join("default");
        fs::create_dir_all(&default).unwrap();
        fs::write(
            default.join("Containerfile"),
            "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
        )
        .unwrap();

        fs::write(root.join("subuid"), "testuser:100000:65536\n").unwrap();
        fs::write(root.join("subgid"), "testuser:100000:65536\n").unwrap();
        fs::write(root.join("userns"), "1\n").unwrap();

        Self {
            temp,
            home,
            data,
            state,
            config,
            runtime,
            agent,
            fake,
            bin,
            project_root,
        }
    }

    fn project(&self, name: &str) -> PathBuf {
        let project = self.project_root.join(name);
        fs::create_dir_all(&project).unwrap();
        fs::canonicalize(&project).unwrap()
    }

    fn base_env(&self) -> Vec<(String, String)> {
        let mut paths = vec![self.bin.clone()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let path = std::env::join_paths(paths)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        vec![
            ("HOME".to_owned(), self.home.display().to_string()),
            ("XDG_DATA_HOME".to_owned(), self.data.display().to_string()),
            (
                "XDG_STATE_HOME".to_owned(),
                self.state.display().to_string(),
            ),
            (
                "XDG_CONFIG_HOME".to_owned(),
                self.config.display().to_string(),
            ),
            (
                "XDG_RUNTIME_DIR".to_owned(),
                self.runtime.display().to_string(),
            ),
            ("USER".to_owned(), "testuser".to_owned()),
            ("PATH".to_owned(), path),
            (
                "SKYBOX_PODMAN".to_owned(),
                self.bin.join("podman").display().to_string(),
            ),
            (
                "SKYBOX_IMAGES_DIR".to_owned(),
                self.temp.path().join("images").display().to_string(),
            ),
            (
                "SKYBOX_BRIDGE".to_owned(),
                self.bin.join("skybox-bridge").display().to_string(),
            ),
            (
                "SKYBOX_MCP".to_owned(),
                self.bin.join("skybox-mcp").display().to_string(),
            ),
            (
                "SKYBOX_SUBUID_PATH".to_owned(),
                self.temp.path().join("subuid").display().to_string(),
            ),
            (
                "SKYBOX_SUBGID_PATH".to_owned(),
                self.temp.path().join("subgid").display().to_string(),
            ),
            (
                "SKYBOX_UNPRIVILEGED_USERNS_CLONE_PATH".to_owned(),
                self.temp.path().join("userns").display().to_string(),
            ),
            (
                "FAKE_PODMAN_STATE".to_owned(),
                self.fake.display().to_string(),
            ),
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
            ("LANG".to_owned(), "C".to_owned()),
        ]
    }

    fn skybox(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_skybox"));
        command.env_clear();
        command.envs(self.base_env());
        command.current_dir(cwd);
        command.args(args);
        command.output().unwrap()
    }

    fn skybox_env(&self, cwd: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_skybox"));
        command.env_clear();
        command.envs(self.base_env());
        for (key, value) in extra {
            command.env(key, value);
        }
        command.current_dir(cwd);
        command.args(args);
        command.output().unwrap()
    }

    fn invocations(&self, log: &str) -> Vec<Vec<String>> {
        let path = self.fake.join(log);
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        text.split("=====\n")
            .filter(|block| !block.trim().is_empty())
            .map(|block| block.lines().map(str::to_owned).collect())
            .collect()
    }

    fn podman_invocations(&self) -> Vec<Vec<String>> {
        self.invocations("argv.log")
    }

    fn session_dirs(&self, project: &Path) -> (String, PathBuf, PathBuf, PathBuf) {
        let id = format!(
            "{}-{}",
            project.file_name().unwrap().to_string_lossy(),
            sha256_prefix(project)
        );
        let data = self.data.join("skybox/sessions").join(&id);
        let state = self.state.join("skybox/sessions").join(&id);
        let runtime = self.runtime.join("skybox/sessions").join(&id);
        (id, data, state, runtime)
    }

    fn record(&self, project: &Path) -> serde_json::Value {
        let (_, _, state, _) = self.session_dirs(project);
        serde_json::from_str(&fs::read_to_string(state.join("record.json")).unwrap()).unwrap()
    }

    fn ephemeral(&self, project: &Path) -> (String, PathBuf) {
        let (session_id, _, _, _) = self.session_dirs(project);
        let ephemeral_id = format!("e-{session_id}");
        let run_dir = self.runtime.join("skybox/ephemeral").join(&ephemeral_id);
        (ephemeral_id, run_dir)
    }
}

// Close the file before renaming so it is never executable while open for writing.
fn write_executable(path: &Path, contents: &str) {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap();
    let temporary = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    fs::rename(&temporary, path).unwrap();
}

fn sha256_prefix(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(project.as_os_str().as_bytes());
    hex::encode(digest)[..12].to_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_ok(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed: {}\nstdout: {}\nstderr: {}",
        output.status,
        stdout(output),
        stderr(output)
    );
    stdout(output)
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

fn run_invocation(invocations: &[Vec<String>], detach: bool) -> Option<&Vec<String>> {
    invocations.iter().find(|args| {
        args.first().map(String::as_str) == Some("run")
            && args.iter().any(|arg| arg == "--detach") == detach
    })
}

fn run_invocations(invocations: &[Vec<String>], detach: bool) -> Vec<&Vec<String>> {
    invocations
        .iter()
        .filter(|args| {
            args.first().map(String::as_str) == Some("run")
                && args.iter().any(|arg| arg == "--detach") == detach
        })
        .collect()
}

fn init_git(project: &Path) {
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["commit", "--allow-empty", "-m", "init"],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(project)
            .args(&args)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn first_launch_creates_session_state_shared_agent_and_expected_container_argv() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let output = env.skybox(&project, &[]);
    assert_ok(&output);

    let (id, data_dir, state_dir, runtime_dir) = env.session_dirs(&project);
    let home = data_dir.join("home");
    assert!(data_dir.join("home").is_dir());
    assert!(data_dir.join("worktrees").is_dir());
    assert!(state_dir.join("record.json").is_file());
    assert!(env.agent.join("config/opencode/opencode.json").is_file());
    assert!(env.agent.join("config/opencode/AGENTS.md").is_file());
    assert!(env.agent.join("opencode/auth.json").is_file());

    let record = env.record(&project);
    assert_eq!(record["version"], 1);
    assert_eq!(record["session_id"], id);
    assert_eq!(record["projects"][0], project.display().to_string());
    assert_eq!(record["container_name"], format!("skybox-{id}"));
    assert_eq!(record["image_override"], serde_json::Value::Null);
    assert_eq!(record["exports"][0]["path"], project.display().to_string());
    assert_eq!(
        record["exports"][0]["source"],
        project.display().to_string()
    );

    let invocations = env.podman_invocations();
    assert!(invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("build")));
    let run = run_invocation(&invocations, true).expect("persistent run invocation");
    assert!(run.contains(&"--userns=keep-id:uid=1000,gid=1000".to_owned()));
    assert_eq!(value_after(run, "--user"), vec!["1000:1000"]);
    assert!(run.contains(&"--cap-drop=all".to_owned()));
    assert!(run.contains(&"--security-opt=no-new-privileges".to_owned()));
    assert!(run.contains(&"--pids-limit=2048".to_owned()));
    assert_eq!(
        value_after(run, "--tmpfs"),
        vec!["/tmp:rw,nosuid,nodev,size=1g"]
    );
    assert!(!run
        .iter()
        .any(|arg| arg.contains("--uidmap") || arg.contains("X-mount.idmap")));

    let volumes = value_after(run, "--volume");
    let project_s = project.display().to_string();
    let data_s = data_dir.display().to_string();
    let home_s = home.display().to_string();
    assert!(volumes.contains(&format!("{project_s}:{project_s}:rw").as_str()));
    assert!(volumes.contains(&format!("{data_s}:{data_s}:rw").as_str()));
    assert!(volumes.contains(
        &format!(
            "{}:{home_s}/.config/opencode:ro",
            env.agent.join("config/opencode").display()
        )
        .as_str()
    ));
    assert!(volumes.contains(
        &format!(
            "{}:{home_s}/.local/share/opencode/auth.json:rw",
            env.agent.join("opencode/auth.json").display()
        )
        .as_str()
    ));
    assert!(!volumes
        .iter()
        .any(|volume| volume.ends_with("/AGENTS.md:ro")));
    assert!(volumes.contains(&format!("{}:/run/skybox:ro", runtime_dir.display()).as_str()));
    let mcp_s = env.bin.join("skybox-mcp").display().to_string();
    assert!(volumes.contains(&format!("{mcp_s}:/usr/local/bin/skybox-mcp:ro").as_str()));

    // No host home, credential, toolchain, or old coding-root mount. The
    // packaged shim is the only host `/usr` path mounted into the container.
    for volume in &volumes {
        let source = volume.split(':').next().unwrap_or_default();
        assert!(!source.starts_with(&format!("{}/", env.home.display())));
        assert!(
            source == mcp_s.as_str()
                || (!source.starts_with("/usr") && !source.starts_with("/etc")),
            "unexpected host path mount {volume}"
        );
        assert_ne!(source, "/usr");
        assert!(!source.contains("/var/lib/opencode-agent"));
        assert!(!source.contains(".ssh"));
        assert!(!source.contains("credentials"));
    }
    // The host-only record is never a mount source or target.
    let state_s = state_dir.display().to_string();
    assert!(!volumes.iter().any(|volume| volume.contains(&state_s)));

    let envs = value_after(run, "--env");
    assert!(envs.contains(&format!("HOME={home_s}").as_str()));
    assert!(envs.contains(&format!("PWD={project_s}").as_str()));
    assert!(envs.contains(
        &"SKYBOX_BRIDGE_SOCKET=/run/skybox/bridge.sock"
            .to_owned()
            .as_str()
    ));
    let descriptor = envs
        .iter()
        .find_map(|value| value.strip_prefix("SKYBOX_EXPORTS="))
        .expect("exports descriptor env");
    let parsed: serde_json::Value = serde_json::from_str(descriptor).unwrap();
    assert_eq!(parsed["exports"][0]["name"], "app");
    assert_eq!(parsed["exports"][0]["path"], project_s);

    let exec = invocations
        .iter()
        .find(|args| args.first().map(String::as_str) == Some("exec"))
        .expect("chat exec invocation");
    assert_eq!(
        exec,
        &vec![
            "exec".to_owned(),
            "-it".to_owned(),
            format!("skybox-{id}"),
            "opencode".to_owned()
        ]
    );
    let exec_dir_invocation = env.fake.join("containers").join(format!("skybox-{id}"));
    assert!(exec_dir_invocation.is_dir());
    // The chat child runs from the host project cwd in the same foreground
    // process group as `skybox` (D23 terminal cwd tracking stays on host).
    assert_eq!(
        fs::read_to_string(env.fake.join("last-exec.cwd"))
            .unwrap()
            .trim(),
        project.display().to_string()
    );
    assert_eq!(
        fs::read_to_string(env.fake.join("last-exec.parent.pgid"))
            .unwrap()
            .trim(),
        fs::read_to_string(env.fake.join("last-exec.child.pgid"))
            .unwrap()
            .trim()
    );
}

#[test]
fn vm_access_is_staged_per_session_and_host_ssh_is_untouched() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let (_, data_dir, _, runtime_dir) = env.session_dirs(&project);

    let host_ssh = env.home.join(".ssh");
    fs::create_dir_all(&host_ssh).unwrap();
    let host_config = host_ssh.join("config");
    let host_before = "Host human\n    User me\n";
    fs::write(&host_config, host_before).unwrap();

    let session_ssh = data_dir.join("home/.ssh");
    fs::create_dir_all(&session_ssh).unwrap();
    fs::write(
        session_ssh.join("config"),
        "Host session-local\n    User agent\n",
    )
    .unwrap();

    let vm_container = env.data.join("skybox/vm/ssh/container");
    let vm_run = vm_container.join("probe");
    fs::create_dir_all(&vm_run).unwrap();
    let container_config = "Host vm-probe\n    HostName 127.0.0.1\n    Port 4097\n";
    fs::write(vm_container.join("config"), container_config).unwrap();
    fs::write(vm_run.join("id_ed25519"), "per-run private key").unwrap();
    fs::write(vm_run.join("known_hosts"), "per-run known host\n").unwrap();

    assert_ok(&env.skybox(&project, &[]));

    assert_eq!(fs::read_to_string(&host_config).unwrap(), host_before);
    let session_config = fs::read_to_string(session_ssh.join("config")).unwrap();
    assert_eq!(
        session_config
            .matches("Include /run/skybox/vm/config")
            .count(),
        1
    );
    assert!(session_config.contains("Host session-local\n    User agent\n"));

    assert_eq!(
        fs::read_to_string(runtime_dir.join("vm/config")).unwrap(),
        container_config
    );
    assert_eq!(
        fs::read_to_string(runtime_dir.join("vm/probe/id_ed25519")).unwrap(),
        "per-run private key"
    );
    assert_eq!(
        fs::read_to_string(runtime_dir.join("vm/probe/known_hosts")).unwrap(),
        "per-run known host\n"
    );

    let invocations = env.podman_invocations();
    let run = run_invocation(&invocations, true).expect("persistent run invocation");
    assert!(run.contains(&"--network=pasta:-T,4097-4197".to_owned()));
    assert!(!run.iter().any(|arg| arg == "--network=host"
        || arg.contains("--map-host-loopback")
        || arg.contains("--map-gw")));
    let vm_host_source = env.data.join("skybox/vm/ssh");
    for volume in value_after(run, "--volume") {
        let source = volume.split(':').next().unwrap_or_default();
        assert!(
            !source.starts_with(&vm_host_source.display().to_string()),
            "host VM SSH tree must not be mounted globally: {volume}"
        );
        assert!(!source.contains("/.ssh") && !source.ends_with("/.ssh"));
    }
    assert!(value_after(run, "--volume")
        .contains(&format!("{}:/run/skybox:ro", runtime_dir.display()).as_str()));

    // A running session's staged snapshot is refreshed on the next launch
    // without mounting the host tree.
    fs::write(vm_run.join("id_ed25519"), "rotated key").unwrap();
    assert_ok(&env.skybox(&project, &[]));
    assert_eq!(
        fs::read_to_string(runtime_dir.join("vm/probe/id_ed25519")).unwrap(),
        "rotated key"
    );
    assert_eq!(fs::read_to_string(&host_config).unwrap(), host_before);

    assert_ok(&env.skybox(&project, &["unmount"]));
    assert!(!runtime_dir.join("vm").exists());
    assert!(host_config.exists());
    assert_eq!(fs::read_to_string(&host_config).unwrap(), host_before);
}

#[test]
fn second_launch_attaches_reuses_running_and_restarts_stopped_container() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let tool = data_dir.join("home/.local/bin/mytool");
    fs::create_dir_all(tool.parent().unwrap()).unwrap();
    fs::write(&tool, "tool").unwrap();
    let project_file = project.join("edited.txt");
    fs::write(&project_file, "from host").unwrap();

    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    assert_eq!(
        run_invocations(&invocations, true).len(),
        1,
        "second launch must reuse running container"
    );
    assert_eq!(
        invocations
            .iter()
            .filter(|args| args.first().map(String::as_str) == Some("exec"))
            .count(),
        2
    );

    // Simulate the user stopping the container externally.
    let container = env.fake.join("containers").join(format!("skybox-{id}"));
    fs::write(container.join("running"), "false\n").unwrap();
    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    assert!(invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("start")
            && args.get(1) == Some(&format!("skybox-{id}"))));
    assert_eq!(run_invocations(&invocations, true).len(), 1);

    // Simulate `podman kill`/`rm`; state must survive and container is recreated.
    fs::remove_dir_all(&container).unwrap();
    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    assert_eq!(run_invocations(&invocations, true).len(), 2);
    assert_eq!(fs::read_to_string(&tool).unwrap(), "tool");
    assert_eq!(fs::read_to_string(&project_file).unwrap(), "from host");

    // Path spelling through a symlink targets the same session.
    let link = env.temp.path().join("app-link");
    std::os::unix::fs::symlink(&project, &link).unwrap();
    assert_ok(&env.skybox(&link, &[]));
    assert_eq!(run_invocations(&env.podman_invocations(), true).len(), 2);
}

#[test]
fn worktree_created_in_session_state_survives_container_recreation() {
    let env = FakeEnv::new();
    let project = env.project("repo");
    init_git(&project);
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let worktree = data_dir.join("worktrees/feature");
    let status = Command::new("git")
        .arg("-C")
        .arg(&project)
        .args(["worktree", "add", "-b", "feature"])
        .arg(&worktree)
        .status()
        .unwrap();
    assert!(status.success());
    let git_file = fs::read_to_string(worktree.join(".git")).unwrap();
    assert!(git_file.starts_with("gitdir: "), "{git_file}");
    assert!(git_file.contains(&project.display().to_string()));

    // Removing the container does not touch worktree state.
    let container = env.fake.join("containers").join(format!("skybox-{id}"));
    fs::remove_dir_all(&container).unwrap();
    assert_ok(&env.skybox(&project, &[]));
    assert!(worktree.join(".git").is_file());
    let status = Command::new("git")
        .arg("-C")
        .arg(&worktree)
        .args(["status", "--short"])
        .status()
        .unwrap();
    assert!(status.success());
    let invocations = env.podman_invocations();
    let run = run_invocation(&invocations, true).unwrap();
    let data_s = data_dir.display().to_string();
    let volumes = value_after(run, "--volume");
    assert!(volumes.contains(&format!("{data_s}:{data_s}:rw").as_str()));
}

#[test]
fn shared_agent_config_is_shared_and_session_state_is_separate() {
    let env = FakeEnv::new();
    let first = env.project("one");
    let second = env.project("two");
    assert_ok(&env.skybox(&first, &[]));
    fs::write(env.agent.join("config/opencode/shared-marker.json"), "{}\n").unwrap();
    fs::write(
        env.agent.join("config/opencode/AGENTS.md"),
        "global rules\n",
    )
    .unwrap();
    assert_ok(&env.skybox(&second, &[]));

    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 2);
    let first_volumes = value_after(runs[0], "--volume");
    let second_volumes = value_after(runs[1], "--volume");
    let shared_config = env.agent.join("config/opencode");
    let shared_auth = env.agent.join("opencode/auth.json");
    for volumes in [&first_volumes, &second_volumes] {
        let config_mount = volumes
            .iter()
            .find(|volume| volume.starts_with(&format!("{}:", shared_config.display())))
            .expect("shared config mount");
        assert!(
            config_mount.ends_with(":ro"),
            "shared config must be read-only: {config_mount}"
        );
        assert!(!volumes
            .iter()
            .any(|volume| volume.contains("/.config/opencode/AGENTS.md:")));
        let auth_mount = volumes
            .iter()
            .find(|volume| volume.starts_with(&format!("{}:", shared_auth.display())))
            .expect("shared auth mount");
        assert!(
            auth_mount.ends_with(":rw"),
            "shared auth must stay writable: {auth_mount}"
        );
    }
    let first_data = env.session_dirs(&first).1;
    let second_data = env.session_dirs(&second).1;
    assert_ne!(first_data, second_data);
    assert!(first_volumes
        .iter()
        .any(|volume| volume.starts_with(&format!("{}:", first_data.display()))));
    assert!(!first_volumes
        .iter()
        .any(|volume| volume.starts_with(&format!("{}:", second_data.display()))));
    assert!(!second_volumes
        .iter()
        .any(|volume| volume.starts_with(&format!("{}:", first_data.display()))));

    // A file in the first session home is not visible in the second.
    assert!(shared_config.join("shared-marker.json").is_file());
    assert_eq!(
        fs::read_to_string(shared_config.join("AGENTS.md")).unwrap(),
        "global rules\n"
    );
    assert!(!second_data.join("home/shared-marker.json").exists());
    let opencode_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(shared_config.join("opencode.json")).unwrap())
            .unwrap();
    assert_eq!(
        opencode_json["mcp"]["servers"]["skybox"]["command"][0],
        "/usr/local/bin/skybox-mcp"
    );
}

#[test]
fn image_selection_override_and_recreation_preserve_state() {
    let env = FakeEnv::new();
    let context = env.temp.path().join("images/rust");
    fs::create_dir_all(&context).unwrap();
    let containerfile = context.join("Containerfile");
    fs::write(&containerfile, "FROM scratch\n").unwrap();
    let project = env.project("rust-app");
    let other = env.project("node-app");
    let config = serde_json::json!({
        "default_image": "default",
        "projects": {
            project.display().to_string(): "rust",
            other.display().to_string(): "node"
        },
        "images": {
            "rust": {
                "containerfile": containerfile.display().to_string(),
                "context": context.display().to_string()
            },
            "node": "docker.io/library/node:24-bookworm-slim"
        }
    });
    fs::create_dir_all(env.config.join("skybox")).unwrap();
    fs::write(
        env.config.join("skybox/config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();

    assert_ok(&env.skybox(&project, &[]));
    let (_, data_dir, _, _) = env.session_dirs(&project);
    let state_marker = data_dir.join("home/history.db");
    fs::write(&state_marker, "history").unwrap();
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::Null
    );
    let list = assert_ok(&env.skybox(&project, &["list"]));
    assert!(list.contains("rust-app"), "{list}");
    assert!(list.contains("rust"), "{list}");
    assert!(list.contains("running"), "{list}");

    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 1);
    assert!(runs[0]
        .iter()
        .any(|arg| arg.starts_with("localhost/skybox/rust:")));
    let build = invocations
        .iter()
        .find(|args| args.first().map(String::as_str) == Some("build"))
        .expect("user Containerfile build");
    assert!(build.contains(&containerfile.display().to_string()));
    assert!(build.contains(&context.display().to_string()));

    // Different project selects a prebuilt image and pulls it if absent.
    assert_ok(&env.skybox(&other, &[]));
    let invocations = env.podman_invocations();
    let runs = run_invocations(&invocations, true);
    assert_eq!(runs.len(), 2);
    assert!(runs[1].contains(&"docker.io/library/node:24-bookworm-slim".to_owned()));
    assert!(invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("pull")
            && args.get(1) == Some(&"docker.io/library/node:24-bookworm-slim".to_owned())));

    // Per-session override wins, persists on a later launch, and recreates
    // the container while preserving state.
    assert_ok(&env.skybox(&project, &["--image", "default"]));
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::String("default".to_owned())
    );
    let invocations = env.podman_invocations();
    assert!(
        invocations
            .iter()
            .any(|args| args.first().map(String::as_str) == Some("rm")),
        "image change must remove the old container: {invocations:?}"
    );
    assert_ok(&env.skybox(&project, &[]));
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::String("default".to_owned())
    );
    assert_eq!(fs::read_to_string(&state_marker).unwrap(), "history");
    assert_eq!(
        fs::read_to_string(
            env.fake
                .join("containers")
                .join(env.record(&project)["container_name"].as_str().unwrap())
                .join("image")
        )
        .unwrap()
        .trim(),
        "default"
    );
    let list = assert_ok(&env.skybox(&project, &["list"]));
    assert!(list.contains("default"), "{list}");

    // Unknown image is refused before any state or container changes.
    let output = env.skybox(&project, &["--image", "nope"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown image"),
        "{}",
        stderr(&output)
    );
    assert_eq!(
        env.record(&project)["image_override"],
        serde_json::Value::String("default".to_owned())
    );
}

#[test]
fn discovered_image_extends_base_profile_and_changed_image_recreates_container() {
    let env = FakeEnv::new();
    let image_dir = env.config.join("skybox/images/rust");
    fs::create_dir_all(&image_dir).unwrap();
    let containerfile = image_dir.join("Containerfile");
    fs::write(
        &containerfile,
        "# skybox-base: arch-1\nARG SKYBOX_BASE\nFROM ${SKYBOX_BASE}\n",
    )
    .unwrap();
    let project = env.project("rust-app");
    assert_ok(&env.skybox(&project, &["--image", "rust"]));
    let (_, data_dir, _, _) = env.session_dirs(&project);
    let marker = data_dir.join("home/history");
    fs::write(&marker, "keep").unwrap();

    let version = env!("CARGO_PKG_VERSION");
    let base_ref = format!("localhost/skybox-base/arch-1:{version}");
    let rust_ref = format!("localhost/skybox/rust:{version}");
    let invocations = env.podman_invocations();
    let builds: Vec<&Vec<String>> = invocations
        .iter()
        .filter(|args| args.first().map(String::as_str) == Some("build"))
        .collect();
    assert_eq!(builds.len(), 2, "{builds:?}");
    assert!(
        builds[0].contains(&base_ref),
        "base profile must build first: {:?}",
        builds[0]
    );
    let rust_build = builds
        .iter()
        .find(|args| args.contains(&rust_ref))
        .expect("rust image build");
    assert!(
        rust_build.contains(&format!("SKYBOX_BASE={base_ref}")),
        "base build arg missing: {rust_build:?}"
    );
    assert!(rust_build.contains(&containerfile.display().to_string()));
    let image_dir_s = image_dir.display().to_string();
    assert_eq!(
        rust_build.last().map(String::as_str),
        Some(image_dir_s.as_str()),
        "discovered image directory must be the build context"
    );

    // A second launch still invokes local builds but keeps the matching
    // container because the resolved image identity is unchanged.
    assert_ok(&env.skybox(&project, &[]));
    let invocations = env.podman_invocations();
    assert_eq!(
        invocations
            .iter()
            .filter(|args| args.first().map(String::as_str) == Some("build"))
            .count(),
        4,
        "each launch builds base + image via Podman's cache"
    );
    assert_eq!(run_invocations(&invocations, true).len(), 1);

    // A rebuilt image identity recreates the container and preserves state.
    assert_ok(&env.skybox_env(&project, &[], &[("FAKE_PODMAN_IMAGE_ID", "sha256:rebuilt")]));
    let invocations = env.podman_invocations();
    assert_eq!(run_invocations(&invocations, true).len(), 2);
    assert!(invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("rm")));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");
}

#[test]
fn invalid_config_and_failed_image_build_leave_state_untouched() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let config_path = env.config.join("skybox/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        r#"{"images":{"broken":{"containerfile":"/missing","context":"/tmp"}}}"#,
    )
    .unwrap();
    let output = env.skybox(&project, &[]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("containerfile"),
        "{}",
        stderr(&output)
    );
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());
    assert!(env.podman_invocations().is_empty());

    fs::write(&config_path, r#"{"default_image":"default"}"#).unwrap();
    let output = env.skybox_env(&project, &[], &[("FAKE_PODMAN_FAIL_BUILD", "1")]);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("image build failed"), "{err}");
    assert!(
        err.contains("✖ build failed for base profile `arch-1`"),
        "concise failure line missing: {err}"
    );
    assert!(
        err.contains("Containerfile failed") && err.contains("STEP 1/1"),
        "full podman output must be replayed on failure: {err}"
    );
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());
    assert!(!env
        .podman_invocations()
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("run")));
    assert!(project.is_dir());
}

#[test]
fn list_unmount_session_delete_and_retired_flag() {
    let env = FakeEnv::new();
    let first = env.project("first");
    let second = env.project("second");
    assert_ok(&env.skybox(&first, &[]));
    assert_ok(&env.skybox(&second, &[]));
    let (first_id, first_data, first_state, first_runtime) = env.session_dirs(&first);
    let (second_id, second_data, _, _) = env.session_dirs(&second);
    let first_marker = first_data.join("home/marker");
    fs::write(&first_marker, "keep").unwrap();

    let list = assert_ok(&env.skybox(&first, &["list"]));
    assert!(list.contains(&first_id), "{list}");
    assert!(list.contains(&second_id), "{list}");
    assert!(list.contains(&first.display().to_string()), "{list}");
    assert!(list.contains("PROJECT"), "{list}");

    // Unknown and ambiguous targets refuse without changes.
    let before = env.podman_invocations().len();
    let unknown = env.skybox(&first, &["unmount", "does-not-exist"]);
    assert!(!unknown.status.success());
    assert_eq!(env.podman_invocations().len(), before);
    assert!(first_state.exists());
    assert!(first_data.exists());

    // Current directory resolves the session; subdirectory too.
    let sub = first.join("nested");
    fs::create_dir_all(&sub).unwrap();
    assert_ok(&env.skybox(&sub, &["unmount"]));
    assert!(env.podman_invocations().iter().any(|args| {
        args.first().map(String::as_str) == Some("rm")
            && args.contains(&format!("skybox-{first_id}"))
    }));
    assert!(first_data.exists(), "unmount preserves session state");
    assert!(first_state.join("record.json").is_file());
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{first_id}"))
        .exists());
    assert!(second_data.exists());
    assert!(env
        .fake
        .join("containers")
        .join(format!("skybox-{second_id}"))
        .exists());

    // Launch again recreates the container with state present.
    assert_ok(&env.skybox(&first, &[]));
    assert_eq!(fs::read_to_string(&first_marker).unwrap(), "keep");

    // Retired --unmount is refused without touching anything.
    let flag = env.skybox(&first, &["--unmount"]);
    assert_eq!(flag.status.code(), Some(2));
    assert!(stderr(&flag).contains("skybox unmount [project]"));
    assert!(first_state.exists());

    // Delete removes container, bridge/runtime, data and record; project tree
    // and other sessions stay.
    let project_marker = first.join("README.md");
    fs::write(&project_marker, "project").unwrap();
    let delete = env.skybox(&first, &["session", "delete", &first_id]);
    assert_ok(&delete);
    assert!(!first_data.exists());
    assert!(!first_state.exists());
    assert!(!first_runtime.exists());
    assert_eq!(fs::read_to_string(&project_marker).unwrap(), "project");
    assert!(second_data.exists());
    assert!(env
        .fake
        .join("containers")
        .join(format!("skybox-{second_id}"))
        .exists());
    assert!(env.skybox(&first, &["list"]).status.success());
    assert!(!env
        .skybox(&first, &["session", "delete", &first_id])
        .status
        .success());

    // Delete by basename is unambiguous here and removes the other session.
    assert_ok(&env.skybox(&first, &["session", "delete", "second"]));
    assert!(!second_data.exists());
}

#[test]
fn opencode_runs_one_off_container_without_host_opencode_or_sudo() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let standalone = env.project("standalone");

    // No sessions yet: one-off shared-config container only.
    let output = env.skybox(&standalone, &["opencode", "--help"]);
    assert_ok(&output);
    let invocations = env.podman_invocations();
    let run = run_invocation(&invocations, false).expect("one-off run");
    assert!(run.contains(&"--rm".to_owned()));
    assert!(run.contains(&"--interactive".to_owned()));
    let volumes = value_after(run, "--volume");
    assert_eq!(volumes.len(), 3, "{volumes:?}");
    assert!(volumes.iter().all(|volume| !volume.contains("/projects/")));
    let mcp_s = env.bin.join("skybox-mcp").display().to_string();
    assert!(volumes.contains(&format!("{mcp_s}:/usr/local/bin/skybox-mcp:ro").as_str()));
    assert!(volumes.contains(
        &format!(
            "{}:/home/agent/.config/opencode:ro",
            env.agent.join("config/opencode").display()
        )
        .as_str()
    ));
    assert!(volumes.contains(
        &format!(
            "{}:/home/agent/.local/share/opencode/auth.json:rw",
            env.agent.join("opencode/auth.json").display()
        )
        .as_str()
    ));
    assert!(!volumes
        .iter()
        .any(|volume| volume.ends_with("/AGENTS.md:ro")));
    let envs = value_after(run, "--env");
    assert!(envs.contains(&"HOME=/home/agent"));
    assert!(run.iter().any(|arg| arg == "opencode"));
    assert!(run.iter().any(|arg| arg == "--help"));
    assert!(!run.iter().any(|arg| arg == "sudo"));
    assert_eq!(session::list_count(&env.state), 0);
    assert!(
        !env.home.join(".config/opencode").exists(),
        "human host OpenCode config must stay untouched"
    );

    // Running session container: execute the CLI inside it directly.
    assert_ok(&env.skybox(&project, &[]));
    let (session_id, data_dir, _, runtime_dir) = env.session_dirs(&project);
    let output = env.skybox(&project, &["opencode", "mcp", "list"]);
    assert_ok(&output);
    let invocations = env.podman_invocations();
    let exec = invocations
        .iter()
        .find(|args| {
            args.first().map(String::as_str) == Some("exec") && args.iter().any(|arg| arg == "mcp")
        })
        .expect("opencode exec into running session container");
    assert_eq!(
        exec,
        &vec![
            "exec".to_owned(),
            "--interactive".to_owned(),
            "--workdir".to_owned(),
            project.display().to_string(),
            format!("skybox-{session_id}"),
            "opencode".to_owned(),
            "mcp".to_owned(),
            "list".to_owned(),
        ]
    );

    // Stopped session container: one-off container with the session home and
    // project mounts plus the shared agent config.
    let container = env
        .fake
        .join("containers")
        .join(format!("skybox-{session_id}"));
    fs::write(container.join("running"), "false\n").unwrap();
    let output = env.skybox(&project, &["opencode", "mcp", "list"]);
    assert_ok(&output);
    let invocations = env.podman_invocations();
    let one_offs = run_invocations(&invocations, false);
    let run = one_offs.last().unwrap();
    let volumes = value_after(run, "--volume");
    let project_s = project.display().to_string();
    let data_s = data_dir.display().to_string();
    assert!(volumes.contains(&format!("{project_s}:{project_s}:rw").as_str()));
    assert!(volumes.contains(&format!("{data_s}:{data_s}:rw").as_str()));
    assert!(volumes
        .iter()
        .any(|volume| volume == &format!("{}:/run/skybox:ro", runtime_dir.display())));
    let mcp_s = env.bin.join("skybox-mcp").display().to_string();
    assert!(volumes.contains(&format!("{mcp_s}:/usr/local/bin/skybox-mcp:ro").as_str()));
    let envs = value_after(run, "--env");
    assert!(envs
        .iter()
        .any(|value| value == &format!("HOME={}", data_dir.join("home").display())));
    assert!(envs
        .iter()
        .any(|value| value.starts_with("SKYBOX_EXPORTS=")));
    assert_eq!(&run[run.len() - 3..], ["opencode", "mcp", "list"]);
}

#[test]
fn cli_help_version_and_argument_rejection() {
    let env = FakeEnv::new();
    let project = env.project("app");

    let help = assert_ok(&env.skybox(&project, &["--help"]));
    assert!(
        help.contains("skybox [--bridge] [--image <name>]"),
        "{help}"
    );
    assert!(help.contains("skybox session delete"), "{help}");
    assert!(help.contains("skybox config get|set|unset"), "{help}");
    assert!(help.contains("skybox opencode"), "{help}");

    let version = assert_ok(&env.skybox(&project, &["--version"]));
    assert_eq!(
        version.trim(),
        format!("skybox {}", env!("CARGO_PKG_VERSION"))
    );

    let rejected = env.skybox(&project, &["--model", "x"]);
    assert_eq!(rejected.status.code(), Some(2));
    let error = stderr(&rejected);
    assert!(error.contains("unexpected argument `--model`"), "{error}");
    assert!(error.contains("skybox opencode"), "{error}");
    assert!(env.podman_invocations().is_empty());
    assert_eq!(session::list_count(&env.state), 0);
}

#[test]
fn builtin_containerfiles_split_base_profile_and_default_extensions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/images");
    let base_text = fs::read_to_string(root.join("bases/arch-1/Containerfile")).unwrap();
    let default_text = fs::read_to_string(root.join("default/Containerfile")).unwrap();
    for text in [&base_text, &default_text] {
        let mut logical = String::new();
        let mut commands = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim_end();
            if let Some(prefix) = trimmed.strip_suffix('\\') {
                logical.push_str(prefix);
                logical.push(' ');
            } else {
                logical.push_str(trimmed);
                let joined = logical.trim().to_owned();
                if !joined.is_empty() && !joined.starts_with('#') {
                    commands.push(joined);
                }
                logical.clear();
            }
        }
        for command in &commands {
            for segment in command.split("&&") {
                if let Some((_, after_null)) = segment.split_once("/dev/null") {
                    let targets: Vec<&str> = after_null.split_whitespace().collect();
                    assert_eq!(
                        targets.len(),
                        1,
                        "install /dev/null must name exactly one target: {segment}"
                    );
                }
            }
        }
        assert!(!text.contains("COPY skybox-mcp"));
        assert!(!text.to_ascii_lowercase().contains("copy "));
    }
    for directory in [
        "/home/agent/.config",
        "/home/agent/.local",
        "/home/agent/.local/share",
        "/home/agent/.local/state",
        "/home/agent/.config/opencode",
        "/home/agent/.local/share/opencode",
    ] {
        assert!(
            base_text.contains(directory),
            "base profile must create and own {directory} for one-off opencode containers"
        );
    }
    assert!(base_text.contains("opencode"));
    assert!(!base_text.contains("USER agent"));
    assert!(default_text.contains("# skybox-base: arch-1"));
    assert!(default_text.contains("ARG SKYBOX_BASE"));
    assert!(default_text.contains("FROM ${SKYBOX_BASE}"));
    assert!(default_text.contains("github-cli"));
    assert!(default_text.contains("ripgrep"));
    assert!(default_text.contains("USER agent"));
    assert!(default_text.contains("CMD [\"sleep\", \"infinity\"]"));
}

#[test]
fn stale_container_image_ref_or_config_label_recreates_preserving_state() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &[]));
    let (id, data_dir, _, _) = env.session_dirs(&project);
    let marker = data_dir.join("home/history");
    fs::write(&marker, "keep").unwrap();
    let container = env.fake.join("containers").join(format!("skybox-{id}"));
    let runs = || run_invocations(&env.podman_invocations(), true).len();

    assert_eq!(runs(), 1);
    fs::write(container.join("image_ref_label"), "stale-ref\n").unwrap();
    assert_ok(&env.skybox(&project, &[]));
    assert_eq!(runs(), 2);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");

    fs::write(container.join("config_label"), "stale-config\n").unwrap();
    assert_ok(&env.skybox(&project, &[]));
    assert_eq!(runs(), 3);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "keep");
}

#[test]
fn quiet_image_build_and_pull_output_collapse_and_verbose_replays_it() {
    let version = env!("CARGO_PKG_VERSION");
    let base_tag = format!("localhost/skybox-base/arch-1:{version}");
    let default_tag = format!("localhost/skybox/default:{version}");

    // Default launch: cached build chatter is captured, one concise line per
    // build, no STEP/Successfully tagged lines.
    let env = FakeEnv::new();
    let project = env.project("app");
    let output = env.skybox_env(&project, &[], &[("FAKE_PODMAN_CHATTY", "1")]);
    assert_ok(&output);
    let err = stderr(&output);
    assert!(!err.contains("STEP 1/1"), "build chatter leaked: {err}");
    assert!(
        !err.contains("Successfully tagged"),
        "build chatter leaked: {err}"
    );
    assert!(err.contains("✔"), "{err}");
    assert!(
        err.contains(&format!("built base profile `arch-1` ({base_tag})")),
        "{err}"
    );
    assert!(
        err.contains(&format!("built image `default` ({default_tag})")),
        "{err}"
    );

    // Pull chatter is captured the same way.
    let env = FakeEnv::new();
    let project = env.project("app");
    let config_path = env.config.join("skybox/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        format!(
            r#"{{"images":{{"node":"docker.io/library/node:24"}},"projects":{{"{}":"node"}}}}"#,
            project.display()
        ),
    )
    .unwrap();
    let output = env.skybox_env(&project, &[], &[("FAKE_PODMAN_CHATTY", "1")]);
    assert_ok(&output);
    let err = stderr(&output);
    assert!(
        !err.contains("Writing manifest"),
        "pull chatter leaked: {err}"
    );
    assert!(
        err.contains("✔") && err.contains("pulled image `node` (docker.io/library/node:24)"),
        "{err}"
    );

    // --verbose on the root launch flag streams the full podman output.
    let env = FakeEnv::new();
    let project = env.project("app");
    let output = env.skybox_env(&project, &["--verbose"], &[("FAKE_PODMAN_CHATTY", "1")]);
    assert_ok(&output);
    let err = stderr(&output);
    assert!(err.contains("STEP 1/1"), "verbose output missing: {err}");
    assert!(
        err.contains("Successfully tagged"),
        "verbose output missing: {err}"
    );
    assert!(
        err.contains(&format!("✔ built image `default` ({default_tag})")),
        "{err}"
    );

    // Verbose failures still render the concise result line before the
    // streamed Podman output and existing diagnostic.
    let env = FakeEnv::new();
    let project = env.project("app");
    let output = env.skybox_env(&project, &["--verbose"], &[("FAKE_PODMAN_FAIL_BUILD", "1")]);
    assert!(!output.status.success());
    let err = stderr(&output);
    let fail_mark = err
        .find("✖ build failed for base profile `arch-1`")
        .unwrap_or_else(|| panic!("concise verbose failure line missing: {err}"));
    let diagnostic = err
        .find("image build failed")
        .unwrap_or_else(|| panic!("failure diagnostic missing: {err}"));
    assert!(fail_mark < diagnostic, "{err}");
    assert!(err.contains("STEP 1/1"), "{err}");
    assert!(err.contains("Containerfile failed"), "{err}");

    // SKYBOX_VERBOSE enables the same for subcommands that cannot take --verbose.
    let env = FakeEnv::new();
    let project = env.project("app");
    let output = env.skybox_env(
        &project,
        &["opencode", "--help"],
        &[("FAKE_PODMAN_CHATTY", "1"), ("SKYBOX_VERBOSE", "1")],
    );
    assert_ok(&output);
    let err = stderr(&output);
    assert!(
        err.contains("STEP 1/1"),
        "SKYBOX_VERBOSE output missing: {err}"
    );
}

#[test]
fn failed_prebuilt_pull_leaves_state_untouched() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let config_path = env.config.join("skybox/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        format!(
            r#"{{"images":{{"node":"docker.io/library/node:24"}},"projects":{{"{}":"node"}}}}"#,
            project.display()
        ),
    )
    .unwrap();
    let output = env.skybox_env(&project, &[], &[("FAKE_PODMAN_FAIL_PULL", "1")]);
    assert!(!output.status.success());
    let err = stderr(&output);
    assert!(err.contains("image pull failed"), "{err}");
    assert!(
        err.contains("pull failed") && err.contains("Trying to pull"),
        "full podman output must be replayed on failure: {err}"
    );
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());
    let invocations = env.podman_invocations();
    assert!(invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("pull")));
    assert!(!invocations
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("run")));
}

#[test]
fn session_delete_on_bridged_session_removes_bridge_runtime_and_state() {
    let env = FakeEnv::new();
    let project = env.project("app");
    assert_ok(&env.skybox(&project, &["--bridge"]));
    let (id, data_dir, state_dir, runtime_dir) = env.session_dirs(&project);
    assert!(runtime_dir.exists());
    assert!(state_dir.join("bridge.pid").is_file());
    assert_eq!(env.invocations("setsid.log").len(), 1);

    assert_ok(&env.skybox(&project, &["session", "delete", &id]));
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());
    assert!(!runtime_dir.exists());
    assert!(!env
        .fake
        .join("containers")
        .join(format!("skybox-{id}"))
        .exists());
    assert!(project.is_dir());
}

#[test]
fn project_path_guard_refuses_root_home_system_and_managed_paths() {
    let env = FakeEnv::new();
    for forbidden in [Path::new("/"), Path::new("/tmp"), env.home.as_path()] {
        let output = env.skybox(forbidden, &[]);
        assert!(!output.status.success(), "{forbidden:?} must be refused");
        assert!(
            stderr(&output).contains("refusing to export protected host path"),
            "{}",
            stderr(&output)
        );
        assert!(env.podman_invocations().is_empty());
        assert!(session::list_count(&env.state) == 0);
    }
    // `skybox opencode` standalone remains allowed from a protected directory.
    let output = env.skybox(Path::new("/tmp"), &["opencode", "--help"]);
    assert_ok(&output);
}

fn discovered_image(env: &FakeEnv, name: &str) {
    let directory = env.config.join("skybox/images").join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("Containerfile"), "FROM scratch\n").unwrap();
}

fn snapshot_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, directory: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        for path in paths {
            let relative = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                out.push((format!("{relative}/"), Vec::new()));
                walk(base, &path, out);
            } else {
                out.push((relative, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn config_command_sets_gets_unsets_images_without_session_side_effects() {
    let env = FakeEnv::new();
    let project = env.project("config-app");
    let subdir = project.join("crates/a");
    fs::create_dir_all(&subdir).unwrap();
    discovered_image(&env, "rust");
    discovered_image(&env, "node");
    let config_path = env.config.join("skybox/config.json");

    let initial_get = assert_ok(&env.skybox(&project, &["config", "get", "image"]));
    assert_eq!(initial_get.trim(), "default");
    assert!(!config_path.exists());

    let set = env.skybox(&project, &["config", "set", "image", "rust"]);
    assert_ok(&set);
    assert_eq!(stdout(&set), "");
    assert_eq!(stderr(&set), "");
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(document["projects"][project.display().to_string()], "rust");
    assert!(document.get("default_image").is_none());
    assert!(env.podman_invocations().is_empty());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.data.join("skybox/sessions").exists());

    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "rust"
    );
    assert_eq!(
        assert_ok(&env.skybox(&subdir, &["config", "get", "image"])).trim(),
        "rust"
    );
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "--global", "image"])).trim(),
        "default"
    );

    assert_ok(&env.skybox(&project, &["config", "set", "--global", "image", "node"]));
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(document["default_image"], "node");
    assert_eq!(document["projects"][project.display().to_string()], "rust");
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "rust"
    );
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "--global", "image"])).trim(),
        "node"
    );

    assert_ok(&env.skybox(&project, &["config", "unset", "image"]));
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert!(document["projects"].as_object().unwrap().is_empty());
    assert_eq!(document["default_image"], "node");
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "node"
    );
    assert_ok(&env.skybox(&project, &["config", "unset", "--global", "image"]));
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "default"
    );
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "--global", "image"])).trim(),
        "default"
    );

    let before = fs::read(&config_path).unwrap();
    let unknown_image = env.skybox(&project, &["config", "set", "image", "does-not-exist"]);
    assert!(!unknown_image.status.success());
    assert!(
        stderr(&unknown_image).contains("unknown image `does-not-exist`"),
        "{}",
        stderr(&unknown_image)
    );
    assert_eq!(fs::read(&config_path).unwrap(), before);

    let unknown_setting = env.skybox(&project, &["config", "get", "nope"]);
    assert_eq!(unknown_setting.status.code(), Some(2));
    assert!(
        stderr(&unknown_setting).contains("unknown config setting `nope`"),
        "{}",
        stderr(&unknown_setting)
    );
    assert_eq!(fs::read(&config_path).unwrap(), before);

    let unknown_flag = env.skybox(&project, &["config", "get", "--wat", "image"]);
    assert_eq!(unknown_flag.status.code(), Some(2));
    assert!(
        stderr(&unknown_flag).contains("unknown flag `--wat`"),
        "{}",
        stderr(&unknown_flag)
    );
    assert_eq!(fs::read(&config_path).unwrap(), before);

    let protected = env.skybox(&env.home, &["config", "set", "image", "rust"]);
    assert!(!protected.status.success());
    assert!(
        stderr(&protected).contains("refusing to export protected host path"),
        "{}",
        stderr(&protected)
    );
    assert_eq!(fs::read(&config_path).unwrap(), before);

    let help = assert_ok(&env.skybox(&project, &["config", "--help"]));
    assert!(help.contains("skybox config get|set|unset"), "{help}");
    assert!(env.podman_invocations().is_empty());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.data.join("skybox/sessions").exists());
}

#[test]
fn config_command_inherited_prefix_unset_and_malformed_refusal() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let sibling = env.project("sibling");
    discovered_image(&env, "rust");
    discovered_image(&env, "node");
    let config_path = env.config.join("skybox/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let project_root = env.project_root.canonicalize().unwrap();
    let initial = serde_json::json!({
        "projects": {
            project_root.display().to_string(): "node",
            project.display().to_string(): "rust"
        }
    });
    fs::write(
        &config_path,
        serde_json::to_string_pretty(&initial).unwrap(),
    )
    .unwrap();

    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "rust"
    );
    assert_eq!(
        assert_ok(&env.skybox(&sibling, &["config", "get", "image"])).trim(),
        "node"
    );
    assert_ok(&env.skybox(&project, &["config", "unset", "image"]));
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    let projects = document["projects"].as_object().unwrap();
    assert!(!projects.contains_key(&project.display().to_string()));
    assert_eq!(projects[&project_root.display().to_string()], "node");
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "node"
    );

    let malformed_cases: &[(&str, &[&str], &str)] = &[
        (
            "not json",
            &["config", "set", "image", "rust"],
            "invalid JSON",
        ),
        (
            r#"{"bogus":1}"#,
            &["config", "set", "--global", "image", "rust"],
            "unknown field `bogus`",
        ),
    ];
    for (content, args, needle) in malformed_cases {
        fs::write(&config_path, content).unwrap();
        let output = env.skybox(&project, args);
        assert!(!output.status.success());
        assert!(stderr(&output).contains(needle), "{}", stderr(&output));
        assert_eq!(fs::read_to_string(&config_path).unwrap(), *content);
    }

    let invalid_entry = serde_json::json!({
        "projects": { project.display().to_string(): "missing" }
    });
    let invalid_text = serde_json::to_string_pretty(&invalid_entry).unwrap();
    fs::write(&config_path, &invalid_text).unwrap();
    let output = env.skybox(&project, &["config", "unset", "image"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unknown image `missing`"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read_to_string(&config_path).unwrap(), invalid_text);
    assert!(env.podman_invocations().is_empty());
    assert!(!env.state.join("skybox/sessions").exists());
    assert!(!env.data.join("skybox/sessions").exists());
}

#[test]
fn config_command_notes_and_preserves_existing_session_override() {
    let env = FakeEnv::new();
    let project = env.project("override-app");
    discovered_image(&env, "rust");
    assert_ok(&env.skybox(&project, &["--image", "default"]));
    let (_, _, state_dir, _) = env.session_dirs(&project);
    let record_path = state_dir.join("record.json");
    let record_before = fs::read(&record_path).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&record_before).unwrap();
    assert_eq!(record["image_override"], "default");
    let container_name = record["container_name"].as_str().unwrap();
    let container_dir = env.fake.join("containers").join(container_name);
    let container_before = snapshot_tree(&container_dir);
    let podman_before = env.podman_invocations().len();

    let set = env.skybox(&project, &["config", "set", "image", "rust"]);
    assert_ok(&set);
    assert_eq!(stdout(&set), "");
    let note = stderr(&set);
    assert!(note.contains("note:"), "{note}");
    assert!(note.contains("override `default`"), "{note}");
    assert_eq!(fs::read(&record_path).unwrap(), record_before);
    assert_eq!(snapshot_tree(&container_dir), container_before);
    assert_eq!(env.podman_invocations().len(), podman_before);

    let config_path = env.config.join("skybox/config.json");
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(document["projects"][project.display().to_string()], "rust");
    assert_eq!(
        assert_ok(&env.skybox(&project, &["config", "get", "image"])).trim(),
        "rust"
    );
    let list = assert_ok(&env.skybox(&project, &["list"]));
    assert!(list.contains("default"), "{list}");
    assert!(!list.contains("rust"), "{list}");

    assert_ok(&env.skybox(&project, &["config", "unset", "image"]));
    assert_eq!(fs::read(&record_path).unwrap(), record_before);
    assert_eq!(snapshot_tree(&container_dir), container_before);
}

mod session {
    use std::fs;
    use std::path::Path;

    pub fn list_count(state_home: &Path) -> usize {
        let root = state_home.join("skybox/sessions");
        let Ok(entries) = fs::read_dir(root) else {
            return 0;
        };
        entries.filter_map(Result::ok).count()
    }
}

#[test]
fn bridge_is_opt_in_session_scoped_and_unmount_stops_it() {
    let env = FakeEnv::new();
    let bridged = env.project("bridged");
    let plain = env.project("plain");

    // Default launch: no bridge process started.
    assert_ok(&env.skybox(&plain, &[]));
    assert!(env.invocations("setsid.log").is_empty());
    assert_eq!(env.record(&plain)["bridge"], serde_json::Value::Null);

    assert_ok(&env.skybox(&bridged, &["--bridge"]));
    let (id, _, state_dir, runtime_dir) = env.session_dirs(&bridged);
    let setsid = env.invocations("setsid.log");
    assert_eq!(setsid.len(), 1, "{setsid:?}");
    let args = &setsid[0];
    assert_eq!(args[0], "--fork");
    assert!(args.contains(&"--socket".to_owned()));
    assert!(args.contains(&format!("{}/bridge.sock", runtime_dir.display())));
    assert!(args.contains(&"--state-dir".to_owned()));
    assert!(args.contains(&state_dir.display().to_string()));
    assert!(!args.iter().any(|arg| arg.contains("allow-uid")
        || arg.contains("allow-gid")
        || arg.contains("projects-root")));
    let record = env.record(&bridged);
    assert_eq!(
        record["bridge"]["socket"],
        format!("{}/bridge.sock", runtime_dir.display())
    );
    assert_eq!(
        record["bridge"]["pid_file"],
        state_dir.join("bridge.pid").display().to_string()
    );
    assert!(runtime_dir.is_dir());
    let _ = id;

    assert_ok(&env.skybox(&bridged, &["unmount"]));
    let record = env.record(&bridged);
    assert_eq!(record["bridge"], serde_json::Value::Null);
    assert!(
        !runtime_dir.exists(),
        "unmount removes the session runtime socket dir"
    );
    assert!(state_dir.exists(), "unmount keeps host-only state");
}

#[test]
fn missing_or_invalid_mcp_binary_refuses_before_state_or_container_changes() {
    let env = FakeEnv::new();
    let project = env.project("app");
    let missing = env.temp.path().join("missing-skybox-mcp");
    let output = env.skybox_env(&project, &[], &[("SKYBOX_MCP", missing.to_str().unwrap())]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("skybox-mcp"), "{error}");
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());
    let invocations = env.podman_invocations();
    assert!(
        invocations.iter().all(|args| !matches!(
            args.first().map(String::as_str),
            Some("build") | Some("pull") | Some("run")
        )),
        "{invocations:?}"
    );

    let non_executable = env.temp.path().join("non-executable-skybox-mcp");
    fs::write(&non_executable, "not executable").unwrap();
    let output = env.skybox_env(
        &project,
        &[],
        &[("SKYBOX_MCP", non_executable.to_str().unwrap())],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("not executable"),
        "{}",
        stderr(&output)
    );
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());

    let standalone = env.project("standalone");
    let output = env.skybox_env(
        &standalone,
        &["opencode", "--help"],
        &[("SKYBOX_MCP", missing.to_str().unwrap())],
    );
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("skybox-mcp"),
        "{}",
        stderr(&output)
    );
    assert!(!env
        .podman_invocations()
        .iter()
        .any(|args| args.first().map(String::as_str) == Some("run")));
}

#[test]
fn preflight_failures_are_actionable_and_refuse_before_state() {
    let env = FakeEnv::new();
    let project = env.project("app");
    fs::write(env.temp.path().join("subuid"), "other:100000:65536\n").unwrap();
    let output = env.skybox(&project, &[]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("Podman preflight failed"), "{error}");
    assert!(
        error.contains("no subordinate UID range for `testuser`"),
        "{error}"
    );
    assert!(error.contains("podman system migrate"), "{error}");
    let (_, data_dir, state_dir, _) = env.session_dirs(&project);
    assert!(!data_dir.exists());
    assert!(!state_dir.exists());
    assert!(env
        .podman_invocations()
        .iter()
        .all(|args| args.first().map(String::as_str) == Some("info")));

    fs::write(env.temp.path().join("subuid"), "testuser:100000:65536\n").unwrap();
    let output = env.skybox_env(&project, &[], &[("FAKE_PODMAN_ROOTLESS", "false")]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("rootful"), "{}", stderr(&output));

    let output = env.skybox_env(&project, &[], &[("FAKE_PODMAN_INFO_FAIL", "1")]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("cannot clone"), "{error}");
    assert!(error.contains("podman system migrate"), "{error}");
}

fn write_skybox_config(env: &FakeEnv, text: &str) {
    let path = env.config.join("skybox/config.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn network_arg_of(args: &[String]) -> String {
    let mut network: Vec<&String> = args
        .iter()
        .filter(|arg| arg.starts_with("--network="))
        .collect();
    assert_eq!(network.len(), 1, "expected one network argument: {args:?}");
    network.pop().unwrap().clone()
}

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
