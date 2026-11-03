//! Pure policy decisions for the capability bridge.
//!
//! No process spawning, no sockets, no clock and no environment here: the
//! bridge reads the mount table, asks git for state, and passes both in. That
//! keeps every refusal unit-testable without a sandbox.
//!
//! See `docs/architecture.md` and D7/D9.

#![forbid(unsafe_code)]
