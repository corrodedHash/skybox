//! Listing and removal of recorded provenance and grants.

use std::io;

use rustix::fd::{AsFd, OwnedFd};
use serde_json::Value;

use crate::record::{branch_key, valid_branch, valid_name, AllowRecord, PrRecord, PushRecord};
use crate::store::{corrupt_state, list_names, open_child_dir, read_file, remove_file};
use crate::State;

fn number_from_stem(stem: &str) -> Option<u64> {
    stem.parse::<u64>().ok().filter(|number| *number > 0)
}

impl State {
    /// Open (and optionally create) the `<kind>/<owner>/<repo>` directory.
    ///
    /// This is the only walk from the state root through record directories;
    /// record logic lives in `lib.rs` and this module instead of keeping raw
    /// directory handles in callers.
    pub(crate) fn kind_dir(
        &self,
        kind: &str,
        owner: &str,
        repo: &str,
        create: bool,
    ) -> io::Result<OwnedFd> {
        let kind_dir = open_child_dir(self.root.as_fd(), kind, create)?;
        let owner_dir = open_child_dir(kind_dir.as_fd(), owner, create)?;
        open_child_dir(owner_dir.as_fd(), repo, create)
    }

    /// Walk every record of one kind, optionally filtered to one repository.
    ///
    /// Non-`.json` entries (temporary and lock files) are ignored. Corruption
    /// is an error rather than an empty result: the CLI must not silently
    /// pretend a broken state tree has no records.
    fn list_kind<T>(
        &self,
        kind: &str,
        label: &str,
        remote: Option<(&str, &str)>,
        parse: impl Fn(&str, &str, &str, &Value) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        let kind_dir = match open_child_dir(self.root.as_fd(), kind, false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut records = Vec::new();
        for owner in list_names(kind_dir.as_fd())? {
            if !valid_name(&owner) {
                return Err(corrupt_state(&format!("invalid {label} owner directory")));
            }
            if let Some((wanted, _)) = remote {
                if owner != wanted {
                    continue;
                }
            }
            let owner_dir = open_child_dir(kind_dir.as_fd(), &owner, false)?;
            for repo in list_names(owner_dir.as_fd())? {
                if !valid_name(&repo) {
                    return Err(corrupt_state(&format!(
                        "invalid {label} repository directory"
                    )));
                }
                if let Some((_, wanted)) = remote {
                    if repo != wanted {
                        continue;
                    }
                }
                let repo_dir = open_child_dir(owner_dir.as_fd(), &repo, false)?;
                for name in list_names(repo_dir.as_fd())? {
                    let Some(stem) = name.strip_suffix(".json") else {
                        continue;
                    };
                    let bytes = read_file(repo_dir.as_fd(), &name)?
                        .ok_or_else(|| corrupt_state(&format!("{label} record vanished")))?;
                    let value: Value = serde_json::from_slice(&bytes)
                        .map_err(|_| corrupt_state(&format!("{label} record is corrupt")))?;
                    records.push(parse(&owner, &repo, stem, &value)?);
                }
            }
        }
        Ok(records)
    }

    fn remove_record(&self, kind: &str, owner: &str, repo: &str, name: &str) -> io::Result<bool> {
        if !valid_name(owner) || !valid_name(repo) {
            return Ok(false);
        }
        let dir = match self.kind_dir(kind, owner, repo, false) {
            Ok(dir) => dir,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        remove_file(dir.as_fd(), name)
    }

    /// Every bridge-pushed branch record, optionally filtered to one repository.
    pub fn list_push(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<PushRecord>> {
        let mut records = self.list_kind("push", "push", remote, |owner, repo, stem, value| {
            let branch = value
                .get("branch")
                .and_then(Value::as_str)
                .filter(|branch| valid_branch(branch))
                .ok_or_else(|| corrupt_state("push record is corrupt"))?;
            if branch_key(branch) != stem {
                return Err(corrupt_state("push record does not match its file name"));
            }
            PushRecord::from_json(value, owner, repo, branch)
                .ok_or_else(|| corrupt_state("push record is corrupt"))
        })?;
        records.sort_by(|left, right| {
            (&left.owner, &left.repo, &left.branch).cmp(&(&right.owner, &right.repo, &right.branch))
        });
        Ok(records)
    }

    pub fn remove_push(&self, owner: &str, repo: &str, branch: &str) -> io::Result<bool> {
        if !valid_branch(branch) {
            return Ok(false);
        }
        self.remove_record("push", owner, repo, &format!("{}.json", branch_key(branch)))
    }

    /// Every pull request the bridge opened or found, optionally filtered to
    /// one repository.
    pub fn list_pr(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<PrRecord>> {
        let mut records =
            self.list_kind("pr", "pull-request", remote, |owner, repo, stem, value| {
                let number = number_from_stem(stem)
                    .ok_or_else(|| corrupt_state("invalid pull-request record name"))?;
                PrRecord::from_json(value, owner, repo, number)
                    .ok_or_else(|| corrupt_state("pull-request record is corrupt"))
            })?;
        records.sort_by(|left, right| {
            (&left.owner, &left.repo, left.number).cmp(&(&right.owner, &right.repo, right.number))
        });
        Ok(records)
    }

    pub fn remove_pr(&self, owner: &str, repo: &str, number: u64) -> io::Result<bool> {
        if number == 0 {
            return Ok(false);
        }
        self.remove_record("pr", owner, repo, &format!("{number}.json"))
    }

    /// Every explicit grant, optionally filtered to one repository.
    pub fn list_allow(&self, remote: Option<(&str, &str)>) -> io::Result<Vec<AllowRecord>> {
        let mut records =
            self.list_kind("allow", "grant", remote, |owner, repo, stem, value| {
                let number = number_from_stem(stem)
                    .ok_or_else(|| corrupt_state("invalid grant record name"))?;
                AllowRecord::from_json(value, owner, repo, number)
                    .ok_or_else(|| corrupt_state("grant record is corrupt"))
            })?;
        records.sort_by(|left, right| {
            (&left.owner, &left.repo, left.number).cmp(&(&right.owner, &right.repo, right.number))
        });
        Ok(records)
    }

    pub fn remove_allow(&self, owner: &str, repo: &str, number: u64) -> io::Result<bool> {
        if number == 0 {
            return Ok(false);
        }
        self.remove_record("allow", owner, repo, &format!("{number}.json"))
    }
}
