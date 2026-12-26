//! Rootless Podman preflight checks.
//!
//! Every check has an actionable repair hint. `check` is driven through a
//! small probe trait so the failure modes can be unit-tested without root
//! files, setuid binaries or a working rootless Podman.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::podman::{find_in_path, is_executable};

pub const DEFAULT_PODMAN: &str = "podman";

/// Option groups the `host-only` pasta argv depends on. `host-only` fails
/// closed unless the installed pasta helper advertises all of them.
const HOST_ONLY_PASTA_OPTIONS: &[(&str, &[&str])] = &[
    ("`--ipv4-only`", &["--ipv4-only"]),
    (
        "loopback outbound (`-o`/`--outbound`)",
        &["-o", "--outbound"],
    ),
    ("DNS control (`-D`/`--dns`)", &["-D", "--dns"]),
    ("`--no-icmp`", &["--no-icmp"]),
    ("`--no-udp`", &["--no-udp"]),
    ("TCP forward (`-T`/`--tcp-ports`)", &["-T", "--tcp-ports"]),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperStatus {
    pub path: PathBuf,
    pub privileged: bool,
    pub mechanism: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsernsStatus {
    Enabled,
    Disabled(String),
    Unknown,
}

pub trait PreflightProbe {
    fn podman_binary(&self) -> Option<PathBuf>;
    fn podman_rootless(&self, podman: &Path) -> Result<bool, String>;
    fn user_name(&self) -> String;
    fn uid(&self) -> u32;
    fn subuid(&self) -> Result<String, String>;
    fn subgid(&self) -> Result<String, String>;
    fn helper(&self, name: &str) -> Result<Option<HelperStatus>, String>;
    fn unprivileged_userns(&self) -> UsernsStatus;
}

pub struct SystemProbe;

impl PreflightProbe for SystemProbe {
    fn podman_binary(&self) -> Option<PathBuf> {
        resolve_podman_binary()
    }

    fn podman_rootless(&self, podman: &Path) -> Result<bool, String> {
        podman_rootless(podman)
    }

    fn user_name(&self) -> String {
        if let Ok(user) = env::var("USER") {
            if !user.is_empty() {
                return user;
            }
        }
        current_user_name().unwrap_or_else(|| rustix::process::geteuid().as_raw().to_string())
    }

    fn uid(&self) -> u32 {
        rustix::process::geteuid().as_raw()
    }

    fn subuid(&self) -> Result<String, String> {
        let path = env::var_os("SKYBOX_SUBUID_PATH")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/subuid"));
        fs::read_to_string(&path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))
    }

    fn subgid(&self) -> Result<String, String> {
        let path = env::var_os("SKYBOX_SUBGID_PATH")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/subgid"));
        fs::read_to_string(&path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))
    }

    fn helper(&self, name: &str) -> Result<Option<HelperStatus>, String> {
        let Some(executable) = find_in_path(name) else {
            // A non-executable file on PATH is still a useful diagnostic.
            if let Some(path) = env::var_os("PATH") {
                for directory in env::split_paths(&path) {
                    let candidate = directory.join(name);
                    if !is_executable(&candidate) && fs::symlink_metadata(&candidate).is_ok() {
                        return Err(format!("{} is not executable", candidate.display()));
                    }
                }
            }
            return Ok(None);
        };
        let metadata = fs::metadata(&executable)
            .map_err(|error| format!("could not stat {}: {error}", executable.display()))?;
        if metadata.mode() & 0o111 == 0 {
            return Err(format!("{} is not executable", executable.display()));
        }
        let setuid_root = metadata.uid() == 0 && metadata.mode() & 0o4000 != 0;
        if setuid_root {
            return Ok(Some(HelperStatus {
                path: executable,
                privileged: true,
                mechanism: "setuid-root".to_owned(),
            }));
        }
        let cap = if name == "newgidmap" {
            "cap_setgid"
        } else {
            "cap_setuid"
        };
        let has_cap = find_in_path("getcap")
            .map(|getcap| {
                Command::new(getcap)
                    .arg(&executable)
                    .stdin(Stdio::null())
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| String::from_utf8_lossy(&output.stdout).contains(cap))
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        Ok(Some(HelperStatus {
            path: executable,
            privileged: has_cap,
            mechanism: if has_cap {
                format!("file capability {cap}")
            } else {
                "no setuid bit or file capability".to_owned()
            },
        }))
    }

    fn unprivileged_userns(&self) -> UsernsStatus {
        system_userns_status()
    }
}

/// Resolve the Podman executable; `SKYBOX_PODMAN` is a test/developer
/// override, otherwise the first `podman` on `PATH`.
pub fn resolve_podman_binary() -> Option<PathBuf> {
    if let Some(value) = env::var_os("SKYBOX_PODMAN").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        if path.components().count() > 1 || path.is_absolute() {
            return is_executable(&path).then_some(path);
        }
        if let Some(text) = path.to_str() {
            return find_in_path(text);
        }
    }
    find_in_path(DEFAULT_PODMAN)
}

