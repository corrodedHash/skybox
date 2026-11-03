//! The only crate that names a remote destination or builds a command line
//! that can leave the machine.
//!
//! `skybox-bridge` is the only binary allowed to depend on this crate. There
//! is no HTTP client here: `git` and `gh` own the network and the credentials,
//! and this crate only decides the argv and the child environment.
//!
//! See `docs/architecture.md` and D9.

#![forbid(unsafe_code)]
