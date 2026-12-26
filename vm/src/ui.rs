use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

macro_rules! say {
    ($($arg:tt)*) => { crate::ui::say(format_args!($($arg)*)) };
}

macro_rules! detail {
    ($($arg:tt)*) => { crate::ui::detail(format_args!($($arg)*)) };
}

macro_rules! warn {
    ($($arg:tt)*) => { crate::ui::warn(format_args!($($arg)*)) };
}

/// Terminal capabilities for one output stream.
///
/// `color` and `live` are both disabled by a non-terminal stdout, `NO_COLOR`,
/// or `TERM=dumb`; plain output never emits ANSI escapes, spinner frames, or
/// carriage-return overwrites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub color: bool,
    pub live: bool,
}

pub fn detect_caps<F>(stdout_tty: bool, env: F) -> Caps
where
    F: Fn(&str) -> Option<String>,
{
    let term_dumb = matches!(env("TERM").as_deref(), Some("dumb"));
    let no_color = env("NO_COLOR").is_some_and(|value| !value.is_empty());
    let allowed = stdout_tty && !term_dumb && !no_color;
    Caps {
        color: allowed,
        live: allowed,
    }
}

/// ANSI styling gated on color support. `Style::PLAIN` never emits escapes.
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

    pub fn yellow(&self, text: &str) -> String {
        self.paint("33", text)
    }

    pub fn cyan(&self, text: &str) -> String {
        self.paint("36", text)
    }

    pub fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }
}

/// Format a duration compactly for a single-line stage result.
pub fn format_elapsed(elapsed: Duration) -> String {
    if elapsed.as_secs() < 60 {
        format!("{:.1}s", elapsed.as_secs_f64())
    } else {
        let total = elapsed.as_secs();
        format!("{}m{:02}s", total / 60, total % 60)
    }
}

/// Render the single-line result that replaces a running stage/phase line.
pub fn render_result_line(style: Style, ok: bool, label: &str, elapsed: Duration) -> String {
    let timing = style.dim(&format_elapsed(elapsed));
    if ok {
        format!("{} {} {}", style.green("✔"), label, timing)
    } else {
        format!("{} {} {}", style.red("✖"), style.red(label), timing)
    }
}

/// Render the live (terminal-only) spinner line for a running stage/phase.
pub fn render_live_line(
    style: Style,
    frame: &str,
    label: &str,
    sub: Option<&str>,
    note: Option<&str>,
    elapsed: Duration,
) -> String {
    let mut line = format!("{} {}", style.cyan(frame), label);
    if let Some(sub) = sub {
        line.push(' ');
        line.push_str(&style.dim(&format!("· {sub}")));
    }
    if let Some(note) = note {
        line.push(' ');
        line.push_str(&style.dim(&format!("· {note}")));
    }
    line.push(' ');
    line.push_str(&style.dim(&format_elapsed(elapsed)));
    line
}

/// Human-facing execution phases used by the default (collapsed) view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Prepare,
    Boot,
    Ssh,
    Access,
    Stop,
    Cleanup,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Prepare => "prepare",
            Phase::Boot => "boot",
            Phase::Ssh => "ssh",
            Phase::Access => "access",
            Phase::Stop => "stop",
            Phase::Cleanup => "cleanup",
        }
    }
}

/// One named stage: a human phase, a label, and a function over the shared ctx.
pub struct Stage<T> {
    pub phase: Phase,
    pub name: &'static str,
    pub run: fn(&mut T) -> Result<()>,
}

impl<T> Stage<T> {
    pub const fn new(phase: Phase, name: &'static str, run: fn(&mut T) -> Result<()>) -> Self {
        Self { phase, name, run }
    }
}

struct Active {
    base: String,
    sub: Option<String>,
    note: Option<String>,
    started: Instant,
    frame: usize,
}

struct Global {
    verbose: bool,
    show_details: bool,
    caps: Caps,
    active: Mutex<Option<Active>>,
    pending: Mutex<Vec<String>>,
}

impl Global {
    fn new(verbose: bool, dry_run: bool) -> Self {
        let caps = detect_caps(io::stdout().is_terminal(), |name| std::env::var(name).ok());
        Self {
            verbose,
            show_details: verbose || dry_run,
            caps,
            active: Mutex::new(None),
            pending: Mutex::new(Vec::new()),
        }
    }

