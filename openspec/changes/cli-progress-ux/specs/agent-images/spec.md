# Spec Delta

## ADDED Requirements

### Requirement: Concise image build and pull progress

By default the launcher SHALL capture `podman build` and `podman pull` output and print one concise status line per step with its label, tag or reference, and elapsed time, using a live spinner on an interactive terminal. On failure it SHALL replay the full captured Podman output before the existing failure diagnostic while preserving exit codes and the no-state-change guarantee.

#### Scenario: Quiet cached build and pull success
- **WHEN** `skybox` prepares a local base profile/image or pulls a prebuilt image in the default mode
- **THEN** full Podman output (for example `STEP`, `Using cache`, `Successfully tagged`, or pull progress lines) is not printed on success, and each build or pull produces one concise `✔` result line with label, tag or reference, and elapsed time.

#### Scenario: Failure replays the captured Podman output
- **WHEN** `podman build` or `podman pull` fails in the default mode
- **THEN** the full captured stdout/stderr from Podman is printed before the existing `skybox: image build failed ...` or `image pull failed ...` diagnostic, the same non-zero exit code is returned, and no session or project state is created or changed.

### Requirement: Image preparation verbosity and terminal fallback

Plain `skybox` SHALL accept `--verbose`/`-v`, and truthy non-empty `SKYBOX_VERBOSE` (`1`/`true`/`yes`/`on`) SHALL enable the same mode for any command preparing an image, including `skybox opencode`; verbose mode SHALL stream full Podman output live. Verbose flags after positionals SHALL remain rejected and never forwarded to OpenCode. Non-terminal stderr, non-empty `NO_COLOR`, and `TERM=dumb` MUST disable ANSI color, spinner animation, and carriage-return overwrites.

#### Scenario: Verbose switch streams full output
- **WHEN** the user runs `skybox --verbose` (or `-v`) or sets a truthy `SKYBOX_VERBOSE` for `skybox` or `skybox opencode ...`
- **THEN** Podman build/pull output is streamed live and still followed by the concise result line, while a trailing `--verbose` after a positional or OpenCode flag is rejected rather than forwarded.

#### Scenario: Plain image preparation fallback
- **WHEN** `skybox` prepares an image with non-terminal stderr, non-empty `NO_COLOR`, or `TERM=dumb`
- **THEN** status output contains no ANSI escapes, no spinner animation, and no carriage returns, and still prints one plain `✔`/`✖` line per step (or the full verbose output when enabled).
