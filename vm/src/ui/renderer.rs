use std::io::Write;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{render_live_line, render_result_line, Caps, Style, StyleCaps, SPINNER};

struct Active {
    base: String,
    sub: Option<String>,
    note: Option<String>,
    started: Instant,
    frame: usize,
}

struct State {
    active: Option<Active>,
    suspended: u32,
}

/// Stream-aware line/spinner renderer.
///
/// stdout and stderr have independent capabilities. The spinner always lives on
/// stdout; other lines clear and re-render it only when it is actually active,
/// and stderr output never receives stdout's clear/color sequences. A live line
/// can be suspended around an interactive child (for example `sudo -v`) so the
/// child's prompt and input are neither overwritten nor redrawn over.
pub(super) struct Renderer {
    stdout: Caps,
    stderr: StyleCaps,
    state: Mutex<State>,
}

impl Renderer {
    pub(super) fn new(stdout: Caps, stderr: StyleCaps) -> Self {
        Self {
            stdout,
            stderr,
            state: Mutex::new(State {
                active: None,
                suspended: 0,
            }),
        }
    }

    pub(super) fn stdout_live(&self) -> bool {
        self.stdout.live
    }

    pub(super) fn stdout_style(&self) -> Style {
        Style {
            color: self.stdout.color,
        }
    }

    pub(super) fn stderr_style(&self) -> Style {
        Style {
            color: self.stderr.color,
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn render_active(&self, active: &Active) -> String {
        render_live_line(
            self.stdout_style(),
            SPINNER[active.frame % SPINNER.len()],
            &active.base,
            active.sub.as_deref(),
            active.note.as_deref(),
            active.started.elapsed(),
        )
    }

    fn active_for_output<'a>(&self, state: &'a State) -> Option<&'a Active> {
        if self.stdout.live && state.suspended == 0 {
            state.active.as_ref()
        } else {
            None
        }
    }

    fn update_active<W: Write>(&self, out: &mut W, update: impl FnOnce(&mut Active)) {
        if !self.stdout.live {
            return;
        }
        let mut state = self.lock_state();
        let suspended = state.suspended > 0;
        if let Some(active) = state.active.as_mut() {
            update(active);
            if !suspended {
                let rendered = self.render_active(active);
                let _ = write!(out, "\r\x1b[2K{rendered}");
                let _ = out.flush();
            }
        }
    }

    pub(super) fn begin<W: Write>(&self, base: String, sub: Option<String>, out: &mut W) {
        if !self.stdout.live {
            return;
        }
        let mut state = self.lock_state();
        state.active = Some(Active {
            base,
            sub,
            note: None,
            started: Instant::now(),
            frame: 0,
        });
        if state.suspended == 0 {
            if let Some(active) = state.active.as_ref() {
                let rendered = self.render_active(active);
                let _ = write!(out, "\r\x1b[2K{rendered}");
                let _ = out.flush();
            }
        }
    }

    pub(super) fn suspend<W: Write>(&self, out: &mut W) {
        if !self.stdout.live {
            return;
        }
        let mut state = self.lock_state();
        state.suspended += 1;
        if state.suspended == 1 && state.active.is_some() {
            let _ = write!(out, "\r\x1b[2K");
            let _ = out.flush();
        }
    }

    pub(super) fn resume<W: Write>(&self, out: &mut W) {
        if !self.stdout.live {
            return;
        }
        let mut state = self.lock_state();
        if state.suspended == 0 {
            return;
        }
        state.suspended -= 1;
        if state.suspended == 0 {
            if let Some(active) = state.active.as_ref() {
                let rendered = self.render_active(active);
                let _ = write!(out, "\r\x1b[2K{rendered}");
                let _ = out.flush();
            }
        }
    }

    pub(super) fn update_sub<W: Write>(&self, sub: Option<String>, out: &mut W) {
        self.update_active(out, |active| active.sub = sub);
    }

    pub(super) fn set_note<W: Write>(&self, note: Option<String>, out: &mut W) {
        self.update_active(out, |active| active.note = note);
    }

    pub(super) fn tick<W: Write>(&self, out: &mut W) {
        self.update_active(out, |active| {
            active.frame = active.frame.wrapping_add(1);
        });
    }