    fn style(&self) -> Style {
        Style {
            color: self.caps.color,
        }
    }
}

static GLOBAL: OnceLock<Global> = OnceLock::new();

fn global() -> &'static Global {
    GLOBAL.get_or_init(|| Global::new(false, false))
}

/// Configure the process-wide output mode. Called once from `main` after CLI
/// parsing; later calls are ignored.
pub fn configure(verbose: bool, dry_run: bool) {
    let _ = GLOBAL.set(Global::new(verbose, dry_run));
}

pub fn green(text: &str) -> String {
    global().style().green(text)
}

pub fn yellow(text: &str) -> String {
    global().style().yellow(text)
}

pub fn cyan(text: &str) -> String {
    global().style().cyan(text)
}

pub fn bold(text: &str) -> String {
    global().style().bold(text)
}

fn lock_active(global: &Global) -> MutexGuard<'_, Option<Active>> {
    global
        .active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_pending(global: &Global) -> MutexGuard<'_, Vec<String>> {
    global
        .pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn render_active(global: &Global, active: &Active) -> String {
    render_live_line(
        global.style(),
        SPINNER[active.frame % SPINNER.len()],
        &active.base,
        active.sub.as_deref(),
        active.note.as_deref(),
        active.started.elapsed(),
    )
}

fn stdout_text(text: &str) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

