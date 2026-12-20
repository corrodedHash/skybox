# Spec Delta

## Purpose

Let users inspect and change skybox configuration through logical settings whose project or global scope is explicit, with validated and atomic config-file updates.

## ADDED Requirements

### Requirement: Logical configuration settings with explicit scopes

The system SHALL provide `skybox config get|set|unset [--global] <setting> [<value>]` over logical settings that declare their supported scopes. The `image` setting SHALL support project scope (`projects` entry for the current canonical project) and global scope (`default_image`); without `--global`, two-scope settings target project scope, while single-scope settings use their only scope and refuse an unsupported scope flag.

#### Scenario: Set project image

- **WHEN** the user runs `skybox config set image rust-mise` in a project directory
- **THEN** the project's canonical absolute path is mapped to `rust-mise` in `projects`, without changing `default_image` or other projects.

#### Scenario: Set global image

- **WHEN** the user runs `skybox config set --global image rust-mise`
- **THEN** `default_image` is set to `rust-mise`, without changing any project entry.

#### Scenario: Unsupported scope or unknown setting is refused

- **WHEN** the user passes `--global` for a project-only setting, omits a required project context, or names an unknown setting
- **THEN** the command exits non-zero with a clear diagnostic and does not modify the configuration file.

### Requirement: Project image lookup follows prefix selection

For the `image` setting, project-scope `get` SHALL report the image selected for the current project tree by the existing longest-prefix rule (falling back to the global default), while project-scope `unset` SHALL remove only the exact canonical-project entry so any inherited prefix rule or global default becomes effective. Global `get` SHALL report the configured default image or the built-in default when none is configured.

#### Scenario: Project get reports inherited selection

- **WHEN** a parent path has an image mapping, the current project has no exact entry, and the user runs `skybox config get image` from the project
- **THEN** the command prints the image inherited from the longest matching project prefix.

#### Scenario: Project unset reveals inherited selection

- **WHEN** a project has an exact image entry, an ancestor path also has an image mapping, and the user runs `skybox config unset image` in the project
- **THEN** only the exact project entry is removed and `skybox config get image` then reports the ancestor's image.

#### Scenario: Global image unset restores built-in default

- **WHEN** `default_image` is configured and the user runs `skybox config unset --global image`
- **THEN** the explicit default is removed and global `get` reports the built-in `default` image.

### Requirement: Config commands validate before replacing the file

The system SHALL validate the existing and complete resulting configuration with the session-launch rules before writing, preserving unrelated entries and replacing the file atomically. A refused command MUST leave the file unchanged; a missing configuration SHALL be created only on a successful update.

#### Scenario: Unknown image is refused

- **WHEN** the user runs `skybox config set image does-not-exist` and no such image is defined or built in
- **THEN** the command exits non-zero with an actionable error and the existing config file is byte-for-byte unchanged.

#### Scenario: Malformed existing config is refused

- **WHEN** the existing config file contains invalid JSON, an unknown field, or an invalid entry, and the user runs any config set or unset command
- **THEN** the command refuses without overwriting the file.

#### Scenario: Valid update preserves unrelated settings

- **WHEN** the config defines other projects, images, and a default image, and the user sets a project image
- **THEN** all unrelated projects, images, and defaults remain unchanged and only the intended setting is updated.

#### Scenario: Missing config is created

- **WHEN** no config file exists and the user successfully sets an image
- **THEN** the config directory and file are created with only the needed setting and the command succeeds.

### Requirement: Config commands do not change session runtime state

Config get/set/unset SHALL edit only the configuration file and MUST NOT create, start, stop, remove, or recreate session containers or alter session records. An existing session's stored `image` override SHALL continue to take precedence over project and global configuration.

#### Scenario: Existing session override remains effective

- **WHEN** a session has a stored image override and the user changes the project or global image default
- **THEN** the config file is updated, the session record and container are unchanged, and the session continues to use its override on the next launch.
