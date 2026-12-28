//! Single owner of the `skybox: ` stderr prefix.
//!
//! `clippy::print_stderr` is denied crate-wide in `main.rs` so every CLI module
//! writes formatted diagnostics through this helper instead of spelling the
//! prefix by hand or bypassing it. Raw captured external-command stream replay
//! in `progress.rs` is passed through verbatim and is not a CLI diagnostic.

use std::fmt;

/// Render one diagnostic with the canonical `skybox: ` prefix.
pub(crate) fn format_error(args: fmt::Arguments<'_>) -> String {
    format!("skybox: {args}")
}

/// Write one prefixed diagnostic line to stderr.
#[allow(clippy::print_stderr)]
pub(crate) fn print_error(args: fmt::Arguments<'_>) {
    eprintln!("{}", format_error(args));
}

macro_rules! error {
    ($($arg:tt)*) => {
        $crate::output::print_error(format_args!($($arg)*))
    };
}

pub(crate) use error;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_error_prefixes_exactly_once() {
        assert_eq!(
            format_error(format_args!("boom {value}", value = 7)),
            "skybox: boom 7"
        );
    }
}
