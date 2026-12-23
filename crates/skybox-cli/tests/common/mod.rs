//! End-to-end CLI tests against a fake rootless Podman script in temporary
//! XDG directories. These exercise the real `skybox` binary without requiring
//! a working kernel user namespace.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub struct FakeEnv {
    pub temp: tempfile::TempDir,
    pub home: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
    pub runtime: PathBuf,
    pub agent: PathBuf,
    pub fake: PathBuf,
    pub bin: PathBuf,
    pub project_root: PathBuf,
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
    pub fn new() -> Self {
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

    pub fn project(&self, name: &str) -> PathBuf {
        let project = self.project_root.join(name);
        fs::create_dir_all(&project).unwrap();
        fs::canonicalize(&project).unwrap()
    }

    pub fn base_env(&self) -> Vec<(String, String)> {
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

    pub fn skybox(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_skybox"));
        command.env_clear();
        command.envs(self.base_env());
        command.current_dir(cwd);
        command.args(args);
        command.output().unwrap()
    }

    pub fn skybox_env(&self, cwd: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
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

    pub fn invocations(&self, log: &str) -> Vec<Vec<String>> {
        let path = self.fake.join(log);
        let Ok(text) = fs::read_to_string(path) else {
            return Vec::new();
        };
        text.split("=====\n")
            .filter(|block| !block.trim().is_empty())
            .map(|block| block.lines().map(str::to_owned).collect())
            .collect()
    }

    pub fn podman_invocations(&self) -> Vec<Vec<String>> {
        self.invocations("argv.log")
    }

    pub fn session_dirs(&self, project: &Path) -> (String, PathBuf, PathBuf, PathBuf) {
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

    pub fn record(&self, project: &Path) -> serde_json::Value {
        let (_, _, state, _) = self.session_dirs(project);
        serde_json::from_str(&fs::read_to_string(state.join("record.json")).unwrap()).unwrap()
    }
}

pub fn chmod(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub fn sha256_prefix(project: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(project.as_os_str().as_bytes());
    hex::encode(digest)[..12].to_owned()
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

pub fn assert_ok(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed: {}\nstdout: {}\nstderr: {}",
        output.status,
        stdout(output),
        stderr(output)
    );
    stdout(output)
}

pub fn value_after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

pub fn env_value<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    value_after(args, "--env")
        .into_iter()
        .find_map(|value| value.strip_prefix(&prefix))
}

pub fn run_image_descriptor(run: &[String]) -> skybox_types::session::ImageDescriptor {
    let raw = env_value(run, skybox_types::session::IMAGE_ENV)
        .expect("run invocation carries SKYBOX_IMAGE");
    skybox_types::session::parse_image_descriptor(raw).expect("valid image descriptor")
}

pub fn write_suggestion(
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

pub fn run_invocation(invocations: &[Vec<String>], detach: bool) -> Option<&Vec<String>> {
    invocations.iter().find(|args| {
        args.first().map(String::as_str) == Some("run")
            && args.iter().any(|arg| arg == "--detach") == detach
    })
}

pub fn run_invocations(invocations: &[Vec<String>], detach: bool) -> Vec<&Vec<String>> {
    invocations
        .iter()
        .filter(|args| {
            args.first().map(String::as_str) == Some("run")
                && args.iter().any(|arg| arg == "--detach") == detach
        })
        .collect()
}

pub fn init_git(project: &Path) {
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

