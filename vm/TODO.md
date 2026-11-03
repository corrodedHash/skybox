# vm rewrite — work in progress

The `feat/vm-libvirt` branch now has a real Cargo project in `vm/`: one binary,
`vm`, with `up` and `down` subcommands. The old `rust-script` bins and
`vm/lib/common.rs` are gone, and the templates moved to `vm/templates/`.

State at this commit: `cargo check` and `cargo test` pass; `vm --help`,
`vm up --help` and `vm down --help` work.

## Remaining

- [ ] Update `vm/README.md`: build with `cargo build --release`, run
      `vm up` / `vm down`, describe the `src/` + `templates/` layout, and drop
      every `rust-script` / `vm/bin` / `vm/lib` reference.
- [ ] Update the VM section of the root `README.md` (install `rust`, not
      `rust-script`; use `mise run vm:up` / `vm up`).
- [ ] Update `AGENTS.md` (`vm up`/`vm down` instead of `vm-up`/`vm-down`) and
      the VM bullets in `commitments.md`.
- [ ] Mark D9 in `docs/decisions.md` as superseded and add D10 (Cargo project,
      one binary, real dependencies, embedded templates). Refresh D8's evidence
      paths to `vm/templates/domain.xml.in`, `vm/src/up.rs`, `vm/src/down.rs`.
- [ ] Run `cargo fmt` and `cargo clippy -- -D warnings`.
- [ ] Verify on a libvirt host: `vm up --dry-run`, a real `vm up`, `ssh vm`,
      `vm down`, and `vm down --keep`; check the staged output still matches
      the old bins.
- [ ] Decide whether to keep any `vm-up`/`vm-down` compatibility wrappers or
      update every caller to `vm up` / `vm down` (the docs currently still
      mention the old names).
- [ ] Confirm `vm/Cargo.lock` is committed (binary crate) and `vm/target/` stays
      ignored.
- [ ] Delete this file once the docs and verification are done.
