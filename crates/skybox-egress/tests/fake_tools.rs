//! `skybox-egress` runs only fake `git`/`gh` programs: this file asserts the
//! exact argv, the scrubbed environment, and that no shell ever sees an
//! agent-supplied string.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use skybox_egress::{
    auth_status, gh, git, issue_create, issue_list, issue_view, ls_remote, ls_remote_branch,
    ls_remote_default, pr_create, pr_edit, pr_list, pr_list_head, pr_view, push, EgressError,
    GIT_SAFE_OPTS,
};
use skybox_policy::{
    CreateIssuePlan, GetIssuePlan, GithubSshRemote, IssueListPlan, IssueState, OpenPrPlan,
    UpdatePrPlan,
};

/// `PATH` and the fake record path are process-global; tests share one lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

const REMOTE_URL: &str = "git@github.com:owner/repo.git";
const TOP: &str = "/export/repo";

/// Records argv, stdin and environment, then behaves like the program it
/// stands in for. No argument is ever evaluated by a shell.
const SCRIPT: &str = r#"#!/bin/sh
{
    printf '%s\n' "$0" "$@"
} > "$FAKE_RECORD.argv"
cat > "$FAKE_RECORD.stdin"
env > "$FAKE_RECORD.env"
printf '%s' "${FAKE_STDOUT:-}"
printf '%s' "${FAKE_STDERR:-}" >&2
if [ -n "${FAKE_SLEEP:-}" ]; then
    exec sleep "$FAKE_SLEEP"
fi
exit "${FAKE_EXIT:-0}"
"#;

// Close the file before renaming so it is never executable while open for writing.
fn write_script(path: &Path) {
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
        file.write_all(SCRIPT.as_bytes()).unwrap();
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    fs::rename(&temporary, path).unwrap();
}

struct FakeTools {
    _temp: tempfile::TempDir,
    bin: PathBuf,
    record: PathBuf,
    previous_path: Option<OsString>,
    _guard: MutexGuard<'static, ()>,
}

impl FakeTools {
    fn new() -> Self {
        let guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        write_script(&bin.join("git"));
        write_script(&bin.join("gh"));

        let record = temp.path().join("record");
        let previous_path = env::var_os("PATH");
        let mut paths = vec![bin.clone()];
        if let Some(existing) = &previous_path {
            paths.extend(env::split_paths(existing));
        }
        env::set_var("PATH", env::join_paths(paths).unwrap());
        env::set_var("FAKE_RECORD", &record);
        env::set_var("FAKE_STDOUT", "https://github.com/owner/repo/pull/7\n");
        env::set_var("FAKE_STDERR", "");
        env::remove_var("FAKE_SLEEP");
        env::remove_var("FAKE_EXIT");

        Self {
            _temp: temp,
            bin,
            record,
            previous_path,
            _guard: guard,
        }
    }

    fn temp_path(&self) -> &Path {
        self._temp.path()
    }

    fn sidecar(&self, extension: &str) -> PathBuf {
        PathBuf::from(format!("{}.{}", self.record.display(), extension))
    }

