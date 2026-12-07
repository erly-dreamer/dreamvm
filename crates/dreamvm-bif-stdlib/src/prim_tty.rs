//! `prim_tty` terminal mode save/restore and break-menu coordination helpers.
//!
//! Preserves ERTS's `erl_sys_initial_tty_mode` + `sys_tty_reset()` invariant:
//! whenever an interactive terminal is placed in raw mode, [`force_restore_tty`]
//! restores the initial cooked `termios` snapshot on every VM exit path
//! (including `erlang:halt`, break-menu abort, signal handlers, and panics).

use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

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

/// The terminal behind a descriptor: file descriptors that reach one terminal share its device
/// and inode, so `stdout` and `stderr` on one PTY are one key and two PTYs are two.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct TerminalKey {
    dev: u64,
    ino: u64,
}

// `st_dev` and `st_ino` are not `u64` on every Unix target (`dev_t` is `i32` on macOS); the
// key only has to tell terminals apart, so a widening cast is enough.
#[allow(clippy::unnecessary_cast)]
fn terminal_key(fd: BorrowedFd<'_>) -> Option<TerminalKey> {
    let stat = rustix::fs::fstat(fd).ok()?;
    Some(TerminalKey {
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    })
}

/// A terminal that entered raw mode: a descriptor that reaches it, and the mode it had before
/// anything here changed it.
struct RawTerminal {
    key: TerminalKey,
    fd: OwnedFd,
    cooked: Termios,
}

