# Spec Delta

## ADDED Requirements

### Requirement: Concise image build and pull progress

Both default and verbose modes SHALL print one concise status line per step with its label, tag or reference, and elapsed time (green `✔` success or red `✖` failure); the default mode SHALL use a live spinner on an interactive terminal. On failure it SHALL replay the full captured Podman output before the existing failure diagnostic while preserving exit codes and the no-state-change guarantee.

#### Scenario: Quiet cached build and pull success
- **WHEN** `skybox` prepares a local base profile/image or pulls a prebuilt image in the default mode
- **THEN** full Podman output (for example `STEP`, `Using cache`, `Successfully tagged`, or pull progress lines) is not printed on success, and each build or pull produces one concise `✔` result line with label, tag or reference, and elapsed time.

#### Scenario: Failure renders concise line and replays captured output
- **WHEN** `podman build` or `podman pull` fails in the default mode
- **THEN** a red `✖` result line with the failed label and elapsed time is printed first, the full captured stdout/stderr from Podman is printed before the existing `skybox: image build failed ...` or `image pull failed ...` diagnostic, the same non-zero exit code is returned, and no session or project state is created or changed.

### Requirement: Image preparation verbosity and terminal fallback

Plain `skybox` SHALL accept `--verbose`/`-v`, and truthy non-empty `SKYBOX_VERBOSE` (`1`/`true`/`yes`/`on`) SHALL enable the same mode for any command preparing an image, including `skybox opencode`; verbose mode SHALL stream full Podman output live. Verbose flags after positionals SHALL remain rejected and never forwarded to OpenCode. Non-terminal stderr, non-empty `NO_COLOR`, and `TERM=dumb` MUST disable ANSI color, spinner animation, and carriage-return overwrites.

#### Scenario: Verbose switch streams full output and keeps concise results
- **WHEN** the user runs `skybox --verbose` (or `-v`) or sets a truthy `SKYBOX_VERBOSE` for `skybox` or `skybox opencode ...`
- **THEN** Podman build/pull output is streamed live, each success or failure still produces the concise `✔`/`✖` result line with elapsed time, a failure follows it with the existing diagnostic without captured replay, while a trailing `--verbose` after a positional or OpenCode flag is rejected rather than forwarded.

#### Scenario: Plain image preparation fallback
- **WHEN** `skybox` prepares an image with non-terminal stderr, non-empty `NO_COLOR`, or `TERM=dumb`
- **THEN** status output contains no ANSI escapes, no spinner animation, and no carriage returns, and still prints one plain `✔`/`✖` line per step (or the full verbose output when enabled).

