# Spec Delta

## Purpose

Define how agents can inspect the effective sandbox image definition and record
session-scoped Containerfile suggestions without host write authority.

## ADDED Requirements

### Requirement: Read-only Containerfile visibility for agents

The launcher SHALL provide each session container with a trusted read-only snapshot of its effective image definition through a descriptor and the read-only MCP resource `skybox://containerfile`. The snapshot SHALL include the image name, reference, build context, top-level Containerfile, and any extended base-profile Containerfile, and SHALL report prebuilt images as having no local Containerfile. It MUST require no bridge or credential and add no host mount.

#### Scenario: Local image with base profile
- **WHEN** a session uses a built-in or user Containerfile that extends a base profile
- **THEN** reading `skybox://containerfile` returns the image name, reference, context, top-level Containerfile content, and base-profile Containerfile content, marking the top-level definition as the editable target and requiring no bridge or credential.

#### Scenario: Standalone user Containerfile
- **WHEN** a session uses a user Containerfile with no base-profile directive
- **THEN** the resource returns only that top-level Containerfile and its context.

#### Scenario: Prebuilt image
- **WHEN** the session uses a prebuilt image reference
- **THEN** the resource reports the prebuilt reference and that no local Containerfile exists, rather than inventing content.

#### Scenario: Snapshot refreshes with the session container
- **WHEN** the Containerfile changes, the image is rebuilt with a new identity, and the session container is recreated
- **THEN** the new container's descriptor and `skybox://containerfile` resource reflect the updated Containerfile content.

### Requirement: Session-scoped Containerfile suggestions

`skybox-mcp` SHALL expose a local `suggest_containerfile` tool that records a complete proposed top-level Containerfile, a short summary, and the snapshot digest of the definition the agent saw in the session's data directory. It SHALL require no bridge or credential, MUST NOT modify host image configuration, and MUST reject empty, oversized, or malformed input without replacing an existing pending suggestion.

#### Scenario: Suggestion recorded without host changes
- **WHEN** an agent calls `suggest_containerfile` with a proposed Containerfile and summary
- **THEN** the proposal is stored under the session's data directory with the target image identity and snapshot digest, host image configuration is unchanged, and the result tells the agent that human approval is required.

#### Scenario: Local tool works without a bridge
- **WHEN** the session has no `skybox --bridge` bridge running
- **THEN** `suggest_containerfile` still records the suggestion without contacting a bridge or network service.

#### Scenario: One-off container outside a known session
- **WHEN** a one-off container has no session suggestion target
- **THEN** `suggest_containerfile` returns a clear tool error and writes nothing.

#### Scenario: Invalid suggestion leaves prior state intact
- **WHEN** an agent submits an empty Containerfile, an oversized proposal, or malformed suggestion data
- **THEN** the tool rejects it and any existing pending suggestion remains unchanged.

### Requirement: Human approval applies Containerfile suggestions safely

Only a human-run host command SHALL apply a suggestion. Approval SHALL revalidate the target session, effective image, and snapshot digest, SHALL write atomically, and MUST NOT build or start containers or change project configuration. A user Containerfile SHALL be updated in place; a built-in or prebuilt suggestion SHALL materialize a new user image and set that session's image override; base profiles and package-installed files MUST NOT be modified.

#### Scenario: User Containerfile approved in place
- **WHEN** the target is a user Containerfile unchanged since the snapshot and the human approves the suggestion
- **THEN** the host atomically replaces that Containerfile with the proposed content, clears the pending suggestion, leaves the project tree and config unchanged, and the next launch rebuilds the image and recreates the container if needed.

#### Scenario: Built-in suggestion materializes a user image
- **WHEN** the target is a built-in image and the human approves without `--as`
- **THEN** skybox creates `$XDG_CONFIG_HOME/skybox/images/<name>-custom/Containerfile` with the proposed content, records that new image as the session's image override, clears the suggestion, and leaves package-installed definitions untouched.

#### Scenario: Explicit name for a materialized image
- **WHEN** the human approves a built-in or prebuilt suggestion with `--as <new-name>`
- **THEN** skybox uses that validated, non-reserved, unused user image name; an invalid, reserved, duplicate, or already existing name is refused without changes.

#### Scenario: Stale suggestion refused
- **WHEN** the session's effective image, reference, or source definition changed after the suggestion was recorded
- **THEN** approval refuses non-zero without changing any image file, config, record, or suggestion.

#### Scenario: Base profile remains read-only
- **WHEN** a suggestion is shown for an image that extends a base profile
- **THEN** only the top-level Containerfile is replaceable, and base-profile Containerfiles are never written by approval.

#### Scenario: Invalid proposed definition refused
- **WHEN** the proposed Containerfile has an unknown or malformed base-profile directive or otherwise fails image validation
- **THEN** approval refuses non-zero before changing any file, config, or record.

#### Scenario: Reject discards only the suggestion
- **WHEN** the human rejects a pending suggestion
- **THEN** the pending suggestion is removed without changing image files, configuration, session records, or containers.