pub fn podman_rootless(podman: &Path) -> Result<bool, String> {
    let output = Command::new(podman)
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .output()
        .map_err(|error| format!("could not run {}: {error}", podman.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("podman info exited non-zero");
        return Err(detail.to_owned());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    match stdout.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "unexpected podman rootless value `{other}` (expected true or false)"
        )),
    }
}

fn current_user_name() -> Option<String> {
    let uid = rustix::process::geteuid().as_raw().to_string();
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _password = fields.next()?;
        let user_id = fields.next()?;
        (user_id == uid).then(|| name.to_owned())
    })
}

fn system_userns_status() -> UsernsStatus {
    let clone_path = env::var_os("SKYBOX_UNPRIVILEGED_USERNS_CLONE_PATH")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/proc/sys/kernel/unprivileged_userns_clone"));
    if let Ok(text) = fs::read_to_string(&clone_path) {
        return match text.trim() {
            "0" => UsernsStatus::Disabled(format!("{} is 0", clone_path.display())),
            _ => UsernsStatus::Enabled,
        };
    }
    let max_path = Path::new("/proc/sys/user/max_user_namespaces");
    if let Ok(text) = fs::read_to_string(max_path) {
        return match text.trim().parse::<u64>() {
            Ok(0) => UsernsStatus::Disabled(format!("{} is 0", max_path.display())),
            Ok(_) => UsernsStatus::Enabled,
            Err(_) => UsernsStatus::Unknown,
        };
    }
    UsernsStatus::Unknown
}

fn range_present(text: &str, user: &str, uid: u32) -> bool {
    let uid_text = uid.to_string();
    text.lines().any(|line| {
        let mut fields = line.split(':');
        let Some(name) = fields.next() else {
            return false;
        };
        let Some(start) = fields.next() else {
            return false;
        };
        let Some(count) = fields.next() else {
            return false;
        };
        if name != user && name != uid_text {
            return false;
        }
        matches!(
            (start.trim().parse::<u64>(), count.trim().parse::<u64>()),
            (Ok(_), Ok(count)) if count > 0
        )
    })
}

