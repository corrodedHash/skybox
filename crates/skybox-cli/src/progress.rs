//! Concise terminal progress for host command steps such as image builds and
//! pulls.
//!
//! Podman output is captured in the default mode so a fully cached build prints
//! one result line instead of its full step log. Failures replay the captured
//! output before the existing diagnostic. `--verbose` (or `SKYBOX_VERBOSE`)
//! streams the underlying output live. Non-terminal stderr, `NO_COLOR`, and
//! `TERM=dumb` disable ANSI color and live spinner animation.

use std::io::{self, IsTerminal, Write};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Terminal capabilities for the status stream (stderr).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub color: bool,
    pub live: bool,
}

pub fn detect_caps<F>(stderr_tty: bool, env: F) -> Caps
where
    F: Fn(&str) -> Option<String>,
{
    let term_dumb = matches!(env("TERM").as_deref(), Some("dumb"));
    let no_color = env("NO_COLOR").is_some_and(|value| !value.is_empty());
    let allowed = stderr_tty && !term_dumb && !no_color;
    Caps {
        color: allowed,
        live: allowed,
    }
}

pub fn env_truthy<F>(env: F, name: &str) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    matches!(
        env(name)
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub color: bool,
}

impl Style {
    #[cfg(test)]
    pub const PLAIN: Style = Style { color: false };
    #[cfg(test)]
    pub const COLOR: Style = Style { color: true };

    pub fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    pub fn green(&self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn red(&self, text: &str) -> String {
        self.paint("31", text)
    }

    pub fn cyan(&self, text: &str) -> String {
        self.paint("36", text)
    }

    pub fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }
}

pub fn format_elapsed(elapsed: Duration) -> String {
    if elapsed.as_secs() < 60 {
        format!("{:.1}s", elapsed.as_secs_f64())
    } else {
        let total = elapsed.as_secs();
        format!("{}m{:02}s", total / 60, total % 60)
    }
}

/// Render a completed step line: green check on success, red cross on failure.
pub fn render_result_line(
    style: Style,
    ok: bool,
    ok_label: &str,
    fail_label: &str,
    elapsed: Duration,
) -> String {
    let timing = style.dim(&format_elapsed(elapsed));
    if ok {
        format!("{} {} {}", style.green("✔"), ok_label, timing)
    } else {
        format!("{} {} {}", style.red("✖"), style.red(fail_label), timing)
    }
}

/// Render the live (terminal-only) running status line.
pub fn render_live_line(style: Style, frame: &str, label: &str, elapsed: Duration) -> String {
    format!(
        "{} {} {}",
        style.cyan(frame),
        label,
        style.dim(&format_elapsed(elapsed))
    )
}

#[derive(Clone, Copy, Debug)]
pub struct Reporter {
    pub verbose: bool,
    pub color: bool,
    pub live: bool,
}

impl Reporter {
    /// Build a reporter from the explicit `--verbose` flag and `SKYBOX_VERBOSE`.
    pub fn from_env(verbose_flag: bool) -> Self {
        let verbose = verbose_flag || env_truthy(|name| std::env::var(name).ok(), "SKYBOX_VERBOSE");
        let caps = detect_caps(io::stderr().is_terminal(), |name| std::env::var(name).ok());
        Self {
            verbose,
            color: caps.color,
            live: caps.live,
        }
    }

    fn style(&self) -> Style {
        Style { color: self.color }
    }

    fn animated(&self) -> bool {
        self.live && !self.verbose
    }

    /// Run one podman command with concise status output.
    ///
    /// Verbosity only chooses whether Podman output is streamed live
    /// (`--verbose`/`SKYBOX_VERBOSE`) or captured; both modes render the same
    /// concise success/failure result line and share the failure diagnostic and
    /// exit-code path. Captured output is replayed only on captured failures.
    pub fn run_step(
        &self,
        mut command: Command,
        program: &str,
        running: &str,
        ok_label: &str,
        fail_label: &str,
        failure: &str,
    ) -> Result<(), i32> {
        let started = Instant::now();
        if self.verbose {
            crate::output::error!("{running}");
        }
        let spinner = if self.animated() {
            let line = render_live_line(self.style(), SPINNER[0], running, Duration::ZERO);
            write_stderr_raw(&format!(
                "\r\x1b[2K{}",
                crate::output::format_error(format_args!("{line}"))
            ));
            Some(Spinner::start(self.style(), running.to_owned()))
        } else {
            None
        };
        let outcome = if self.verbose {
            match command.status() {
                Ok(status) if status.success() => StepOutcome::Success {
                    elapsed: started.elapsed(),
                },
                Ok(status) => StepOutcome::Failure {
                    elapsed: started.elapsed(),
                    code: status.code().unwrap_or(1),
                    captured: None,
                },
                Err(error) => StepOutcome::SpawnError(error.to_string()),
            }
        } else {
            match command.output() {
                Ok(output) if output.status.success() => StepOutcome::Success {
                    elapsed: started.elapsed(),
                },
                Ok(output) => StepOutcome::Failure {
                    elapsed: started.elapsed(),
                    code: output.status.code().unwrap_or(1),
                    captured: Some(CapturedOutput {
                        stdout: output.stdout,
                        stderr: output.stderr,
                    }),
                },
                Err(error) => StepOutcome::SpawnError(error.to_string()),
            }
        };
        if let Some(spinner) = spinner {
            spinner.stop();
        }
        let stderr = io::stderr();
        let mut out = stderr.lock();
        self.finish_step(outcome, program, ok_label, fail_label, failure, &mut out)
    }

