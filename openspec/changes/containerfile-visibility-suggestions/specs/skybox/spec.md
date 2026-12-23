# Spec Delta

## Purpose

Define the human host commands for reviewing, applying, or discarding pending
session-scoped Containerfile suggestions safely.

## ADDED Requirements

### Requirement: Review and approve Containerfile suggestions

`skybox` SHALL provide `skybox image suggestions` to list pending suggestions across sessions, `skybox image diff [project|id]` to show a pending proposal and target, `skybox image approve [project|id] [--as <name>]` to apply it, and `skybox image reject [project|id]` to discard it. Targets SHALL resolve like other session commands; unknown, ambiguous, or suggestion-less targets and unsupported arguments MUST refuse non-zero without changes.

#### Scenario: List pending suggestions
- **WHEN** the user runs `skybox image suggestions`
- **THEN** the command prints each session with a pending suggestion, including project, session identifier, image, and summary, or reports that none are pending.

#### Scenario: Show a pending suggestion diff
- **WHEN** the user runs `skybox image diff` in a session project or with a listed project/session identifier that has a pending suggestion
- **THEN** the command prints the target image, the source path or new user image name, the summary, and the change to the top-level Containerfile without modifying anything.

#### Scenario: Stale suggestion remains inspectable
- **WHEN** the session's effective image definition changed after a suggestion was recorded and the user runs `skybox image diff`
- **THEN** the command still prints the pending proposal and target with an explicit stale/current-mismatch warning, while `skybox image approve` refuses it non-zero without changing anything.

#### Scenario: Approve and reject commands
- **WHEN** the user runs `skybox image approve` or `skybox image reject` for a pending suggestion
- **THEN** the command applies or discards that suggestion and exits zero, reporting the result and, for a materialized image, how the session will use it.

#### Scenario: Unknown or ambiguous target refused
- **WHEN** a target matches no session, matches more than one session, has no pending suggestion, or extra arguments are supplied
- **THEN** the command refuses non-zero with a clear diagnostic and changes nothing.

#### Scenario: Approval does not run Podman
- **WHEN** the human approves a valid suggestion
- **THEN** the command updates the Containerfile or creates the new user image definition without building an image, starting a container, or requiring `podman`.
