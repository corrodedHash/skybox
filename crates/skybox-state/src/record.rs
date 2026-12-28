//! Record types, validation, and JSON conversion.

use std::io;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The last commit the bridge pushed for a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRecord {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    pub sha: String,
}

/// A pull request the bridge opened or found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRecord {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub head: String,
}

/// A pull request the human explicitly granted to update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowRecord {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// Whether `branch` is safe to store, display, and pass on the CLI.
///
/// This is the ASCII branch alphabet the bridge's policy allows (letters,
/// digits, `.`, `_`, `/`, `-`) with a bounded length. It rejects whitespace
/// and control characters so record listings cannot inject terminal escapes,
/// while accepting every branch the bridge can record.
///
/// A leading `-` is excluded because branch names are CLI arguments.
pub fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 4096
        && !branch.starts_with('-')
        && branch
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'/' | b'-'))
}

pub(crate) fn branch_key(branch: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(branch.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn valid_sha(sha: &str) -> bool {
    (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn validate_push(record: &PushRecord) -> io::Result<()> {
    if !valid_name(&record.owner)
        || !valid_name(&record.repo)
        || !valid_branch(&record.branch)
        || !valid_sha(&record.sha)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid push record",
        ));
    }
    Ok(())
}

pub(crate) fn validate_pr(record: &PrRecord) -> io::Result<()> {
    if !valid_name(&record.owner)
        || !valid_name(&record.repo)
        || record.number == 0
        || !valid_branch(&record.head)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pull-request record",
        ));
    }
    Ok(())
}

pub(crate) fn validate_allow(record: &AllowRecord) -> io::Result<()> {
    if !valid_name(&record.owner) || !valid_name(&record.repo) || record.number == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pull-request grant",
        ));
    }
    Ok(())
}

impl PushRecord {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "branch": self.branch,
            "sha": self.sha,
        })
    }

    pub(crate) fn from_json(value: &Value, owner: &str, repo: &str, branch: &str) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("owner")?.as_str()? != owner
            || object.get("repo")?.as_str()? != repo
            || object.get("branch")?.as_str()? != branch
        {
            return None;
        }
        let record = Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch: branch.to_owned(),
            sha: object.get("sha")?.as_str()?.to_owned(),
        };
        validate_push(&record).ok()?;
        Some(record)
    }
}

impl PrRecord {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "number": self.number,
            "head": self.head,
        })
    }

    pub(crate) fn from_json(value: &Value, owner: &str, repo: &str, number: u64) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("owner")?.as_str()? != owner
            || object.get("repo")?.as_str()? != repo
            || object.get("number")?.as_u64()? != number
        {
            return None;
        }
        let record = Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
            head: object.get("head")?.as_str()?.to_owned(),
        };
        validate_pr(&record).ok()?;
        Some(record)
    }
}

impl AllowRecord {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "repo": self.repo,
            "number": self.number,
        })
    }

    pub(crate) fn from_json(value: &Value, owner: &str, repo: &str, number: u64) -> Option<Self> {
        let object = value.as_object()?;
        if object.get("owner")?.as_str()? != owner
            || object.get("repo")?.as_str()? != repo
            || object.get("number")?.as_u64()? != number
        {
            return None;
        }
        let record = Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        };
        validate_allow(&record).ok()?;
        Some(record)
    }
}