    fn argv(&self) -> Vec<String> {
        fs::read_to_string(self.sidecar("argv"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn stdin(&self) -> String {
        fs::read_to_string(self.sidecar("stdin")).unwrap_or_default()
    }

    fn environment(&self) -> Vec<String> {
        fs::read_to_string(self.sidecar("env"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn assert_program(&self, argv: &[String], name: &str) {
        let expected = self.bin.join(name);
        assert_eq!(
            argv.first().map(Path::new),
            Some(expected.as_path()),
            "expected {expected:?}, got {argv:?}"
        );
    }
}

impl Drop for FakeTools {
    fn drop(&mut self) {
        match self.previous_path.take() {
            Some(path) => env::set_var("PATH", path),
            None => env::remove_var("PATH"),
        }
        for name in [
            "FAKE_RECORD",
            "FAKE_STDOUT",
            "FAKE_STDERR",
            "FAKE_SLEEP",
            "FAKE_EXIT",
        ] {
            env::remove_var(name);
        }
    }
}

fn plan() -> OpenPrPlan {
    OpenPrPlan {
        source_root: PathBuf::from(TOP),
        source: PathBuf::from(TOP),
        top: PathBuf::from(TOP),
        remote: remote(),
        branch: "feat/thing".to_owned(),
        base: "main".to_owned(),
        commit: "0123456789abcdef".to_owned(),
        title: "A title".to_owned(),
        body: "A body\n".to_owned(),
    }
}

fn remote() -> GithubSshRemote {
    GithubSshRemote {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        url: REMOTE_URL.to_owned(),
    }
}

fn list_plan() -> IssueListPlan {
    IssueListPlan {
        remote: remote(),
        state: IssueState::Closed,
        limit: 7,
    }
}

fn get_plan() -> GetIssuePlan {
    GetIssuePlan {
        remote: remote(),
        number: 42,
    }
}

fn create_plan() -> CreateIssuePlan {
    CreateIssuePlan {
        remote: remote(),
        title: "An issue title".to_owned(),
        body: "An issue body\n".to_owned(),
    }
}

fn update_plan() -> UpdatePrPlan {
    UpdatePrPlan {
        remote: remote(),
        number: 7,
        title: Some("A new title".to_owned()),
        body: Some("A new body\n".to_owned()),
        base: Some("feat/parent".to_owned()),
    }
}

fn expected_git_argv(args: &[&str]) -> Vec<String> {
    let mut expected = vec!["--no-pager".to_owned()];
    expected.extend(GIT_SAFE_OPTS.iter().map(|option| (*option).to_owned()));
    expected.push("-C".to_owned());
    expected.push(TOP.to_owned());
    expected.extend(args.iter().map(|argument| (*argument).to_owned()));
    expected
}

#[test]
fn git_argv_is_exact_and_the_environment_is_scrubbed() {
    let tools = FakeTools::new();
    env::set_var("GIT_DIR", "/tmp/skybox-must-not-leak");
    env::set_var("GIT_CONFIG", "/tmp/skybox-must-not-leak");
    env::set_var("GIT_SSH_COMMAND", "evil");
    env::set_var("GIT_CONFIG_COUNT", "1");

    let output = git(
        Path::new(TOP),
        &["rev-parse", "--show-toplevel"],
        None,
        Duration::from_secs(5),
    )
    .unwrap();

    env::remove_var("GIT_DIR");
    env::remove_var("GIT_CONFIG");
    env::remove_var("GIT_SSH_COMMAND");
    env::remove_var("GIT_CONFIG_COUNT");

    assert!(output.success());
    assert_eq!(output.stdout.trim(), "https://github.com/owner/repo/pull/7");
    assert!(output.stderr.is_empty());
    assert_eq!(tools.stdin(), "");

    let argv = tools.argv();
    tools.assert_program(&argv, "git");
    assert_eq!(
        &argv[1..],
        expected_git_argv(&["rev-parse", "--show-toplevel"]).as_slice()
    );

    let environment = tools.environment();
    for expected in [
        "GIT_TERMINAL_PROMPT=0",
        "GIT_ASKPASS=true",
        "SSH_ASKPASS=true",
        "SSH_ASKPASS_REQUIRE=never",
    ] {
        assert!(
            environment.iter().any(|line| line == expected),
            "{expected} missing from {environment:?}"
        );
    }
    for scrubbed in [
        "GIT_DIR=",
        "GIT_CONFIG=",
        "GIT_CONFIG_COUNT=",
        "GIT_SSH_COMMAND=",
    ] {
        assert!(
            !environment.iter().any(|line| line.starts_with(scrubbed)),
            "{scrubbed} leaked into the child"
        );
    }
}

#[test]
fn reports_a_missing_git_or_gh() {
    let tools = FakeTools::new();
    let empty = tools.temp_path().join("empty");
    fs::create_dir(&empty).unwrap();
    env::set_var("PATH", &empty);

    let git_error = git(Path::new(TOP), &["status"], None, Duration::from_secs(5)).unwrap_err();
    assert!(matches!(git_error, EgressError::GitMissing));
    assert_eq!(git_error.to_string(), "git is not installed");

    let gh_error = gh(&["auth", "status"], None, Duration::from_secs(5)).unwrap_err();
    assert!(matches!(gh_error, EgressError::GhMissing));
    assert_eq!(
        gh_error.to_string(),
        "gh is not installed; install github-cli to use GitHub capabilities"
    );
}

#[test]
fn push_argv_is_exact_and_carries_no_metadata() {
    let tools = FakeTools::new();
    let plan = plan();
    let output = push(&plan).unwrap();
    assert!(output.success());

    let argv = tools.argv();
    tools.assert_program(&argv, "git");
    assert_eq!(
        &argv[1..],
        expected_git_argv(&[
            "push",
            "--no-verify",
            "--porcelain",
            "--recurse-submodules=no",
            "--no-follow-tags",
            "--signed=no",
            REMOTE_URL,
            "feat/thing:refs/heads/feat/thing",
        ])
        .as_slice()
    );
    assert!(!argv.iter().any(|argument| argument == &plan.title));
    assert!(!argv.iter().any(|argument| argument == &plan.body));
    assert_eq!(tools.stdin(), "");
}

#[test]
fn ls_remote_uses_the_plan_remote() {
    let tools = FakeTools::new();
    let output = ls_remote(&plan()).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "git");
    assert_eq!(
        &argv[1..],
        expected_git_argv(&["ls-remote", "--heads", REMOTE_URL, "refs/heads/feat/thing",])
            .as_slice()
    );
}

#[test]
fn ls_remote_default_reads_the_head_symref() {
    let tools = FakeTools::new();
    let output = ls_remote_default(Path::new(TOP), &remote()).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "git");
    assert_eq!(
        &argv[1..],
        expected_git_argv(&["ls-remote", "--symref", REMOTE_URL, "HEAD",]).as_slice()
    );
    assert_eq!(tools.stdin(), "");
}

#[test]
fn ls_remote_branch_probes_the_requested_base() {
    let tools = FakeTools::new();
    let output = ls_remote_branch(&plan(), "feat/parent").unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "git");
    assert_eq!(
        &argv[1..],
        expected_git_argv(&["ls-remote", "--heads", REMOTE_URL, "refs/heads/feat/parent",])
            .as_slice()
    );
}

#[test]
fn auth_status_is_pinned_to_github() {
    let tools = FakeTools::new();
    let output = auth_status().unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(&argv[1..], &["auth", "status", "--hostname", "github.com"]);
}

#[test]
fn pr_list_argv_is_exact() {
    let tools = FakeTools::new();
    let output = pr_list(&plan()).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "pr",
            "list",
            "--repo",
            "owner/repo",
            "--head",
            "feat/thing",
            "--base",
            "main",
            "--state",
            "open",
            "--limit",
            "1",
            "--json",
            "url",
        ]
    );
}

#[test]
fn pr_list_head_argv_is_exact() {
    let tools = FakeTools::new();
    let output = pr_list_head(&remote(), "topic/thing").unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "pr",
            "list",
            "--repo",
            "owner/repo",
            "--head",
            "topic/thing",
            "--state",
            "open",
            "--limit",
            "10",
            "--json",
            "number,headRefName,baseRefName,isCrossRepository",
        ]
    );
    assert_eq!(tools.stdin(), "");
}

