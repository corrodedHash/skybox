//! Opening the human-owned provenance state directory from CLI commands.

use std::io;

use skybox_state::State;

use crate::output;
use crate::paths::Paths;

/// Open the state directory if it exists; a missing directory is `Ok(None)`.
///
/// Listing is read-only and must not create the state tree as a side effect.
pub(crate) fn open_optional(paths: &Paths) -> Result<Option<State>, i32> {
    let state_dir = paths.provenance_root();
    match State::open(&state_dir) {
        Ok(state) => Ok(Some(state)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            output::error!(
                "could not open the state directory {}: {error}",
                state_dir.display()
            );
            Err(1)
        }
    }
}

/// Open or create the state directory for a write/removal operation.
pub(crate) fn open_or_create(paths: &Paths) -> Result<State, i32> {
    let state_dir = paths.provenance_root();
    match State::open_or_create(&state_dir) {
        Ok(state) => Ok(state),
        Err(error) => {
            output::error!(
                "could not open the state directory {}: {error}",
                state_dir.display()
            );
            Err(1)
        }
    }
}
