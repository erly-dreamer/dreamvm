//! `prim_tty` terminal mode save/restore and break-menu coordination helpers.
//!
//! Preserves ERTS's `erl_sys_initial_tty_mode` + `sys_tty_reset()` invariant:
//! whenever an interactive terminal is placed in raw mode, [`force_restore_tty`]
//! restores the initial cooked `termios` snapshot on every VM exit path
//! (including `erlang:halt`, break-menu abort, signal handlers, and panics).

use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use rustix::termios::{self, OptionalActions, Termios};

static TTY_RAW_OUTPUT: AtomicBool = AtomicBool::new(false);

/// The output stream a tty resource writes to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StdStream {
    Out,
    Err,
}

impl StdStream {
    pub(crate) fn borrowed(self) -> BorrowedFd<'static> {
        match self {
            StdStream::Out => rustix::stdio::stdout(),
            StdStream::Err => rustix::stdio::stderr(),
        }
    }
}

/// The cooked `termios` of each output stream that entered raw mode, kept from the first time
/// it did so. Each stream is its own terminal as far as its restore is concerned.
#[derive(Default)]
struct InitialModes {
    out: Option<Termios>,
    err: Option<Termios>,
}

impl InitialModes {
    fn slot(&mut self, stream: StdStream) -> &mut Option<Termios> {
        match stream {
            StdStream::Out => &mut self.out,
            StdStream::Err => &mut self.err,
        }
    }

    /// Keeps `cooked` for `stream` unless it has one; whether this was the first of any stream.
    fn record(&mut self, stream: StdStream, cooked: Termios) -> bool {
        let first = self.out.is_none() && self.err.is_none();
        self.slot(stream).get_or_insert(cooked);
        first
    }

    fn saved(&self) -> impl Iterator<Item = (StdStream, &Termios)> {
        [(StdStream::Out, &self.out), (StdStream::Err, &self.err)]
            .into_iter()
            .filter_map(|(stream, cooked)| Some((stream, cooked.as_ref()?)))
    }
}

static INITIAL_TTY_MODES: OnceLock<Mutex<InitialModes>> = OnceLock::new();

fn initial_tty_modes() -> &'static Mutex<InitialModes> {
    INITIAL_TTY_MODES.get_or_init(|| Mutex::new(InitialModes::default()))
}

/// Record the initial cooked `termios` snapshot the first time each output
/// terminal enters raw mode, and mark `TTY_RAW_OUTPUT` active for `stdout`.
pub fn save_initial_tty_mode(stderr: bool, cooked: Termios) {
    let stream = if stderr {
        StdStream::Err
    } else {
        TTY_RAW_OUTPUT.store(true, Ordering::Relaxed);
        StdStream::Out
    };
    let first = initial_tty_modes()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .record(stream, cooked);
    if first {
        register_exit_restore();
    }
}

/// Restores the terminal when the process leaves through
/// `dreamvm_resources::process_exit`, where destructors do not run.
struct ExitRestore;

impl dreamvm_resources::process_exit::ProcessExitCleanup for ExitRestore {
    fn cleanup_before_process_exit(&self) {
        force_restore_tty();
    }
}

fn register_exit_restore() {
    static RESTORE: OnceLock<std::sync::Arc<ExitRestore>> = OnceLock::new();
    let restore = RESTORE.get_or_init(|| std::sync::Arc::new(ExitRestore));
    dreamvm_resources::process_exit::register(restore);
}

/// Update whether the output terminal (`stdout`) currently has `OPOST` cleared.
pub fn set_raw_tty_active(active: bool) {
    TTY_RAW_OUTPUT.store(active, Ordering::Relaxed);
}