#[test]
fn pr_create_puts_the_title_in_argv_and_the_body_only_on_stdin() {
    let tools = FakeTools::new();
    let mut plan = plan();
    plan.title = "A title with spaces".to_owned();
    plan.body = "First line\nSecond line\n".to_owned();
    plan.base = "feat/parent".to_owned();

    let output = pr_create(&plan).unwrap();
    assert!(output.success());

    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "pr",
            "create",
            "--repo",
            "owner/repo",
            "--head",
            "feat/thing",
            "--base",
            "feat/parent",
            "--title=A title with spaces",
            "--body-file",
            "-",
        ]
    );
    assert!(!argv.iter().any(|argument| argument == &plan.body));
    assert_eq!(tools.stdin(), plan.body);
    assert!(!tools.stdin().contains(&plan.title));
}

#[test]
fn pr_view_argv_is_exact() {
    let tools = FakeTools::new();
    let output = pr_view(&remote(), 42).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "pr",
            "view",
            "--repo",
            "owner/repo",
            "42",
            "--json",
            "number,url,state,headRefName,baseRefName,isCrossRepository",
        ]
    );
    assert_eq!(tools.stdin(), "");
}

#[test]
fn pr_edit_puts_the_title_in_argv_and_the_body_only_on_stdin() {
    let tools = FakeTools::new();
    let plan = update_plan();
    let output = pr_edit(&plan).unwrap();
    assert!(output.success());

    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "pr",
            "edit",
            "--repo",
            "owner/repo",
            "7",
            "--title=A new title",
            "--body-file",
            "-",
            "--base",
            "feat/parent",
        ]
    );
    assert!(!argv
        .iter()
        .any(|argument| argument == plan.body.as_ref().unwrap()));
    assert_eq!(tools.stdin(), "A new body\n");
}

#[test]
fn pr_edit_without_a_body_writes_no_stdin() {
    let tools = FakeTools::new();
    let mut plan = update_plan();
    plan.body = None;
    plan.base = None;
    pr_edit(&plan).unwrap();
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "pr",
            "edit",
            "--repo",
            "owner/repo",
            "7",
            "--title=A new title",
        ]
    );
    assert_eq!(tools.stdin(), "");
}

#[test]
fn pr_edit_keeps_shell_metacharacters_in_one_argv_element() {
    let tools = FakeTools::new();
    let marker = "skybox-egress-pr-edit-marker";
    let mut plan = update_plan();
    let title = format!("t $(touch {marker}) `touch {marker}`");
    plan.title = Some(title.clone());
    pr_edit(&plan).unwrap();
    let argv = tools.argv();
    assert!(
        argv.iter()
            .any(|argument| argument == &format!("--title={title}")),
        "{argv:?}"
    );
    assert!(
        !Path::new(marker).exists(),
        "a shell evaluated an agent-supplied string"
    );
}

