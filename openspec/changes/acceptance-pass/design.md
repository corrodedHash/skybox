# Design

## Context

`commitments.md` collected unfinished acceptance checks across releases
`1.2.0-3` through `1.10.0`, plus untested mount paths and manual setup steps.
Those checks are work in flight, not a behavior specification.

## Goals / Non-Goals

**Goals:**

- Keep every open acceptance check tracked with a checkbox.
- Keep each check tied to an observable command or state.

**Non-Goals:**

- Changing product behavior or versioning the package for a docs move.
- Automating the manual policy or credential setup.

## Decisions

- Model the checklist as the `tasks.md` of one active change (`acceptance-pass`)
  with `skip_specs: true`, since no behavior requirements change.
- Preserve the original release grouping and acceptance-check wording in task
  form so progress remains comparable with git history.

## Risks / Trade-offs

- Some checks target older release lines and may already have passed outside
  this repo; they stay open until someone runs and ticks them.
