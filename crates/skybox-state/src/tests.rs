use super::*;
use crate::record::branch_key;
use serde_json::json;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;

fn state() -> (tempfile::TempDir, State) {
    let temp = tempfile::tempdir().unwrap();
    let state = State::open_or_create(&temp.path().join("state")).unwrap();
    (temp, state)
}

#[test]
fn push_records_round_trip_per_branch() {
    let (_temp, state) = state();
    let record = PushRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        branch: "feat/thing".to_owned(),
        sha: "a".repeat(40),
    };
    state.write_push(&record).unwrap();
    assert_eq!(state.read_push("owner", "repo", "feat/thing"), Some(record));
    assert_eq!(state.read_push("owner", "repo", "feat/other"), None);
    assert_eq!(state.read_push("owner", "other", "feat/thing"), None);
}

#[test]
fn pr_and_allow_records_are_separate() {
    let (_temp, state) = state();
    let pr = PrRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        number: 12,
        head: "feat/x".to_owned(),
    };
    state.write_pr(&pr).unwrap();
    assert_eq!(state.read_pr("owner", "repo", 12), Some(pr));
    assert!(!state.is_allowed("owner", "repo", 12));

    let allow = AllowRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        number: 12,
    };
    state.write_allow(&allow).unwrap();
    assert!(state.is_allowed("owner", "repo", 12));
    assert_eq!(
        state.list_allow(Some(("owner", "repo"))).unwrap(),
        vec![allow.clone()]
    );
    assert!(state.remove_allow("owner", "repo", 12).unwrap());
    assert!(!state.is_allowed("owner", "repo", 12));
    assert!(!state.remove_allow("owner", "repo", 12).unwrap());
}

#[test]
fn list_allow_is_sorted_and_can_filter_by_repository() {
    let (_temp, state) = state();
    for (owner, repo, number) in [
        ("b", "repo", 2),
        ("a", "repo", 3),
        ("a", "repo", 1),
        ("a", "other", 9),
    ] {
        state
            .write_allow(&AllowRecord {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
            })
            .unwrap();
    }
    let all = state.list_allow(None).unwrap();
    let keys: Vec<_> = all
        .iter()
        .map(|record| (record.owner.as_str(), record.repo.as_str(), record.number))
        .collect();
    assert_eq!(
        keys,
        [
            ("a", "other", 9),
            ("a", "repo", 1),
            ("a", "repo", 3),
            ("b", "repo", 2)
        ]
    );
    let filtered = state.list_allow(Some(("a", "repo"))).unwrap();
    assert_eq!(filtered.len(), 2);
}

#[test]
fn record_keys_cannot_escape_the_state_directory() {
    let (_temp, state) = state();
    assert!(state.read_push("..", "repo", "feat/x").is_none());
    assert!(state.read_push("owner", "../repo", "feat/x").is_none());
    assert!(state.read_pr("owner", "repo", 0).is_none());
    assert!(!state.is_allowed("owner", "repo", 0));
    assert!(state
        .write_allow(&AllowRecord {
            owner: "-owner".to_owned(),
            repo: "repo".to_owned(),
            number: 1,
        })
        .is_err());
}

#[test]
fn state_directories_and_files_are_private() {
    let (_temp, state) = state();
    let record = PrRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        number: 1,
        head: "feat/x".to_owned(),
    };
    state.write_pr(&record).unwrap();
    let root_metadata = fs::metadata(state.path()).unwrap();
    assert_eq!(root_metadata.mode() & 0o777, 0o700);
    let pr_dir = state.path().join("pr/owner/repo");
    assert_eq!(fs::metadata(&pr_dir).unwrap().mode() & 0o777, 0o700);
    let file = pr_dir.join("1.json");
    assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn existing_state_permissions_are_tightened() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("state");
    let repo = root.join("pr/owner/repo");
    fs::create_dir_all(&repo).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&repo, fs::Permissions::from_mode(0o755)).unwrap();
    let state = State::open(&root).unwrap();
    let record = PrRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        number: 1,
        head: "feat/x".to_owned(),
    };
    state.write_pr(&record).unwrap();
    assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&repo).unwrap().mode() & 0o777, 0o700);
}