/// Validate every precondition and return all failures at once so the user can
/// fix them in one go.
pub fn check(probe: &impl PreflightProbe) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let user = probe.user_name();
    let uid = probe.uid();

    let podman = probe.podman_binary();
    match &podman {
        Some(podman) => match probe.podman_rootless(podman) {
            Ok(true) => {}
            Ok(false) => errors.push(
                "podman is running rootful (Rootless=false); run `skybox` as your normal user \
                 with rootless Podman, not as root"
                    .to_owned(),
            ),
            Err(error) => errors.push(format!(
                "podman rootless check failed: {error}; check the rootless setup and run \
                 `podman system migrate`"
            )),
        },
        None => errors.push(
            "podman is not installed or not on PATH; install rootless Podman and ensure \
             `podman` is available on PATH"
                .to_owned(),
        ),
    }

    match probe.subuid() {
        Ok(text) if range_present(&text, &user, uid) => {}
        Ok(_) => errors.push(format!(
            "no subordinate UID range for `{user}` in /etc/subuid; add a subordinate UID \
             range for `{user}` in /etc/subuid and /etc/subgid (choose a free range), then \
             run: podman system migrate"
        )),
        Err(error) => errors.push(format!(
            "could not verify subordinate UID ranges: {error}; ensure /etc/subuid contains a \
             subordinate UID range for `{user}`"
        )),
    }

    match probe.subgid() {
        Ok(text) if range_present(&text, &user, uid) => {}
        Ok(_) => errors.push(format!(
            "no subordinate GID range for `{user}` in /etc/subgid; add a subordinate GID \
             range for `{user}` in /etc/subuid and /etc/subgid (choose a free range), then \
             run: podman system migrate"
        )),
        Err(error) => errors.push(format!(
            "could not verify subordinate GID ranges: {error}; ensure /etc/subgid contains a \
             subordinate GID range for `{user}`"
        )),
    }

    for (name, capability) in [("newuidmap", "cap_setuid"), ("newgidmap", "cap_setgid")] {
        match probe.helper(name) {
            Ok(Some(status)) if status.privileged => {}
            Ok(Some(status)) => errors.push(format!(
                "`{name}` at {} is not privileged ({}); it needs setuid-root or the \
                 {capability} file capability; install the shadow/uidmap package providing \
                 `{name}` and make it setuid-root or grant it {capability}",
                status.path.display(),
                status.mechanism
            )),
            Ok(None) => errors.push(format!(
                "`{name}` is not installed or not executable on PATH; install the \
                 shadow/uidmap package providing `{name}` and make it setuid-root or grant \
                 it {capability}"
            )),
            Err(error) => errors.push(format!("`{name}` check failed: {error}")),
        }
    }

    match probe.unprivileged_userns() {
        UsernsStatus::Disabled(detail) => errors.push(format!(
            "unprivileged user namespaces are disabled ({detail}); enable unprivileged user \
             namespaces as appropriate for your kernel (for example by changing the kernel \
             setting reported above)"
        )),
        UsernsStatus::Unknown => errors.push(
            "could not verify unprivileged user namespace support (missing \
             /proc/sys/kernel/unprivileged_userns_clone and /proc/sys/user/max_user_namespaces)"
                .to_owned(),
        ),
        UsernsStatus::Enabled => {}
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub fn preflight() -> Result<(), String> {
    match check(&SystemProbe) {
        Ok(()) => Ok(()),
        Err(errors) => Err(format!(
            "Podman preflight failed:\n{}",
            errors
                .iter()
                .map(|error| format!("  - {error}"))
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

/// Resolve the pasta helper; `SKYBOX_PASTA` is a test/developer override,
/// otherwise the first `pasta` on PATH, then the common Podman libexec path.
pub fn resolve_pasta_binary() -> Option<PathBuf> {
    if let Some(value) = env::var_os("SKYBOX_PASTA").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        if path.components().count() > 1 || path.is_absolute() {
            return is_executable(&path).then_some(path);
        }
        if let Some(text) = path.to_str() {
            return find_in_path(text);
        }
    }
    find_in_path("pasta").or_else(|| {
        let libexec = PathBuf::from("/usr/libexec/podman/pasta");
        is_executable(&libexec).then_some(libexec)
    })
}

fn missing_host_only_pasta_options(help: &str) -> Vec<&'static str> {
    let tokens: HashSet<&str> = help
        .split(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
        .filter(|token| token.starts_with('-') && token.len() > 1)
        .collect();
    HOST_ONLY_PASTA_OPTIONS
        .iter()
        .filter(|(_, aliases)| !aliases.iter().any(|alias| tokens.contains(alias)))
        .map(|(label, _)| *label)
        .collect()
}

fn check_host_only_pasta(pasta: &Path) -> Result<(), String> {
    let output = Command::new(pasta)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| {
            format!(
                "host-only network policy capability check could not run {}: {error}; refusing \
                 host-only fail-closed — use `--network open` or verify pasta on a real \
                 rootless Podman host",
                pasta.display()
            )
        })?;
    let mut help = String::from_utf8_lossy(&output.stdout).into_owned();
    help.push('\n');
    help.push_str(&String::from_utf8_lossy(&output.stderr));
    let missing = missing_host_only_pasta_options(&help);
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "host-only network policy requires rootless pasta options but {} does not advertise \
         {} ({}); refusing host-only fail-closed — update passt/pasta and verify the mode on a \
         real rootless Podman host, or use `--network open`",
        pasta.display(),
        missing.join(", "),
        output.status
    ))
}

/// Fail-closed capability guard for the unverified `host-only` pasta argv.
/// Called before image preparation, container, or state work when the
/// effective network policy is `host-only`.
pub fn host_only_network_preflight() -> Result<(), String> {
    let Some(pasta) = resolve_pasta_binary() else {
        return Err(
            "host-only network policy requires the rootless `pasta` helper (passt) but it is \
             not installed or not on PATH; refusing host-only fail-closed — install passt and \
             verify host-only on a real rootless Podman host, or use `--network open`"
                .to_owned(),
        );
    };
    check_host_only_pasta(&pasta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn podman_rootless_retrying(podman: &Path) -> Result<bool, String> {
        for attempt in 0..100 {
            match podman_rootless(podman) {
                Err(error) if error.contains("Text file busy") && attempt < 99 => {
                    std::thread::yield_now();
                }
                result => return result,
            }
        }
        unreachable!("bounded retry loop returns or panics")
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

    struct FakeProbe {
        podman: Option<PathBuf>,
        rootless: Result<bool, String>,
        user: String,
        uid: u32,
        subuid: Result<String, String>,
        subgid: Result<String, String>,
        newuidmap: Result<Option<HelperStatus>, String>,
        newgidmap: Result<Option<HelperStatus>, String>,
        userns: UsernsStatus,
    }

    impl FakeProbe {
        fn passing() -> Self {
            let helper = |name: &str| HelperStatus {
                path: PathBuf::from(format!("/usr/bin/{name}")),
                privileged: true,
                mechanism: "setuid-root".to_owned(),
            };
            Self {
                podman: Some(PathBuf::from("/usr/bin/podman")),
                rootless: Ok(true),
                user: "alice".to_owned(),
                uid: 1000,
                subuid: Ok("alice:100000:65536\n".to_owned()),
                subgid: Ok("alice:100000:65536\n".to_owned()),
                newuidmap: Ok(Some(helper("newuidmap"))),
                newgidmap: Ok(Some(helper("newgidmap"))),
                userns: UsernsStatus::Enabled,
            }
        }
    }

    impl PreflightProbe for FakeProbe {
        fn podman_binary(&self) -> Option<PathBuf> {
            self.podman.clone()
        }
        fn podman_rootless(&self, _podman: &Path) -> Result<bool, String> {
            self.rootless.clone()
        }
        fn user_name(&self) -> String {
            self.user.clone()
        }
        fn uid(&self) -> u32 {
            self.uid
        }
        fn subuid(&self) -> Result<String, String> {
            self.subuid.clone()
        }
        fn subgid(&self) -> Result<String, String> {
            self.subgid.clone()
        }
        fn helper(&self, name: &str) -> Result<Option<HelperStatus>, String> {
            if name == "newuidmap" {
                self.newuidmap.clone()
            } else {
                self.newgidmap.clone()
            }
        }
        fn unprivileged_userns(&self) -> UsernsStatus {
            self.userns.clone()
        }
    }

    #[test]
    fn passing_environment_has_no_errors() {
        assert_eq!(check(&FakeProbe::passing()), Ok(()));
    }

    #[test]
    fn missing_subuid_fails_with_repair_hint() {
        let mut probe = FakeProbe::passing();
        probe.subuid = Ok("bob:100000:65536\n".to_owned());
        let errors = check(&probe).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("no subordinate UID range for `alice`"));
        assert!(errors[0].contains("add a subordinate UID range for `alice`"));
        assert!(errors[0].contains("podman system migrate"));
        assert!(!errors[0].contains("usermod"));
        assert!(!errors[0].contains("pacman"));
    }

    #[test]
    fn missing_subgid_and_zero_count_fail() {
        let mut probe = FakeProbe::passing();
        probe.subuid = Ok("alice:100000:0\n".to_owned());
        probe.subgid = Err("permission denied".to_owned());
        let errors = check(&probe).unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().any(|error| error.contains("subordinate UID")));
        assert!(errors.iter().any(|error| error.contains("subordinate GID")));
    }

    #[test]
    fn rootful_podman_and_missing_podman_fail() {
        let mut probe = FakeProbe::passing();
        probe.rootless = Ok(false);
        let errors = check(&probe).unwrap_err();
        assert!(errors[0].contains("rootful"), "{errors:?}");

        probe.rootless = Err("cannot clone: Operation not permitted".to_owned());
        let errors = check(&probe).unwrap_err();
        assert!(errors[0].contains("cannot clone"), "{errors:?}");
        assert!(errors[0].contains("podman system migrate"));

        probe.podman = None;
        let errors = check(&probe).unwrap_err();
        assert!(errors[0].contains("podman is not installed"), "{errors:?}");
        assert!(errors[0].contains("install rootless Podman"), "{errors:?}");
        assert!(!errors[0].contains("pacman"), "{errors:?}");
    }

    #[test]
    fn missing_or_unprivileged_helpers_fail() {
        let mut probe = FakeProbe::passing();
        probe.newuidmap = Ok(None);
        probe.newgidmap = Ok(Some(HelperStatus {
            path: PathBuf::from("/usr/bin/newgidmap"),
            privileged: false,
            mechanism: "no setuid bit or file capability".to_owned(),
        }));
        let errors = check(&probe).unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("newuidmap"));
        assert!(errors[0].contains("shadow/uidmap"));
        assert!(!errors[0].contains("pacman"));
        assert!(errors[1].contains("newgidmap"));
        assert!(errors[1].contains("cap_setgid"));
        assert!(errors[1].contains("setuid-root"));
        assert!(!errors[1].contains("pacman"));
    }

    #[test]
    fn disabled_userns_fails() {
        let mut probe = FakeProbe::passing();
        probe.userns = UsernsStatus::Disabled("unprivileged_userns_clone is 0".to_owned());
        let errors = check(&probe).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("unprivileged user namespaces"));
        assert!(errors[0].contains("enable unprivileged user namespaces"));
        assert!(!errors[0].contains("sysctl"));

        probe.userns = UsernsStatus::Unknown;
        let errors = check(&probe).unwrap_err();
        assert!(errors[0].contains("could not verify"));
    }

    #[test]
    fn subuid_accepts_numeric_uid_and_ignores_other_users() {
        assert!(range_present("alice:100000:65536\n", "alice", 1000));
        assert!(range_present("1000:100000:65536\n", "alice", 1000));
        assert!(!range_present("alice:100000:0\n", "alice", 1000));
        assert!(!range_present("bob:100000:65536\n", "alice", 1000));
        assert!(!range_present("alice:bad:65536\n", "alice", 1000));
        assert!(!range_present("", "alice", 1000));
    }

    #[test]
    fn host_only_pasta_help_requires_every_required_option() {
        let complete = "Usage: pasta [OPTIONS]\n  -o, --outbound ADDR\n  -D, --dns ADDR\n  \
                        -T, --tcp-ports SPEC\n  --ipv4-only\n  --no-icmp\n  --no-udp\n";
        assert!(missing_host_only_pasta_options(complete).is_empty());
        for omitted in [
            "--ipv4-only",
            "--no-icmp",
            "--no-udp",
            "-o, --outbound",
            "-D, --dns",
            "-T, --tcp-ports",
        ] {
            let help: String = complete
                .lines()
                .filter(|line| !line.contains(omitted))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !missing_host_only_pasta_options(&help).is_empty(),
                "{omitted} must be required"
            );
        }
        assert_eq!(missing_host_only_pasta_options("").len(), 6);
        // Short aliases are accepted when long names are absent.
        let short = " -o, -D, -T, --ipv4-only, --no-icmp, --no-udp\n";
        assert!(missing_host_only_pasta_options(short).is_empty());
    }

    #[test]
    fn host_only_pasta_check_fails_closed_on_missing_or_incomplete_helper() {
        let temp = tempfile::tempdir().unwrap();
        let good = temp.path().join("pasta");
        write_executable(
            &good,
            "#!/bin/sh\nprintf '%s\\n' 'Usage: pasta' ' -o, --outbound ADDR' ' -D, --dns ADDR' ' -T, --tcp-ports SPEC' ' --ipv4-only' ' --no-icmp' ' --no-udp'\n",
        );
        assert_eq!(check_host_only_pasta(&good), Ok(()));

        let incomplete = temp.path().join("old-pasta");
        write_executable(
            &incomplete,
            "#!/bin/sh\nprintf '%s\\n' 'Usage: pasta' ' -T, --tcp-ports SPEC' ' --no-icmp' ' --no-udp'\n",
        );
        let error = check_host_only_pasta(&incomplete).unwrap_err();
        assert!(error.contains("refusing host-only fail-closed"), "{error}");
        assert!(error.contains("--ipv4-only"), "{error}");
        assert!(error.contains("--network open"), "{error}");

        let error = check_host_only_pasta(&temp.path().join("missing")).unwrap_err();
        assert!(error.contains("could not run"), "{error}");
        assert!(error.contains("fail-closed"), "{error}");
    }

    #[test]
    fn fake_podman_info_script_is_parsed() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("podman");
        write_executable(&script, "#!/bin/sh\nprintf 'true\\n'\n");
        assert_eq!(podman_rootless_retrying(&script), Ok(true));

        write_executable(&script, "#!/bin/sh\necho 'nope' >&2\nexit 1\n");
        let error = podman_rootless_retrying(&script).unwrap_err();
        assert!(error.contains("nope"), "{error}");

        write_executable(&script, "#!/bin/sh\nprintf 'false\\n'\n");
        assert_eq!(podman_rootless_retrying(&script), Ok(false));
    }
}