fn stderr_text(text: &str) {
    let stderr = io::stderr();
    let mut out = stderr.lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Emit a normal output line, clearing and re-rendering an active spinner line
/// so a detail/status line printed mid-stage cannot corrupt it.
fn emit_stdout_line(line: &str) {
    let global = global();
    if global.caps.live {
        let active = lock_active(global);
        let mut text = format!("\r\x1b[2K{line}\n");
        if let Some(active) = active.as_ref() {
            text.push_str("\r\x1b[2K");
            text.push_str(&render_active(global, active));
        }
        stdout_text(&text);
    } else {
        println!("{line}");
    }
}

fn emit_stderr_line(line: &str) {
    let global = global();
    if global.caps.live {
        let active = lock_active(global);
        stderr_text(&format!("\r\x1b[2K{line}\n"));
        if let Some(active) = active.as_ref() {
            stdout_text(&format!("\r\x1b[2K{}", render_active(global, active)));
        }
    } else {
        eprintln!("{line}");
    }
}

pub fn say(args: std::fmt::Arguments) {
    emit_stdout_line(&args.to_string());
}

pub fn detail(args: std::fmt::Arguments) {
    let line = format!("skybox vm:     {}", args);
    let global = global();
    if global.show_details {
        emit_stdout_line(&global.style().dim(&line));
    } else {
        lock_pending(global).push(line);
    }
}

pub fn warn(args: std::fmt::Arguments) {
    let global = global();
    let line = format!("skybox vm: warning: {}", args);
    emit_stderr_line(&global.style().yellow(&line));
}

pub fn error(args: std::fmt::Arguments) {
    let global = global();
    let line = format!("skybox vm: error: {}", args);
    emit_stderr_line(&global.style().red(&line));
}

/// Emit a plain prefixed diagnostic line on stderr, keeping any active spinner
/// line intact.
pub fn diagnostic(args: std::fmt::Arguments) {
    emit_stderr_line(&format!("skybox vm: {}", args));
}

/// Emit raw stdout text (for example dry-run XML/config) without corrupting an
/// active spinner line.
pub fn raw(text: &str) {
    let global = global();
    if global.caps.live {
        let active = lock_active(global);
        let mut out = format!("\r\x1b[2K{text}");
        if !text.ends_with('\n') {
            out.push('\n');
        }
        if let Some(active) = active.as_ref() {
            out.push_str("\r\x1b[2K");
            out.push_str(&render_active(global, active));
        }
        stdout_text(&out);
    } else {
        print!("{text}");
        let _ = io::stdout().flush();
    }
}

/// Emit raw stderr text (for example captured command diagnostics) without
/// corrupting an active spinner line.
pub fn raw_stderr(text: &str) {
    let global = global();
    if global.caps.live {
        let active = lock_active(global);
        let mut out = format!("\r\x1b[2K{text}");
        if !text.ends_with('\n') {
            out.push('\n');
        }
        stderr_text(&out);
        if let Some(active) = active.as_ref() {
            stdout_text(&format!("\r\x1b[2K{}", render_active(global, active)));
        }
    } else {
        eprint!("{text}");
        let _ = io::stderr().flush();
    }
}

fn clear_pending() {
    lock_pending(global()).clear();
}

fn flush_pending() {
    let global = global();
    let lines: Vec<String> = {
        let mut pending = lock_pending(global);
        std::mem::take(&mut *pending)
    };
    for line in lines {
        emit_stderr_line(&global.style().dim(&line));
    }
}

/// Update the unobtrusive note (for example retry attempt count) shown on the
/// live spinner line. Plain output intentionally drops these transient notes.
pub fn set_stage_note(note: Option<String>) {
    let global = global();
    if !global.caps.live {
        return;
    }
    let mut active = lock_active(global);
    if let Some(active) = active.as_mut() {
        active.note = note;
        let rendered = render_active(global, active);
        stdout_text(&format!("\r\x1b[2K{rendered}"));
    }
}

fn begin_active(base: String, sub: Option<String>) {
    let global = global();
    if !global.caps.live {
        return;
    }
    let mut active = lock_active(global);
    *active = Some(Active {
        base,
        sub,
        note: None,
        started: Instant::now(),
        frame: 0,
    });
    let rendered = render_active(global, active.as_ref().expect("active set"));
    stdout_text(&format!("\r\x1b[2K{rendered}"));
}

fn update_active_sub(sub: Option<String>) {
    let global = global();
    if !global.caps.live {
        return;
    }
    let mut active = lock_active(global);
    if let Some(active) = active.as_mut() {
        active.sub = sub;
        let rendered = render_active(global, active);
        stdout_text(&format!("\r\x1b[2K{rendered}"));
    }
}

fn finish_active(ok: bool, label: &str, elapsed: Duration) {
    let global = global();
    let line = render_result_line(global.style(), ok, label, elapsed);
    if global.caps.live {
        let mut active = lock_active(global);
        *active = None;
        stdout_text(&format!("\r\x1b[2K{line}\n"));
    } else {
        println!("{line}");
    }
}

fn spinner_tick(global: &Global) {
    let mut active = lock_active(global);
    if let Some(active) = active.as_mut() {
        active.frame = active.frame.wrapping_add(1);
        let rendered = render_active(global, active);
        stdout_text(&format!("\r\x1b[2K{rendered}"));
    }
}

struct SpinnerThread {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl SpinnerThread {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let join = thread::spawn(move || {
            while !stop_thread.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(80));
                if stop_thread.load(Ordering::Relaxed) {
                    break;
                }
                spinner_tick(global());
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

/// Run named stages in order.
///
/// Default view groups consecutive stages into their [`Phase`] and prints one
/// live line per phase; `--verbose` prints a line for every stage with its
/// `[n/total]` label and timing. A failure always names the exact failing stage.
pub fn run_stages<T>(ctx: &mut T, stages: &[Stage<T>]) -> Result<()> {
    let total = stages.len();
    if global().verbose {
        for (index, stage) in stages.iter().enumerate() {
            let label = format!("[{}/{}] {}", index + 1, total, stage.name);
            run_one_stage(ctx, &label, stage.run)?;
        }
        return Ok(());
    }

    let mut start = 0;
    while start < stages.len() {
        let phase = stages[start].phase;
        let mut end = start;
        while end < stages.len() && stages[end].phase == phase {
            end += 1;
        }
        run_phase(ctx, phase, &stages[start..end])?;
        start = end;
    }
    Ok(())
}

fn run_one_stage<T>(ctx: &mut T, label: &str, run: fn(&mut T) -> Result<()>) -> Result<()> {
    clear_pending();
    let started = Instant::now();
    let live = global().caps.live;
    let spinner = if live {
        begin_active(label.to_owned(), None);
        Some(SpinnerThread::start())
    } else {
        None
    };
    let result = run(ctx);
    if let Some(spinner) = spinner {
        spinner.stop();
    }
    let elapsed = started.elapsed();
    match result {
        Ok(()) => {
            finish_active(true, label, elapsed);
            clear_pending();
            Ok(())
        }
        Err(error) => {
            finish_active(false, label, elapsed);
            flush_pending();
            Err(error)
        }
    }
}

fn run_phase<T>(ctx: &mut T, phase: Phase, stages: &[Stage<T>]) -> Result<()> {
    clear_pending();
    let label = phase.label();
    let started = Instant::now();
    let live = global().caps.live;
    let spinner = if live {
        begin_active(
            label.to_owned(),
            stages.first().map(|stage| stage.name.to_owned()),
        );
        Some(SpinnerThread::start())
    } else {
        None
    };
    for (index, stage) in stages.iter().enumerate() {
        if index > 0 {
            update_active_sub(Some(stage.name.to_owned()));
        }
        clear_pending();
        if let Err(error) = (stage.run)(ctx) {
            if let Some(spinner) = spinner {
                spinner.stop();
            }
            let fail_label = format!("{label} (failed at {})", stage.name);
            finish_active(false, &fail_label, started.elapsed());
            flush_pending();
            return Err(error);
        }
    }
    if let Some(spinner) = spinner {
        spinner.stop();
    }
    finish_active(true, label, started.elapsed());
    clear_pending();
    Ok(())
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
    fn color_is_gated_by_tty_no_color_and_dumb_term() {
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
            detect_caps(true, env(&[("TERM", "xterm"), ("NO_COLOR", "")])),
            Caps {
                color: true,
                live: true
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
    fn plain_result_lines_have_no_ansi_and_color_lines_do() {
        let elapsed = Duration::from_millis(400);
        let plain = render_result_line(Style::PLAIN, true, "prepare", elapsed);
        assert_eq!(plain, "✔ prepare 0.4s");
        assert!(!plain.contains('\x1b'));

        let colored = render_result_line(Style::COLOR, true, "prepare", elapsed);
        assert!(colored.contains("\x1b[32m✔\x1b[0m"), "{colored:?}");
        assert!(colored.contains("prepare"), "{colored:?}");

        let plain_failure = render_result_line(Style::PLAIN, false, "prepare", elapsed);
        assert!(plain_failure.contains("✖"), "{plain_failure}");
        assert!(plain_failure.contains("prepare"), "{plain_failure}");
        assert!(!plain_failure.contains('\x1b'));

        let colored_failure = render_result_line(Style::COLOR, false, "prepare", elapsed);
        assert!(
            colored_failure.contains("\x1b[31m✖\x1b[0m"),
            "{colored_failure:?}"
        );
        assert!(colored_failure.contains("prepare"), "{colored_failure:?}");
    }

    #[test]
    fn live_lines_show_frame_stage_note_and_elapsed_in_plain_or_color() {
        let elapsed = Duration::from_millis(1500);
        let plain = render_live_line(
            Style::PLAIN,
            "*",
            "ssh",
            Some("wait for ssh"),
            Some("attempt 3"),
            elapsed,
        );
        assert_eq!(plain, "* ssh · wait for ssh · attempt 3 1.5s");
        assert!(!plain.contains('\x1b'));

        let colored = render_live_line(Style::COLOR, "⠋", "ssh", None, Some("attempt 3"), elapsed);
        assert!(colored.contains("⠋"), "{colored:?}");
        assert!(colored.contains("attempt 3"), "{colored:?}");
        assert!(colored.contains("\x1b[2m"), "{colored:?}");
    }

    #[test]
    fn elapsed_formatting_is_compact() {
        assert_eq!(format_elapsed(Duration::from_millis(0)), "0.0s");
        assert_eq!(format_elapsed(Duration::from_millis(1500)), "1.5s");
        assert_eq!(format_elapsed(Duration::from_secs(59)), "59.0s");
        assert_eq!(format_elapsed(Duration::from_secs(62)), "1m02s");
        assert_eq!(format_elapsed(Duration::from_secs(3605)), "60m05s");
    }

    #[test]
    fn style_plain_never_emits_escapes() {
        let style = Style::PLAIN;
        for text in [
            style.green("x"),
            style.red("x"),
            style.yellow("x"),
            style.cyan("x"),
            style.dim("x"),
            style.bold("x"),
        ] {
            assert_eq!(text, "x");
        }
    }
}
