//! Argument parsing shared by `skybox allow-pr` and `skybox provenance`.

use std::ffi::{OsStr, OsString};

use skybox_types::limits::MAX_ISSUE_NUMBER;

use crate::output;

use super::print_usage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    List,
    Remove,
}

pub(crate) struct ParsedArgs {
    pub(crate) mode: Option<Mode>,
    pub(crate) positionals: Vec<OsString>,
}

/// Consume `--help`/`--list`/`--remove` and collect positional arguments.
///
/// Returns `Ok(None)` after printing usage. Conflicting modes, unknown flags,
/// and mode conflicts exit with code 2.
pub(crate) fn parse_mode(command: &str, args: &[OsString]) -> Result<Option<ParsedArgs>, i32> {
    let mut mode = None;
    let mut positionals = Vec::new();
    for arg in args {
        match arg.to_str() {
            Some("--help") | Some("-h") => {
                print_usage();
                return Ok(None);
            }
            Some("--list") => set_mode(command, &mut mode, Mode::List)?,
            Some("--remove") => set_mode(command, &mut mode, Mode::Remove)?,
            Some(text) if text.starts_with('-') => {
                output::error!("unrecognized argument for `skybox {command}`: {text}");
                return Err(2);
            }
            _ => positionals.push(arg.clone()),
        }
    }
    Ok(Some(ParsedArgs { mode, positionals }))
}

fn set_mode(command: &str, mode: &mut Option<Mode>, next: Mode) -> Result<(), i32> {
    if mode.is_some() {
        output::error!("`skybox {command}` takes one of --list or --remove");
        return Err(2);
    }
    *mode = Some(next);
    Ok(())
}

pub(crate) fn parse_number(command: &str, arg: &OsStr) -> Result<u64, i32> {
    let Some(text) = arg.to_str() else {
        output::error!("`skybox {command}` expects a pull-request number");
        return Err(2);
    };
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        output::error!("`skybox {command}` expects a pull-request number");
        return Err(2);
    }
    match text.parse::<u64>() {
        Ok(number) if (1..=MAX_ISSUE_NUMBER).contains(&number) => Ok(number),
        _ => {
            output::error!("pull-request number must be between 1 and {MAX_ISSUE_NUMBER}");
            Err(2)
        }
    }
}
