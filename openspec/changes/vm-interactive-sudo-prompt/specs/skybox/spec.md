# Spec Delta

## ADDED Requirements

### Requirement: Interactive VM prompts pause live progress

When a VM lifecycle command hands the terminal to an interactive child process
(such as `sudo -v`), the system SHALL clear and pause any active live progress
line and MUST NOT write spinner updates or redraws until the child exits. The
prompt and typed input SHALL remain visible. Plain/non-live output MUST remain
unchanged.

#### Scenario: sudo password prompt stays visible during up and down
- **WHEN** `skybox vm up` or `skybox vm down` needs a sudo password prompt on an interactive terminal in either the default or `--verbose` view
- **THEN** the active spinner line is cleared before the prompt is shown, no spinner frame or clear sequence is written while sudo runs, the password prompt and input remain visible, and the live line resumes after sudo exits.

#### Scenario: Nested suspension resumes only once
- **WHEN** the live line is suspended more than once before resuming
- **THEN** the line stays cleared and silent until the outermost suspension ends, then resumes once.

#### Scenario: Plain output has no extra terminal sequences
- **WHEN** live progress is disabled because stdout is not a terminal, `NO_COLOR` is non-empty, or `TERM=dumb`
- **THEN** suspending and resuming around the interactive prompt emits no ANSI escapes, spinner frames, or carriage-return clear sequences.