    pub(super) fn finish<W: Write>(&self, ok: bool, label: &str, elapsed: Duration, out: &mut W) {
        let mut state = self.lock_state();
        let had_active = state.active.take().is_some();
        let line = render_result_line(self.stdout_style(), ok, label, elapsed);
        if had_active && state.suspended == 0 {
            let _ = writeln!(out, "\r\x1b[2K{line}");
        } else {
            let _ = writeln!(out, "{line}");
        }
        let _ = out.flush();
    }

    pub(super) fn emit_stdout_line<W: Write>(&self, line: &str, out: &mut W) {
        let state = self.lock_state();
        if let Some(active) = self.active_for_output(&state) {
            let _ = write!(
                out,
                "\r\x1b[2K{line}\n\r\x1b[2K{}",
                self.render_active(active)
            );
        } else {
            let _ = writeln!(out, "{line}");
        }
        let _ = out.flush();
    }

    pub(super) fn emit_stderr_line<WOut: Write, WErr: Write>(
        &self,
        line: &str,
        out: &mut WOut,
        err: &mut WErr,
    ) {
        let state = self.lock_state();
        if let Some(active) = self.active_for_output(&state) {
            let _ = write!(out, "\r\x1b[2K");
            let _ = out.flush();
            let _ = writeln!(err, "{line}");
            let _ = err.flush();
            let _ = write!(out, "\r\x1b[2K{}", self.render_active(active));
            let _ = out.flush();
        } else {
            let _ = writeln!(err, "{line}");
            let _ = err.flush();
        }
    }

    pub(super) fn emit_raw_stdout<W: Write>(&self, text: &str, out: &mut W) {
        let state = self.lock_state();
        if let Some(active) = self.active_for_output(&state) {
            let _ = write!(out, "\r\x1b[2K{text}");
            if !text.ends_with('\n') {
                let _ = writeln!(out);
            }
            let _ = write!(out, "\r\x1b[2K{}", self.render_active(active));
        } else {
            let _ = write!(out, "{text}");
        }
        let _ = out.flush();
    }