    fn finish_step<W: Write>(
        &self,
        outcome: StepOutcome,
        program: &str,
        ok_label: &str,
        fail_label: &str,
        failure: &str,
        out: &mut W,
    ) -> Result<(), i32> {
        let style = self.style();
        match outcome {
            StepOutcome::Success { elapsed } => {
                let line = render_result_line(style, true, ok_label, fail_label, elapsed);
                self.write_result_line(out, &line);
                Ok(())
            }
            StepOutcome::Failure {
                elapsed,
                code,
                captured,
            } => {
                let line = render_result_line(style, false, ok_label, fail_label, elapsed);
                self.write_result_line(out, &line);
                if let Some(captured) = captured {
                    replay_stream(out, &captured.stdout);
                    replay_stream(out, &captured.stderr);
                }
                let _ = writeln!(
                    out,
                    "{}",
                    crate::output::format_error(format_args!(
                        "{failure} (exit {code}) — project and session state were not changed"
                    ))
                );
                let _ = out.flush();
                Err(code.max(1))
            }
            StepOutcome::SpawnError(message) => {
                if self.animated() {
                    let _ = write!(out, "\r\x1b[2K");
                }
                let _ = writeln!(
                    out,
                    "{}",
                    crate::output::format_error(format_args!("could not run {program}: {message}"))
                );
                let _ = out.flush();
                Err(127)
            }
        }
    }

    fn write_result_line<W: Write>(&self, out: &mut W, line: &str) {
        let rendered = crate::output::format_error(format_args!("{line}"));
        if self.animated() {
            let _ = writeln!(out, "\r\x1b[2K{rendered}");
        } else {
            let _ = writeln!(out, "{rendered}");
        }
        let _ = out.flush();
    }
}

struct CapturedOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

enum StepOutcome {
    Success {
        elapsed: Duration,
    },
    Failure {
        elapsed: Duration,
        code: i32,
        captured: Option<CapturedOutput>,
    },
    SpawnError(String),
}