/// A failed terminal mode change: the call that failed and its errno.
pub(crate) type TtyModeError = (&'static str, rustix::io::Errno);

/// Every terminal that entered raw mode, each with the mode it had before its first change.
/// Mode changes and these records happen under one lock (see [`raw_terminals`]), so a record
/// is always the mode found before this process changed it, whichever descriptor or resource
/// reached the terminal first.
#[derive(Default)]
struct RawTerminals(Vec<RawTerminal>);

impl RawTerminals {
    fn cooked(&self, key: TerminalKey) -> Option<&Termios> {
        self.0
            .iter()
            .find(|terminal| terminal.key == key)
            .map(|terminal| &terminal.cooked)
    }

    /// Puts the terminal behind `fd` into the mode `raw_of` derives from its cooked mode. That
    /// mode is the terminal's own, read the first time the terminal is changed and kept, so a
    /// descriptor reaching an already-raw terminal (`stderr` after `stdout`) never mistakes
    /// its raw mode for the original.
    ///
    /// The descriptor that restores the terminal is acquired before its mode changes, so a
    /// failure to get one (`EMFILE`) leaves the terminal as it was rather than raw with no
    /// way back.
    fn enter(
        &mut self,
        fd: BorrowedFd<'_>,
        raw_of: impl FnOnce(&Termios) -> Termios,
    ) -> Result<(), TtyModeError> {
        self.enter_with(fd, raw_of, |fd| rustix::io::fcntl_dupfd_cloexec(fd, 0))
    }

    fn enter_with(
        &mut self,
        fd: BorrowedFd<'_>,
        raw_of: impl FnOnce(&Termios) -> Termios,
        restore_fd: impl FnOnce(BorrowedFd<'_>) -> rustix::io::Result<OwnedFd>,
    ) -> Result<(), TtyModeError> {
        let key = terminal_key(fd);
        let known = key.and_then(|key| self.cooked(key)).cloned();
        let (cooked, restore) = match known {
            Some(cooked) => (cooked, None),
            None => {
                let restore = restore_fd(fd).map_err(|errno| ("dup", errno))?;
                let cooked = termios::tcgetattr(fd).map_err(|errno| ("tcgetattr", errno))?;
                (cooked, Some(restore))
            }
        };
        termios::tcsetattr(fd, OptionalActions::Now, &raw_of(&cooked))
            .map_err(|errno| ("tcsetattr", errno))?;
        if let (Some(key), Some(fd)) = (key, restore) {
            self.0.push(RawTerminal { key, fd, cooked });
        }
        Ok(())
    }

    /// Puts the terminal behind `fd` back into the mode it had before it first entered raw
    /// mode. A terminal that never did is left alone.
    fn leave(&self, fd: BorrowedFd<'_>) -> Result<(), TtyModeError> {
        let Some(cooked) = terminal_key(fd).and_then(|key| self.cooked(key)) else {
            return Ok(());
        };
        termios::tcsetattr(fd, OptionalActions::Now, cooked).map_err(|errno| ("tcsetattr", errno))
    }

    fn restore_all(&self) {
        for terminal in &self.0 {
            let _ = termios::tcsetattr(&terminal.fd, OptionalActions::Drain, &terminal.cooked);
        }
    }
}

static RAW_TERMINALS: OnceLock<Mutex<RawTerminals>> = OnceLock::new();

fn raw_terminals() -> MutexGuard<'static, RawTerminals> {
    RAW_TERMINALS
        .get_or_init(|| Mutex::new(RawTerminals::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Puts the terminal behind `stream` into raw mode, as [`RawTerminals::enter`] describes.
pub(crate) fn enter_raw_mode(
    stream: StdStream,
    raw_of: impl FnOnce(&Termios) -> Termios,
) -> Result<(), TtyModeError> {
    let mut terminals = raw_terminals();
    let first_terminal = terminals.0.is_empty();
    terminals.enter(stream.borrowed(), raw_of)?;
    note_raw_output(stream, true);
    drop(terminals);
    if first_terminal {
        register_exit_restore();
    }
    Ok(())
}

/// Puts the terminal behind `stream` back into its pre-raw mode, as [`RawTerminals::leave`]
/// describes.
pub(crate) fn leave_raw_mode(stream: StdStream) -> Result<(), TtyModeError> {
    // The output flag clears under the lock that restored the mode, so an aliased stream
    // cannot re-enter raw mode between the two.
    let terminals = raw_terminals();
    terminals.leave(stream.borrowed())?;
    note_raw_output(stream, false);
    drop(terminals);
    Ok(())
}

/// Tracks whether the output terminal (`stdout`'s) has `OPOST` cleared, which any stream
/// sharing that terminal changes.
fn note_raw_output(stream: StdStream, raw: bool) {
    let key = terminal_key(stream.borrowed());
    if key.is_some() && key == terminal_key(StdStream::Out.borrowed()) {
        TTY_RAW_OUTPUT.store(raw, Ordering::Relaxed);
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

/// Restore every terminal that entered raw mode to the cooked `termios` mode it had before it
/// did. Idempotent and a no-op when no interactive TTY was raised.
pub fn force_restore_tty() {
    let terminals = raw_terminals();
    terminals.restore_all();
    if !terminals.0.is_empty() {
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

/// A pseudo-terminal's master and slave ends, for tests that need a real terminal.
#[cfg(test)]
pub(crate) fn open_pty() -> (OwnedFd, OwnedFd) {
    use rustix::fs::{Mode, OFlags};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("pty master");
    grantpt(&master).expect("grant the pty slave");
    unlockpt(&master).expect("unlock the pty slave");
    let name = ptsname(&master, Vec::new()).expect("pty slave name");
    let slave = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY,
        Mode::empty(),
    )
    .expect("open the pty slave");
    (master, slave)
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use rustix::termios::LocalModes;

    use super::*;

    #[test]
    fn onlcr_translates_bare_lf_only_when_raw() {
        assert_eq!(onlcr(b"a\nb\r\nc", false).as_ref(), b"a\nb\r\nc");
        assert_eq!(onlcr(b"a\nb\r\nc\n", true).as_ref(), b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn force_restore_tty_is_noop_without_raw_tty() {
        assert!(raw_terminals().0.is_empty());
        force_restore_tty();
        force_restore_tty();
    }

    fn cooked(fd: &OwnedFd) -> bool {
        let modes = termios::tcgetattr(fd).expect("pty termios").local_modes;
        modes.contains(LocalModes::ICANON) && modes.contains(LocalModes::ECHO)
    }

    fn raw_of(cooked: &Termios) -> Termios {
        let mut raw = cooked.clone();
        raw.local_modes
            .remove(LocalModes::ICANON | LocalModes::ECHO);
        raw
    }

    /// `stdout` and `stderr` on one terminal are one terminal: whichever enters raw mode second
    /// finds the first one's raw mode and must not take it for the original.
    #[test]
    fn aliased_descriptors_restore_the_mode_their_terminal_first_had() {
        let (_master, out) = open_pty();
        let err = rustix::io::dup(&out).expect("dup the pty slave");
        assert!(cooked(&out));

        let mut terminals = RawTerminals::default();
        terminals.enter(out.as_fd(), raw_of).expect("stdout raw");
        assert!(!cooked(&out));
        terminals.enter(err.as_fd(), raw_of).expect("stderr raw");
        assert_eq!(terminals.0.len(), 1);

        terminals.restore_all();
        assert!(cooked(&out), "the shared terminal is cooked again");
    }

    /// Leaving raw mode through either alias restores the one recorded mode, and a terminal
    /// that never entered raw mode is left alone.
    #[test]
    fn leaving_raw_mode_restores_the_terminals_first_mode_only() {
        let (_master, out) = open_pty();
        let err = rustix::io::dup(&out).expect("dup the pty slave");
        let (_other_master, other) = open_pty();

        let mut terminals = RawTerminals::default();
        terminals.enter(out.as_fd(), raw_of).expect("stdout raw");
        terminals.enter(err.as_fd(), raw_of).expect("stderr raw");
        terminals.leave(err.as_fd()).expect("leave through stderr");
        assert!(cooked(&out));

        terminals.leave(other.as_fd()).expect("never raw");
        assert!(cooked(&other));
        assert_eq!(terminals.0.len(), 1);
    }

    /// Two terminals keep separate records and are both restored.
    #[test]
    fn independent_terminals_are_each_restored() {
        let (_first_master, first) = open_pty();
        let (_second_master, second) = open_pty();

        let mut terminals = RawTerminals::default();
        terminals.enter(first.as_fd(), raw_of).expect("first raw");
        terminals.enter(second.as_fd(), raw_of).expect("second raw");
        assert_eq!(terminals.0.len(), 2);
        assert!(!cooked(&first) && !cooked(&second));

        terminals.leave(first.as_fd()).expect("leave first");
        assert!(cooked(&first));
        assert!(!cooked(&second));
        terminals.restore_all();
        assert!(cooked(&first) && cooked(&second));
    }

    /// A restore descriptor that cannot be had (`EMFILE`) stops raw mode before it starts: the
    /// terminal stays cooked and nothing is recorded. The descriptors it does keep do not leak
    /// into child processes.
    #[test]
    fn raw_mode_needs_its_restore_descriptor_first() {
        let (_master, tty) = open_pty();
        let mut terminals = RawTerminals::default();
        let refused = terminals.enter_with(tty.as_fd(), raw_of, |_| Err(rustix::io::Errno::MFILE));
        assert_eq!(refused, Err(("dup", rustix::io::Errno::MFILE)));
        assert!(cooked(&tty), "the mode did not change");
        assert!(terminals.0.is_empty());

        terminals.enter(tty.as_fd(), raw_of).expect("raw");
        let flags = rustix::io::fcntl_getfd(&terminals.0[0].fd).expect("fd flags");
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    }
}