    pub(super) fn emit_raw_stderr<WOut: Write, WErr: Write>(
        &self,
        text: &str,
        out: &mut WOut,
        err: &mut WErr,
    ) {
        let state = self.lock_state();
        if let Some(active) = self.active_for_output(&state) {
            let _ = write!(out, "\r\x1b[2K");
            let _ = out.flush();
            let _ = write!(err, "{text}");
            if !text.ends_with('\n') {
                let _ = writeln!(err);
            }
            let _ = err.flush();
            let _ = write!(out, "\r\x1b[2K{}", self.render_active(active));
            let _ = out.flush();
        } else {
            let _ = write!(err, "{text}");
            let _ = err.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};

    fn renderer(stdout: (bool, bool), stderr_color: bool) -> Renderer {
        Renderer::new(
            Caps {
                color: stdout.0,
                live: stdout.1,
            },
            StyleCaps {
                color: stderr_color,
            },
        )
    }

    /// Shared chronological event log used to model cross-stream ordering.
    #[derive(Clone, Default)]
    struct EventLog(std::rc::Rc<std::cell::RefCell<Vec<String>>>);

    impl EventLog {
        fn push(&self, text: &str) {
            self.0.borrow_mut().push(text.to_owned());
        }

        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.0.borrow_mut())
        }
    }

    /// Models Rust's line-buffered stdout: bytes before a newline stay buffered
    /// until an explicit flush.
    struct LineBufferedOut {
        log: EventLog,
        buffer: String,
    }

    impl LineBufferedOut {
        fn new(log: EventLog) -> Self {
            Self {
                log,
                buffer: String::new(),
            }
        }
    }

    impl Write for LineBufferedOut {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.buffer.push_str(&String::from_utf8_lossy(buf));
            if let Some(index) = self.buffer.rfind('\n') {
                let ready: String = self.buffer.drain(..=index).collect();
                self.log.push(&ready);
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if !self.buffer.is_empty() {
                let ready = std::mem::take(&mut self.buffer);
                self.log.push(&ready);
            }
            Ok(())
        }
    }

    /// Models unbuffered stderr: each write is recorded immediately.
    struct UnbufferedErr {
        log: EventLog,
    }

    impl UnbufferedErr {
        fn new(log: EventLog) -> Self {
            Self { log }
        }
    }

    impl Write for UnbufferedErr {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let text = String::from_utf8_lossy(buf);
            self.log.push(&text);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn non_spinner_stdout_lines_have_no_clear_sequences() {
        let live = renderer((false, true), false);
        let mut out = Vec::new();
        live.emit_stdout_line("skybox vm: plain", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "skybox vm: plain\n");

        let mut out = Vec::new();
        live.finish(true, "prepare", Duration::from_millis(400), &mut out);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, "✔ prepare 0.4s\n");
        assert!(!text.contains('\r'));
        assert!(!text.contains('\x1b'));

        let plain = renderer((false, false), false);
        let mut out = Vec::new();
        plain.begin("prepare".to_owned(), None, &mut out);
        plain.emit_stdout_line("line", &mut out);
        plain.finish(true, "prepare", Duration::from_millis(400), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "line\n✔ prepare 0.4s\n");
    }

    #[test]
    fn stderr_color_and_clear_are_gated_per_stream() {
        // stdout is a color terminal with an active spinner; stderr is redirected.
        let r = renderer((true, true), false);
        assert!(r.stdout_style().color);
        assert!(!r.stderr_style().color);
        assert_eq!(r.stderr_style().yellow("warning"), "warning");

        let mut out = Vec::new();
        r.begin("prepare".to_owned(), Some("preflight".to_owned()), &mut out);
        out.clear();
        let mut err = Vec::new();
        r.emit_stderr_line(
            &r.stderr_style().yellow("skybox vm: warning: x"),
            &mut out,
            &mut err,
        );
        let stderr_text = String::from_utf8(err).unwrap();
        assert_eq!(stderr_text, "skybox vm: warning: x\n");
        assert!(!stderr_text.contains('\x1b'));
        assert!(!stderr_text.contains('\r'));
        let stdout_text = String::from_utf8(out).unwrap();
        assert!(stdout_text.starts_with("\r\x1b[2K"));
        assert!(stdout_text.contains("prepare"));

        let mut out = Vec::new();
        let mut err = Vec::new();
        r.emit_raw_stderr("raw error line", &mut out, &mut err);
        let stderr_text = String::from_utf8(err).unwrap();
        assert_eq!(stderr_text, "raw error line\n");
        assert!(!stderr_text.contains('\x1b'));
        assert!(!stderr_text.contains('\r'));

        // Conversely, redirected stdout does not disable stderr color.
        let r = renderer((false, false), true);
        assert!(!r.stdout_style().color);
        assert!(r.stderr_style().color);
        assert!(r.stderr_style().red("err").contains("\x1b[31m"));
    }

    #[test]
    fn stderr_emitters_flush_stdout_clear_before_writing_stderr() {
        // Line-buffered stdout: the clear sequence has no newline, so without an
        // explicit flush it would enter the shared event stream only after the
        // unbuffered stderr line.
        let log = EventLog::default();
        let mut out = LineBufferedOut::new(log.clone());
        let mut err = UnbufferedErr::new(log.clone());
        let r = renderer((false, true), false);
        r.begin(
            "prepare".to_owned(),
            Some("base image".to_owned()),
            &mut out,
        );
        log.take();

        r.emit_stderr_line("WARNING", &mut out, &mut err);
        let text = log.take().concat();
        assert!(text.starts_with("\r\x1b[2KWARNING\n"), "{text:?}");
        let warning = text.find("WARNING").unwrap();
        let redraw = text.find("prepare").unwrap();
        assert!(warning < redraw, "{text:?}");

        let log = EventLog::default();
        let mut out = LineBufferedOut::new(log.clone());
        let mut err = UnbufferedErr::new(log.clone());
        let r = renderer((false, true), false);
        r.begin("prepare".to_owned(), None, &mut out);
        log.take();

        r.emit_raw_stderr("raw line", &mut out, &mut err);
        let text = log.take().concat();
        assert!(text.starts_with("\r\x1b[2Kraw line\n"), "{text:?}");
        let raw = text.find("raw line").unwrap();
        let redraw = text.find("prepare").unwrap();
        assert!(raw < redraw, "{text:?}");
    }

    #[test]
    fn spinner_clear_and_rerender_ordering_is_explicit() {
        let r = renderer((false, true), false);
        let mut out = Vec::new();
        r.begin(
            "prepare".to_owned(),
            Some("base image".to_owned()),
            &mut out,
        );
        let initial = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(initial.starts_with("\r\x1b[2K⠋ prepare"), "{initial:?}");
        assert!(initial.contains("· base image"), "{initial:?}");

        r.emit_stdout_line("skybox vm: detail", &mut out);
        let mid = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(
            mid.starts_with("\r\x1b[2Kskybox vm: detail\n\r\x1b[2K"),
            "{mid:?}"
        );
        assert!(mid.contains("prepare"), "{mid:?}");

        let mut err = Vec::new();
        r.emit_stderr_line("warning line", &mut out, &mut err);
        assert_eq!(String::from_utf8(err).unwrap(), "warning line\n");
        let stdout_text = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert_eq!(
            stdout_text.matches("\r\x1b[2K").count(),
            2,
            "{stdout_text:?}"
        );

        r.finish(
            false,
            "prepare (failed at base image)",
            Duration::from_millis(400),
            &mut out,
        );
        assert_eq!(
            String::from_utf8(std::mem::take(&mut out)).unwrap(),
            "\r\x1b[2K✖ prepare (failed at base image) 0.4s\n"
        );

        r.emit_stdout_line("after", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "after\n");
    }

    #[test]
    fn suspended_live_line_clears_once_and_resumes_after_nested_guards() {
        let r = renderer((false, true), false);
        let mut out = Vec::new();
        r.begin("prepare".to_owned(), Some("preflight".to_owned()), &mut out);
        let initial = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(initial.starts_with("\r\x1b[2K⠋ prepare"), "{initial:?}");

        r.suspend(&mut out);
        assert_eq!(
            String::from_utf8(std::mem::take(&mut out)).unwrap(),
            "\r\x1b[2K"
        );

        // Spinner updates and ordinary lines must not clear or redraw the
        // terminal while an interactive child owns the prompt.
        r.tick(&mut out);
        r.update_sub(Some("wait for ssh".to_owned()), &mut out);
        r.set_note(Some("prompt".to_owned()), &mut out);
        assert!(out.is_empty());
        r.emit_stdout_line("prompt line", &mut out);
        assert_eq!(
            String::from_utf8(std::mem::take(&mut out)).unwrap(),
            "prompt line\n"
        );

        // Nested suspension clears and resumes only once.
        r.suspend(&mut out);
        r.suspend(&mut out);
        assert!(out.is_empty());
        r.resume(&mut out);
        assert!(out.is_empty());
        let mut err = Vec::new();
        r.emit_stderr_line("warning", &mut out, &mut err);
        assert_eq!(String::from_utf8(err).unwrap(), "warning\n");
        assert!(out.is_empty());
        r.resume(&mut out);
        assert!(out.is_empty());

        r.resume(&mut out);
        let redrawn = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(redrawn.starts_with("\r\x1b[2K⠙ prepare"), "{redrawn:?}");
        assert!(redrawn.contains("wait for ssh"), "{redrawn:?}");
        assert!(redrawn.contains("prompt"), "{redrawn:?}");

        r.tick(&mut out);
        let ticked = String::from_utf8(std::mem::take(&mut out)).unwrap();
        assert!(ticked.starts_with("\r\x1b[2K"), "{ticked:?}");
        assert!(ticked.contains("prepare"), "{ticked:?}");
    }

    #[test]
    fn suspend_and_resume_are_noops_without_live_stdout() {
        let r = renderer((false, false), false);
        let mut out = Vec::new();
        r.begin("prepare".to_owned(), None, &mut out);
        r.suspend(&mut out);
        r.resume(&mut out);
        r.resume(&mut out);
        r.finish(true, "prepare", Duration::from_millis(400), &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "✔ prepare 0.4s\n");
    }
}