fn write_stderr_raw(text: &str) {
    let stderr = io::stderr();
    let mut out = stderr.lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Replay captured external-command output verbatim.
///
/// This is a raw subprocess stream, not a `skybox` diagnostic, so it carries no
/// `skybox: ` prefix and intentionally bypasses `output::format_error`.
fn replay_stream<W: Write>(out: &mut W, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let _ = out.write_all(bytes);
    if !bytes.ends_with(b"\n") {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
}

struct Spinner {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Spinner {
    fn start(style: Style, label: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let join = thread::spawn(move || {
            let started = Instant::now();
            let mut frame = 0usize;
            while !stop_thread.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(80));
                if stop_thread.load(Ordering::Relaxed) {
                    break;
                }
                frame = frame.wrapping_add(1);
                let line = render_live_line(
                    style,
                    SPINNER[frame % SPINNER.len()],
                    &label,
                    started.elapsed(),
                );
                write_stderr_raw(&format!(
                    "\r\x1b[2K{}",
                    crate::output::format_error(format_args!("{line}"))
                ));
            }
        });
        Self {
            stop,
            join: Some(join),
        }
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |name| {
            owned
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn color_and_live_are_gated_by_tty_no_color_and_dumb_term() {
        assert_eq!(
            detect_caps(true, env(&[("TERM", "xterm-256color")])),
            Caps {
                color: true,
                live: true
            }
        );
        assert_eq!(
            detect_caps(false, env(&[("TERM", "xterm-256color")])),
            Caps {
                color: false,
                live: false
            }
        );
        assert_eq!(
            detect_caps(true, env(&[("TERM", "xterm"), ("NO_COLOR", "1")])),
            Caps {
                color: false,
                live: false
            }
        );
        assert_eq!(
            detect_caps(true, env(&[("TERM", "dumb")])),
            Caps {
                color: false,
                live: false
            }
        );
    }

    #[test]
    fn result_lines_are_plain_without_color_and_include_failure_mark() {
        let elapsed = Duration::from_millis(400);
        let ok = render_result_line(
            Style::PLAIN,
            true,
            "built image `default` (tag)",
            "build failed for image `default` (tag)",
            elapsed,
        );
        assert_eq!(ok, "✔ built image `default` (tag) 0.4s");
        assert!(!ok.contains('\x1b'));

        let failed = render_result_line(
            Style::PLAIN,
            false,
            "built image `default` (tag)",
            "build failed for image `default` (tag)",
            elapsed,
        );
        assert_eq!(failed, "✖ build failed for image `default` (tag) 0.4s");
        assert!(!failed.contains('\x1b'));

        let colored = render_result_line(Style::COLOR, false, "built", "build failed", elapsed);
        assert!(colored.contains("\x1b[31m✖\x1b[0m"), "{colored:?}");
        assert!(colored.contains("build failed"), "{colored:?}");
    }

    #[test]
    fn live_lines_and_elapsed_are_compact() {
        let line = render_live_line(
            Style::PLAIN,
            "*",
            "building image `default` (tag)",
            Duration::from_millis(1500),
        );
        assert_eq!(line, "* building image `default` (tag) 1.5s");
        assert!(!line.contains('\x1b'));

        assert_eq!(format_elapsed(Duration::from_millis(0)), "0.0s");
        assert_eq!(format_elapsed(Duration::from_secs(62)), "1m02s");
    }

    #[test]
    fn verbose_env_parsing_accepts_truthy_values() {
        for value in ["1", "true", "TRUE", "yes", "on"] {
            assert!(env_truthy(
                env(&[("SKYBOX_VERBOSE", value)]),
                "SKYBOX_VERBOSE"
            ));
        }
        for value in ["0", "false", "", "no"] {
            assert!(!env_truthy(
                env(&[("SKYBOX_VERBOSE", value)]),
                "SKYBOX_VERBOSE"
            ));
        }
        assert!(!env_truthy(env(&[]), "SKYBOX_VERBOSE"));
    }

    fn reporter(verbose: bool, color: bool, live: bool) -> Reporter {
        Reporter {
            verbose,
            color,
            live,
        }
    }

    const OK_LABEL: &str = "built image `default` (tag)";
    const FAIL_LABEL: &str = "build failed for image `default` (tag)";
    const FAILURE: &str = "image build failed for image `default`";

    #[test]
    fn verbose_success_and_failure_render_concise_result_lines() {
        let verbose = reporter(true, false, true);
        let mut out = Vec::new();
        let result = verbose.finish_step(
            StepOutcome::Success {
                elapsed: Duration::from_millis(400),
            },
            "podman build",
            OK_LABEL,
            FAIL_LABEL,
            FAILURE,
            &mut out,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "skybox: ✔ built image `default` (tag) 0.4s\n"
        );

        let mut out = Vec::new();
        let result = verbose.finish_step(
            StepOutcome::Failure {
                elapsed: Duration::from_millis(400),
                code: 3,
                captured: None,
            },
            "podman build",
            OK_LABEL,
            FAIL_LABEL,
            FAILURE,
            &mut out,
        );
        assert_eq!(result, Err(3));
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "skybox: ✖ build failed for image `default` (tag) 0.4s\n\
             skybox: image build failed for image `default` (exit 3) — project and session state were not changed\n"
        );
        assert!(text.find('✖').unwrap() < text.find("image build failed").unwrap());
        assert!(!text.contains('\r'));
    }

    #[test]
    fn quiet_captured_failure_replays_logs_after_fail_line_and_keeps_exit_code() {
        let quiet = reporter(false, false, false);
        let mut out = Vec::new();
        let result = quiet.finish_step(
            StepOutcome::Success {
                elapsed: Duration::from_millis(400),
            },
            "podman build",
            OK_LABEL,
            FAIL_LABEL,
            FAILURE,
            &mut out,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "skybox: ✔ built image `default` (tag) 0.4s\n"
        );

        let mut out = Vec::new();
        let result = quiet.finish_step(
            StepOutcome::Failure {
                elapsed: Duration::from_millis(400),
                code: 2,
                captured: Some(CapturedOutput {
                    stdout: b"out line".to_vec(),
                    stderr: b"Containerfile failed".to_vec(),
                }),
            },
            "podman build",
            OK_LABEL,
            FAIL_LABEL,
            FAILURE,
            &mut out,
        );
        assert_eq!(result, Err(2));
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "skybox: ✖ build failed for image `default` (tag) 0.4s\n\
             out line\n\
             Containerfile failed\n\
             skybox: image build failed for image `default` (exit 2) — project and session state were not changed\n"
        );

        let live_quiet = reporter(false, false, true);
        let mut out = Vec::new();
        live_quiet
            .finish_step(
                StepOutcome::Success {
                    elapsed: Duration::from_millis(400),
                },
                "podman build",
                OK_LABEL,
                FAIL_LABEL,
                FAILURE,
                &mut out,
            )
            .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\r\x1b[2Kskybox: ✔ built image `default` (tag) 0.4s\n"
        );
    }
}