/// Restore every terminal that entered raw mode to the cooked `termios` mode captured when
/// it did. Idempotent and a no-op when no interactive TTY was raised.
pub fn force_restore_tty() {
    let modes: Vec<(StdStream, Termios)> = initial_tty_modes()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .saved()
        .map(|(stream, cooked)| (stream, cooked.clone()))
        .collect();
    for (stream, cooked) in &modes {
        let _ = termios::tcsetattr(stream.borrowed(), OptionalActions::Drain, cooked);
    }
    if !modes.is_empty() {
        TTY_RAW_OUTPUT.store(false, Ordering::Relaxed);
    }
}

static BREAK_ACTIVE: AtomicBool = AtomicBool::new(false);
static STDIN_READ_GATE: Mutex<()> = Mutex::new(());

/// Set or clear the ERTS break-menu stdin gate so the BEAM TTY reader does not
/// race the break handler for menu keystrokes.
pub fn set_break_active(active: bool) {
    BREAK_ACTIVE.store(active, Ordering::SeqCst);
    if active {
        drop(STDIN_READ_GATE.lock().unwrap_or_else(|p| p.into_inner()));
    }
}

/// Whether the break menu currently owns standard input.
pub(crate) fn break_active() -> bool {
    BREAK_ACTIVE.load(Ordering::SeqCst)
}

/// Held around each `prim_tty:read_nif/3` read, so [`set_break_active`] can
/// wait for one in flight before the break menu reads its key.
pub(crate) fn stdin_read_gate() -> std::sync::MutexGuard<'static, ()> {
    STDIN_READ_GATE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Returns `true` while an interactive terminal is in raw mode.
#[must_use]
pub fn raw_tty_active() -> bool {
    TTY_RAW_OUTPUT.load(Ordering::Relaxed)
}

/// Translate `\n` -> `\r\n` for bytes written directly to host stdout while
/// the output TTY is in raw mode (`OPOST` cleared).
#[must_use]
pub fn cook_stdout_nl(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    onlcr(bytes, TTY_RAW_OUTPUT.load(Ordering::Relaxed))
}

fn onlcr(bytes: &[u8], raw: bool) -> std::borrow::Cow<'_, [u8]> {
    if !raw || !bytes.contains(&b'\n') {
        return std::borrow::Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len() + 8);
    let mut prev = 0u8;
    for &b in bytes {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    std::borrow::Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onlcr_translates_bare_lf_only_when_raw() {
        assert_eq!(onlcr(b"a\nb\r\nc", false).as_ref(), b"a\nb\r\nc");
        assert_eq!(onlcr(b"a\nb\r\nc\n", true).as_ref(), b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn force_restore_tty_is_noop_without_raw_tty() {
        assert_eq!(
            initial_tty_modes()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .saved()
                .count(),
            0
        );
        force_restore_tty();
        force_restore_tty();
    }

    fn vmin(mode: &Termios) -> u8 {
        mode.special_codes[termios::SpecialCodeIndex::VMIN]
    }

    fn cooked_termios() -> Termios {
        let master =
            rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
                .expect("pty master");
        termios::tcgetattr(&master).expect("pty termios")
    }

    /// Standard output and standard error are restored separately: the second stream to enter
    /// raw mode has its own saved mode, and neither stream's later entry replaces its first.
    #[test]
    fn each_output_stream_keeps_its_own_cooked_mode() {
        let mut cooked = cooked_termios();
        let mut other = cooked.clone();
        other.special_codes[termios::SpecialCodeIndex::VMIN] = 9;
        cooked.special_codes[termios::SpecialCodeIndex::VMIN] = 1;

        let mut modes = InitialModes::default();
        assert!(modes.record(StdStream::Out, cooked.clone()));
        assert!(!modes.record(StdStream::Err, other.clone()));
        // A repeat entry keeps the mode saved first.
        assert!(!modes.record(StdStream::Out, other.clone()));
        let saved: Vec<_> = modes.saved().collect();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].0, StdStream::Out);
        assert_eq!(vmin(saved[0].1), 1);
        assert_eq!(saved[1].0, StdStream::Err);
        assert_eq!(vmin(saved[1].1), 9);
    }
}