#[test]
fn issue_list_argv_is_exact() {
    let tools = FakeTools::new();
    let output = issue_list(&list_plan()).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "issue",
            "list",
            "--repo",
            "owner/repo",
            "--state",
            "closed",
            "--limit",
            "7",
            "--json",
            "number,title,state,url,author,labels,createdAt",
        ]
    );
    assert_eq!(tools.stdin(), "");
}

#[test]
fn issue_view_argv_is_exact() {
    let tools = FakeTools::new();
    let output = issue_view(&get_plan()).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "issue",
            "view",
            "--repo",
            "owner/repo",
            "42",
            "--json",
            "number,title,state,url,author,body,labels,createdAt,updatedAt,comments",
        ]
    );
    assert!(
        !argv
            .iter()
            .any(|argument| argument == "--comments" || argument == "-c"),
        "issue view must request comments only through --json, not the conflicting --comments flag: {argv:?}"
    );
    assert_eq!(tools.stdin(), "");
}

#[test]
fn issue_create_puts_the_title_in_argv_and_the_body_only_on_stdin() {
    let tools = FakeTools::new();
    let plan = create_plan();
    let output = issue_create(&plan).unwrap();
    assert!(output.success());
    let argv = tools.argv();
    tools.assert_program(&argv, "gh");
    assert_eq!(
        &argv[1..],
        &[
            "issue",
            "create",
            "--repo",
            "owner/repo",
            "--title=An issue title",
            "--body-file",
            "-",
        ]
    );
    assert!(!argv.iter().any(|argument| argument == &plan.body));
    assert_eq!(tools.stdin(), plan.body);
}

#[test]
fn gh_environment_disables_prompts_updates_pager_and_colour() {
    let tools = FakeTools::new();
    gh(&["auth", "status"], None, Duration::from_secs(5)).unwrap();
    let environment = tools.environment();
    for expected in [
        "GH_HOST=github.com",
        "GH_PROMPT_DISABLED=1",
        "GH_NO_UPDATE_NOTIFIER=1",
        "GH_PAGER=cat",
        "NO_COLOR=1",
        "CLICOLOR=0",
        "GIT_TERMINAL_PROMPT=0",
    ] {
        assert!(
            environment.iter().any(|line| line == expected),
            "{expected} missing from {environment:?}"
        );
    }
}

#[test]
fn agent_strings_reach_argv_verbatim_and_never_a_shell() {
    let tools = FakeTools::new();
    let marker = "skybox-egress-shell-injection-marker";
    let mut plan = plan();
    plan.branch = format!("feat/a b;touch {marker}");
    plan.title = format!("t $(touch {marker}) \"quoted\"");
    plan.body = format!("b `touch {marker}`\n");

    push(&plan).unwrap();
    let push_argv = tools.argv();
    let refspec = format!("{}:refs/heads/{}", plan.branch, plan.branch);
    assert!(
        push_argv.iter().any(|argument| argument == &refspec),
        "{push_argv:?}"
    );

    pr_create(&plan).unwrap();
    let create_argv = tools.argv();
    assert!(
        create_argv
            .iter()
            .any(|argument| argument == &format!("--title={}", plan.title)),
        "{create_argv:?}"
    );
    assert_eq!(tools.stdin(), plan.body);
    assert!(
        !Path::new(marker).exists(),
        "a shell evaluated an agent-supplied string"
    );
}

#[test]
fn timeout_kills_the_child() {
    let tools = FakeTools::new();
    env::set_var("FAKE_SLEEP", "5");

    let started = Instant::now();
    let error = git(Path::new(TOP), &["fetch"], None, Duration::from_millis(150)).unwrap_err();
    let elapsed = started.elapsed();

    env::remove_var("FAKE_SLEEP");

    assert_eq!(error.to_string(), "git fetch timed out");
    match error {
        EgressError::Timeout { program, argument } => {
            assert_eq!(program, "git");
            assert_eq!(argument.as_deref(), Some("fetch"));
        }
        other => panic!("unexpected error: {other}"),
    }
    assert!(
        elapsed < Duration::from_secs(4),
        "the child was not killed: {elapsed:?}"
    );
    // The fake recorded its argv before it slept, so the run really started.
    tools.assert_program(&tools.argv(), "git");
}

#[test]
fn gh_timeout_has_the_python_message() {
    let tools = FakeTools::new();
    env::set_var("FAKE_SLEEP", "5");
    let error = gh(&["pr", "list"], None, Duration::from_millis(150)).unwrap_err();
    env::remove_var("FAKE_SLEEP");
    assert_eq!(error.to_string(), "gh timed out");
    assert!(matches!(
        error,
        EgressError::Timeout {
            program: "gh",
            argument: None
        }
    ));
    tools.assert_program(&tools.argv(), "gh");
}
