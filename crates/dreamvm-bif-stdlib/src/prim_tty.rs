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

static INITIAL_TTY_MODE: OnceLock<Mutex<Option<(StdStream, Termios)>>> = OnceLock::new();

fn initial_tty_mode() -> &'static Mutex<Option<(StdStream, Termios)>> {
    INITIAL_TTY_MODE.get_or_init(|| Mutex::new(None))
}

/// Record the initial cooked `termios` snapshot the first time an output
/// terminal enters raw mode, and mark `TTY_RAW_OUTPUT` active for `stdout`.
pub fn save_initial_tty_mode(stderr: bool, cooked: Termios) {
    let stream = if stderr {
        StdStream::Err
    } else {
        TTY_RAW_OUTPUT.store(true, Ordering::Relaxed);
        StdStream::Out
    };
    let mut initial = initial_tty_mode()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if initial.is_none() {
        *initial = Some((stream, cooked));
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

/// Restore the terminal to the cooked `termios` mode captured when raw mode was
/// entered. Idempotent and a no-op when no interactive TTY was raised.
pub fn force_restore_tty() {
    let snapshot = initial_tty_mode()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some((stream, ref termios_cooked)) = snapshot {
        let _ = termios::tcsetattr(stream.borrowed(), OptionalActions::Drain, termios_cooked);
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
        assert!(
            initial_tty_mode()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
        );
        force_restore_tty();
        force_restore_tty();
    }
}
