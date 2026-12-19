# Proposal

## Why

Record the pre-OpenSpec design of opencode-skybox under the OpenSpec archive so
the historical decision records, component map, and security assessment stay
with the repository after `docs/` is retired.

## What Changes

- Preserve the 23 append-only `Dn` decision records in `decisions.md`.
- Preserve the component map, trust zones, crate graph, and egress rules in
  `design.md`.
- Preserve the 2026-12-05 security assessment in `assessment.md`.
- No behavior changes; this is documentation migration only.

## Capabilities

None — documentation migration only (`skip_specs: true`).

## Impact

- Replaces `docs/decisions.md`, `docs/architecture.md`, and
  `docs/agent-sandbox-assessment.md` with an archived baseline change folder.
- `README.md`, `AGENTS.md`, and `vm/README.md` point at the new locations.