#[test]
fn open_rejects_a_missing_or_symlinked_state_directory() {
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        State::open(&temp.path().join("missing"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotFound
    );
    let target = temp.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(State::open(&link).is_err());
}

#[test]
fn read_and_list_refuse_corrupt_or_symlinked_records() {
    let (_temp, state) = state();
    let record = AllowRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        number: 7,
    };
    state.write_allow(&record).unwrap();
    let file = state.path().join("allow/owner/repo/7.json");

    fs::write(&file, b"{not json").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_allow(None).is_err());

    fs::write(
        &file,
        serde_json::to_vec(&json!({
            "owner": "other",
            "repo": "repo",
            "number": 7,
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_allow(None).is_err());

    fs::remove_file(&file).unwrap();
    let target = state.path().join("elsewhere.json");
    fs::write(
        &target,
        serde_json::to_vec(&json!({
            "owner": "owner",
            "repo": "repo",
            "number": 7,
        }))
        .unwrap(),
    )
    .unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    assert!(state.list_allow(None).is_err());
    assert!(!state.is_allowed("owner", "repo", 7));
}

fn write_push(state: &State, owner: &str, repo: &str, branch: &str, sha: &str) {
    state
        .write_push(&PushRecord {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch: branch.to_owned(),
            sha: sha.to_owned(),
        })
        .unwrap();
}

fn write_pr(state: &State, owner: &str, repo: &str, number: u64, head: &str) {
    state
        .write_pr(&PrRecord {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
            head: head.to_owned(),
        })
        .unwrap();
}

#[test]
fn list_pr_is_sorted_and_can_filter_by_repository() {
    let (_temp, state) = state();
    for (owner, repo, number) in [
        ("b", "repo", 2),
        ("a", "repo", 3),
        ("a", "repo", 1),
        ("a", "other", 9),
    ] {
        write_pr(&state, owner, repo, number, "feat/x");
    }
    let all = state.list_pr(None).unwrap();
    let keys: Vec<_> = all
        .iter()
        .map(|record| (record.owner.as_str(), record.repo.as_str(), record.number))
        .collect();
    assert_eq!(
        keys,
        [
            ("a", "other", 9),
            ("a", "repo", 1),
            ("a", "repo", 3),
            ("b", "repo", 2)
        ]
    );
    let filtered = state.list_pr(Some(("a", "repo"))).unwrap();
    assert_eq!(filtered.len(), 2);
    assert!(state.list_pr(Some(("missing", "repo"))).unwrap().is_empty());
}

#[test]
fn list_push_is_sorted_and_can_filter_by_repository() {
    let (_temp, state) = state();
    let sha = "a".repeat(40);
    for (owner, repo, branch) in [
        ("b", "repo", "feat/z"),
        ("a", "repo", "feat/b"),
        ("a", "repo", "feat/a"),
        ("a", "other", "feat/c"),
    ] {
        write_push(&state, owner, repo, branch, &sha);
    }
    let all = state.list_push(None).unwrap();
    let keys: Vec<_> = all
        .iter()
        .map(|record| {
            (
                record.owner.as_str(),
                record.repo.as_str(),
                record.branch.as_str(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("a", "other", "feat/c"),
            ("a", "repo", "feat/a"),
            ("a", "repo", "feat/b"),
            ("b", "repo", "feat/z")
        ]
    );
    let filtered = state.list_push(Some(("a", "repo"))).unwrap();
    assert_eq!(filtered.len(), 2);
    assert!(state
        .list_push(Some(("missing", "repo")))
        .unwrap()
        .is_empty());
}

#[test]
fn pr_push_and_allow_listings_are_separate() {
    let (_temp, state) = state();
    write_pr(&state, "owner", "repo", 4, "feat/pr");
    write_push(&state, "owner", "repo", "feat/push", &"b".repeat(40));
    state
        .write_allow(&AllowRecord {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
            number: 4,
        })
        .unwrap();

    assert_eq!(state.list_pr(None).unwrap().len(), 1);
    assert_eq!(state.list_push(None).unwrap().len(), 1);
    assert_eq!(state.list_allow(None).unwrap().len(), 1);
    assert!(state.remove_pr("owner", "repo", 4).unwrap());
    assert_eq!(state.list_pr(None).unwrap().len(), 0);
    assert_eq!(state.list_push(None).unwrap().len(), 1);
    assert_eq!(state.list_allow(None).unwrap().len(), 1);
    assert!(state.remove_push("owner", "repo", "feat/push").unwrap());
    assert_eq!(state.list_push(None).unwrap().len(), 0);
    assert_eq!(state.list_allow(None).unwrap().len(), 1);
}

#[test]
fn remove_pr_and_push_report_absence() {
    let (_temp, state) = state();
    assert!(!state.remove_pr("owner", "repo", 1).unwrap());
    assert!(!state.remove_push("owner", "repo", "feat/x").unwrap());

    write_pr(&state, "owner", "repo", 1, "feat/x");
    write_push(&state, "owner", "repo", "feat/x", &"c".repeat(40));
    assert!(state.remove_pr("owner", "repo", 1).unwrap());
    assert!(!state.remove_pr("owner", "repo", 1).unwrap());
    assert!(state.remove_push("owner", "repo", "feat/x").unwrap());
    assert!(!state.remove_push("owner", "repo", "feat/x").unwrap());
    assert!(state.read_pr("owner", "repo", 1).is_none());
    assert!(state.read_push("owner", "repo", "feat/x").is_none());

    assert!(!state.remove_pr("..", "repo", 1).unwrap());
    assert!(!state.remove_pr("owner", "repo", 0).unwrap());
    assert!(!state.remove_push("owner", "../repo", "feat/x").unwrap());
}

#[test]
fn listings_skip_non_json_temp_and_lock_files() {
    let (_temp, state) = state();
    write_pr(&state, "owner", "repo", 1, "feat/x");
    write_push(&state, "owner", "repo", "feat/x", &"d".repeat(40));
    let _lock = state.lock_push("owner", "repo", "feat/x").unwrap();

    let pr_dir = state.path().join("pr/owner/repo");
    fs::write(pr_dir.join(".1.json.tmp-1-0"), b"{not json").unwrap();
    fs::set_permissions(
        pr_dir.join(".1.json.tmp-1-0"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let push_dir = state.path().join("push/owner/repo");
    fs::write(push_dir.join("notes.txt"), b"{not json").unwrap();
    fs::set_permissions(
        push_dir.join("notes.txt"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    assert_eq!(state.list_pr(None).unwrap().len(), 1);
    assert_eq!(state.list_push(None).unwrap().len(), 1);
}

#[test]
fn listings_reject_corrupt_records() {
    let (_temp, state) = state();
    write_pr(&state, "owner", "repo", 7, "feat/x");
    let pr_file = state.path().join("pr/owner/repo/7.json");

    fs::write(&pr_file, b"{not json").unwrap();
    fs::set_permissions(&pr_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_pr(None).is_err());

    fs::write(
        &pr_file,
        serde_json::to_vec(&json!({
            "owner": "other",
            "repo": "repo",
            "number": 7,
            "head": "feat/x",
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&pr_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_pr(None).is_err());

    write_push(&state, "owner", "repo", "feat/x", &"e".repeat(40));
    let push_dir = state.path().join("push/owner/repo");
    let push_file = push_dir.join(format!("{}.json", branch_key("feat/x")));

    fs::write(&push_file, b"{not json").unwrap();
    fs::set_permissions(&push_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_push(None).is_err());

    write_push(&state, "owner", "repo", "feat/x", &"e".repeat(40));
    let wrong_key = push_dir.join(format!("{}.json", branch_key("feat/other")));
    fs::write(
        &wrong_key,
        serde_json::to_vec(&json!({
            "owner": "owner",
            "repo": "repo",
            "branch": "feat/x",
            "sha": "e".repeat(40),
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&wrong_key, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_push(None).is_err());
}

#[test]
fn branch_validation_rejects_unsafe_names() {
    assert!(valid_branch("feat/thing"));
    assert!(valid_branch("release_1.2"));
    assert!(valid_branch("fix/a-b"));
    for bad in [
        "",
        "-feat",
        "feat bad",
        "feat\tx",
        "feat\u{1b}[31mred",
        "feat/x\0",
        "feat/é",
    ] {
        assert!(!valid_branch(bad), "accepted {bad:?}");
    }

    let (_temp, state) = state();
    let bad_pr = PrRecord {
        owner: "owner".to_owned(),
        repo: "repo".to_owned(),
        number: 1,
        head: "feat\u{1b}[31mred".to_owned(),
    };
    assert!(state.write_pr(&bad_pr).is_err());

    write_pr(&state, "owner", "repo", 2, "feat/x");
    let file = state.path().join("pr/owner/repo/2.json");
    fs::write(
        &file,
        serde_json::to_vec(&json!({
            "owner": "owner",
            "repo": "repo",
            "number": 2,
            "head": "feat\u{1b}[31mred",
        }))
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(state.list_pr(None).is_err());
}
