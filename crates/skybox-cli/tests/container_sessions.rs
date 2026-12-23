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
    if [ "${FAKE_PODMAN_FAIL_BUILD:-0}" = "1" ]; then echo "Containerfile failed" >&2; exit 1; fi
    shift
    ref=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --tag) ref="$2"; shift 2;;
        --file|--build-arg) shift 2;;
        *) shift;;
      esac
    done
    key=$(printf '%s' "$ref" | tr -c 'A-Za-z0-9' '_')
    mkdir -p "$state/images"
    echo "${FAKE_PODMAN_IMAGE_ID:-sha256:fake-image}" > "$state/images/$key"
    exit 0
    ;;
  pull)
    if [ "${FAKE_PODMAN_FAIL_PULL:-0}" = "1" ]; then echo "pull failed" >&2; exit 1; fi
    ref="$2"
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
        fs::write(&podman, PODMAN_SCRIPT).unwrap();
        chmod(&podman);

        let getcap = bin.join("getcap");
        fs::write(
            &getcap,
            "#!/bin/sh\ncase \"$1\" in *newgidmap) echo \"$1 cap_setgid=ep\";; *) echo \"$1 cap_setuid=ep\";; esac\n",
        )
        .unwrap();
        chmod(&getcap);

        let setsid = bin.join("setsid");
        fs::write(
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
        )
        .unwrap();
        chmod(&setsid);

        let bridge = bin.join("skybox-bridge");
        fs::write(&bridge, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(&bridge);

        let skybox_mcp = bin.join("skybox-mcp");
        fs::write(&skybox_mcp, "#!/bin/sh\nexit 0\n").unwrap();
        chmod(&skybox_mcp);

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
        let path = format!("{}:/usr/bin:/bin", self.bin.display());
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
}

fn chmod(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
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

fn env_value<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    value_after(args, "--env")
        .into_iter()
        .find_map(|value| value.strip_prefix(&prefix))
}

fn run_image_descriptor(run: &[String]) -> skybox_types::session::ImageDescriptor {
    let raw = env_value(run, skybox_types::session::IMAGE_ENV)
        .expect("run invocation carries SKYBOX_IMAGE");
    skybox_types::session::parse_image_descriptor(raw).expect("valid image descriptor")
}

fn write_suggestion(
    descriptor: &skybox_types::session::ImageDescriptor,
    data_dir: &Path,
    containerfile: &str,
    summary: &str,
) -> PathBuf {
    let suggestion = skybox_types::session::containerfile_suggestion_from_descriptor(
        descriptor,
        containerfile,
        summary,
    )
    .unwrap();
    let directory = data_dir.join("suggestions");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(skybox_types::session::SUGGESTION_FILE_NAME);
    fs::write(
        &path,
        skybox_types::session::format_containerfile_suggestion(&suggestion),
    )
    .unwrap();
    path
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
            "{}:{home_s}/.config/opencode:rw",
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
    assert!(volumes.contains(
        &format!(
            "{}:{home_s}/.config/opencode/AGENTS.md:ro",
            env.agent.join("config/opencode/AGENTS.md").display()
        )
        .as_str()
    ));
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
        assert!(volumes
            .iter()
            .any(|volume| volume.starts_with(&format!("{}:", shared_config.display()))));
        assert!(volumes
            .iter()
            .any(|volume| volume.starts_with(&format!("{}:", shared_auth.display()))));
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
    assert!(
        stderr(&output).contains("image build failed"),
        "{}",
        stderr(&output)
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
    assert_eq!(volumes.len(), 4, "{volumes:?}");
    assert!(volumes.iter().all(|volume| !volume.contains("/projects/")));
    let mcp_s = env.bin.join("skybox-mcp").display().to_string();
    assert!(volumes.contains(&format!("{mcp_s}:/usr/local/bin/skybox-mcp:ro").as_str()));
    assert!(volumes.iter().any(|volume| volume.starts_with(&format!(
        "{}:/home/agent/",
        env.agent.join("config/opencode").display()
    ))));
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
    assert!(
        stderr(&output).contains("image pull failed"),
        "{}",
        stderr(&output)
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
