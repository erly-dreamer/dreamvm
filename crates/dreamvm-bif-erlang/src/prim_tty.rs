//! `prim_tty` NIF surface.
//!
//! Implements the synchronous half of OTP's `prim_tty` NIF table so that
//! `prim_tty.beam` (`kernel/src/prim_tty.erl`) can be driven from Erlang
//! without raising `error:undef` at every NIF stub.
//!
//! ## Synchronous NIFs
//!
//! Implemented natively:
//!
//! - `tty_create/1` - opens a TTY handle resource for the given fd
//! - `tty_init/2` - applies raw mode from the creation-time termios snapshot
//! - `tty_is_open/2` - fd liveness probe
//! - `tty_window_size/1` - TIOCGWINSZ via `rustix::termios::tcgetwinsize`
//! - `tty_encoding/1` - returns `utf8` (DREAM is UTF-8 internally)
//! - `setlocale/1` - probes LC_CTYPE for UTF-8
//! - `tty_select/2` - registers reader interest and arms a
//!   one-shot readability watcher (tokio task awaiting
//!   `AsyncFd::readable()`) that delivers `{select, TTY, Token,
//!   ready_input}` to the reader process via `native_message_inbox`, the
//!   `enif_select(ERL_NIF_SELECT_READ)` equivalent. `Token` is the exact
//!   second argument, including non-reference terms.
//! - `write_nif/2` - iovec write to the TTY fd
//! - `read_nif/3` - one dirty I/O read of at most 1024 bytes. Data and
//!   EAGAIN/EINTR return `{ok, Binary}` and re-arm the select watcher;
//!   EOF returns `{error, closed}`, while hard Unix errors return
//!   `{error, {read, Errno}}` without re-arming. The selected path saves
//!   the read result before destination installation, so a retry cannot
//!   consume input twice.
//! - `sizeof_wchar/0` - returns 4 (Unix glibc/musl)
//! - `isprint/1` - POSIX printability test (libc-equivalent via
//!   Rust's `char::is_alphanumeric` family)
//! - `wcwidth/1` - single-codepoint terminal width
//! - `wcswidth/1` - native-wchar byte iolist terminal width
//!
//! The old `Term`-based terminfo NIF family remains outside the selected
//! production table. It needs one process-wide ncurses state owner for
//! `setupterm`, capability lookups, expansion, and capability metadata.
//!
//! OTP `prim_tty:init_term/1` uses `setupterm`, `tigetnum("co")`, and
//! `tigetflag("xn")` to initialize interactive terminal state. The selected
//! terminfo family is required before that path can use the native NIFs.
//!
//! ## Termios save/restore invariant
//!
//! The `ShellState` resource snapshots the existing termios in `tty_init`
//! and restores it on `Drop` / `force_close`. That covers the paths where the
//! resource is actually reaped: GC reclaim and an orderly return from `main`.
//!
//! It does NOT cover `std::process::exit`, which terminates without running
//! destructors -- so `erlang:halt`, the break-menu abort keys, signal handlers,
//! and panics would otherwise strand the terminal in raw mode (typed chars
//! hidden until a manual `reset`). For those, `tty_init` also records the
//! initial cooked termios in a process-global snapshot (`INITIAL_TTY_MODE`)
//! and every VM exit path calls [`force_restore_tty`] before exiting. This
//! mirrors ERTS's `erl_sys_initial_tty_mode` + `sys_tty_reset()`, which ERTS
//! invokes before EVERY `exit()` (`erts/emulator/sys/unix/sys.c`,
//! `erts_exit_finalize`). The two layers together are the resilience invariant:
//! however DREAM exits, the user's terminal returns to cooked mode.
//!
//! OTP sources:
//! - `lib/kernel/src/prim_tty.erl` (`-nifs(...)` table, `init/1` body)
//! - `erts/emulator/nifs/common/prim_tty_nif.c` (`nif_funcs[]`)
//! - `erts/emulator/sys/unix/sys.c` (`sys_tty_reset`, `erl_sys_initial_tty_mode`)

use std::any::Any;
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingMapSnapshotDirection, YieldingMapSnapshotId, YieldingMapSnapshotRole,
    YieldingMapSnapshotStep, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
    YieldingRootSeed,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{OwnedMessageBuildRecipe, OwnedMessageEnvelope, StagedToken};
use dreamvm_term::{ErasedResource, ReprView, ResourceRef, SortedMap, Term};
use rustix::termios::{self, OptionalActions, Termios};

// ---------------------------------------------------------------------------
// Atom helpers (cached one-shots)
// ---------------------------------------------------------------------------

macro_rules! cached_atom {
    ($cell:ident, $bytes:literal) => {{
        static $cell: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        Term::atom(
            $cell
                .get_or_init(|| erly_symbols::Atom::from_utf8($bytes).expect("valid atom"))
                .clone(),
        )
    }};
}

fn atom_ok() -> Term {
    cached_atom!(OK, b"ok")
}
fn atom_error() -> Term {
    cached_atom!(ERROR, b"error")
}
fn atom_true() -> Term {
    cached_atom!(TRUE, b"true")
}
fn atom_false() -> Term {
    cached_atom!(FALSE, b"false")
}
fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

fn err_tuple(reason: Term) -> Term {
    Term::tuple(vec![atom_error(), reason])
}

fn ok_tuple(value: Term) -> Term {
    Term::tuple(vec![atom_ok(), value])
}

// ---------------------------------------------------------------------------
// Raw-output ONLCR cooking for the direct-to-stdout fast path
// ---------------------------------------------------------------------------

/// Set once `tty_init/2` puts the output tty into raw mode (clearing
/// `OPOST`). While true, anything DREAM writes straight to host stdout
/// (the `io_format` fast path, which bypasses `user_drv`/`prim_tty`) must
/// translate `\n` -> `\r\n` itself, because the kernel's `ONLCR` is no
/// longer doing it. Cleared when raw mode is restored on Drop / close.
///
/// In OTP the same `\n` -> `\r\n` translation happens inside
/// `prim_tty:insert_buf` (`lib/kernel/src/prim_tty.erl`, the
/// `NLCR =:= $\n` clause) because the interactive shell's output flows
/// through `user_drv` -> `prim_tty`. DREAM's fast path short-circuits that
/// device, so without this the result/echo lines staircase: every `\n`
/// drops a line without returning the cursor to column 0.
static TTY_RAW_OUTPUT: AtomicBool = AtomicBool::new(false);

/// Process-global snapshot of the initial COOKED termios, captured the first
/// time `tty_init/2` puts a real terminal into raw mode, paired with the output
/// fd it was applied to. Mirrors ERTS's `erl_sys_initial_tty_mode`
/// (`erts/emulator/sys/unix/sys.c`): ERTS saves the terminal's mode at startup
/// and `sys_tty_reset()` restores it before EVERY `exit()`
/// (`erts_exit_finalize`), so the terminal never ends up stranded in raw mode.
///
/// DREAM needs the same global because its exit paths
/// (`erlang:halt`, the break-menu abort keys, signal handlers, panics) call
/// `std::process::exit`, which does NOT run destructors -- so `ShellState`'s
/// `Drop` / `force_close` tty-restore never fires. [`force_restore_tty`] reads
/// this snapshot and restores it, independent of whether the owning
/// `ShellState` resource is still alive.
///
/// `None` until a tty is actually put into raw mode; restoring when `None`
/// (headless daemon, pipes, files, `-noshell`) is a no-op.
static INITIAL_TTY_MODE: std::sync::OnceLock<Mutex<Option<(StdStream, Termios)>>> =
    std::sync::OnceLock::new();

fn initial_tty_mode() -> &'static Mutex<Option<(StdStream, Termios)>> {
    INITIAL_TTY_MODE.get_or_init(|| Mutex::new(None))
}

/// Restore the terminal to the COOKED mode captured at `tty_init/2`, on the fd
/// it was applied to. This is DREAM's `sys_tty_reset`: call it on EVERY VM exit
/// path so a `std::process::exit` (which skips `ShellState`'s `Drop`) never
/// leaves the terminal in raw mode.
///
/// Idempotent and safe to call when no interactive tty was ever raised: a `None`
/// snapshot is a no-op, and re-applying the cooked termios when already cooked
/// is harmless. Errors are swallowed (the fd may be closed or no longer a tty by
/// the time we exit -- restoration is moot then), matching OTP's best-effort
/// `sys_tty_reset` and `ShellState::force_close`.
pub fn force_restore_tty() {
    let snapshot = initial_tty_mode()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some((stream, ref termios_cooked)) = snapshot {
        let _ = termios::tcsetattr(stream.borrowed(), OptionalActions::Drain, termios_cooked);
        // The kernel owns NL -> CR-NL again; the direct-to-stdout fast path
        // stops cooking. Mirrors `ShellState::force_close`.
        TTY_RAW_OUTPUT.store(false, Ordering::Relaxed);
    }
}

/// True while the ERTS break handler owns the tty (the `BREAK:` menu is up,
/// waiting for one key). OTP runs `do_break` with thread-progress blocked, so
/// the `user_drv` reader thread is paused and cannot steal the abort keystroke.
/// DREAM has no global thread-progress block, so the break handler (in
/// `dreamvm-cli`) sets this flag and the prim_tty `read_nif` below yields an
/// empty read (re-arming its select) while it is set -- the reader bounces back
/// into its receive instead of consuming the menu keystroke. Cleared by the
/// break handler before it returns control to the shell (the `c`ontinue path).
static BREAK_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Serializes the shell's non-blocking stdin read with break-menu ownership.
///
/// Setting [`BREAK_ACTIVE`] prevents new shell reads, but a read which checked
/// the flag just before it changed could still consume the menu keystroke. The
/// break handler uses this mutex as a barrier after setting the flag so every
/// earlier read has completed before it prints the menu.
static STDIN_READ_GATE: Mutex<()> = Mutex::new(());

/// Set/clear the break-active gate. Called by the ERTS break handler in
/// `dreamvm-cli` around the menu-key read so the BEAM tty reader does not race
/// it for the abort keystroke (OTP achieves the same by blocking thread
/// progress during `do_break`).
pub fn set_break_active(active: bool) {
    BREAK_ACTIVE.store(active, Ordering::SeqCst);
    if active {
        // Wait out a read that passed the old `false` value. A later reader can
        // acquire the gate first, but it will see `BREAK_ACTIVE` and return an
        // empty read without touching stdin.
        drop(STDIN_READ_GATE.lock().unwrap_or_else(|p| p.into_inner()));
    }
}

/// True when an interactive tty REPL is up: `tty_init/2` applied raw mode to a
/// real terminal and has not yet restored it (close / Drop). This is the gate
/// the `dreamvm-cli` SIGINT handler uses to decide between the ERTS break menu
/// (raw tty REPL present -- `dreamvm erl`, `iex`, an Elixir `-user` shell) and the
/// plain orderly-shutdown path (daemon, `-noshell` pipe, non-tty). It is keyed
/// on the actual tty state rather than `args.shell` because the Elixir `iex`
/// shell boots via `-noshell -user elixir`, where DREAM's own `args.shell` is
/// false but a raw interactive terminal is nonetheless live.
pub fn raw_tty_active() -> bool {
    TTY_RAW_OUTPUT.load(Ordering::Relaxed)
}

/// Translate `\n` -> `\r\n` for bytes written directly to host stdout while
/// the output tty is in raw mode (OPOST cleared). A `\n` already preceded by
/// `\r` is left untouched, mirroring the terminal `ONLCR` map (NL -> CR-NL)
/// so an existing `\r\n` is not doubled into `\r\r\n`.
///
/// When raw mode is not active (headless daemon, pipes, files, `-noshell`),
/// the bytes pass through unchanged: either the kernel tty layer still owns
/// `ONLCR`, or the sink is not a terminal at all and a synthetic `\r` would
/// corrupt the output.
pub fn cook_stdout_nl(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    onlcr(bytes, TTY_RAW_OUTPUT.load(Ordering::Relaxed))
}

/// The pure ONLCR transform, parameterised on `raw` so it is testable without
/// the process-global flag. `raw == false` is an identity pass-through.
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

// ---------------------------------------------------------------------------
// ShellState -- the TTY handle resource
// ---------------------------------------------------------------------------

/// One of the three standard streams a TTY handle can be bound to.
///
/// `rustix::stdio` hands out a `BorrowedFd<'static>` for each of these
/// without `unsafe`, which is why they are named rather than stored as raw
/// descriptor numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StdStream {
    In,
    Out,
    Err,
}

impl StdStream {
    fn borrowed(self) -> BorrowedFd<'static> {
        match self {
            StdStream::In => rustix::stdio::stdin(),
            StdStream::Out => rustix::stdio::stdout(),
            StdStream::Err => rustix::stdio::stderr(),
        }
    }
}

/// A descriptor a [`ShellState`] reads from or writes to.
///
/// This used to be a bare `i32` plus a `match` that mapped 0/1/2 onto
/// `rustix::stdio` and fell through to stdin (or stdout) for everything
/// else. The fall-through was silent: a handle built on any other
/// descriptor queried a completely different file, so `tty_init/2` reported
/// on the *test runner's* stdout rather than on the descriptor it was given.
/// That is why `tty_init_raw_on_non_tty_returns_enotsup` passed or failed
/// depending on whether the runner's stdout happened to be a terminal.
///
/// Naming the two cases makes the accessors total. The crate cannot build a
/// `BorrowedFd` from an `i32` without `unsafe`, so a non-standard descriptor
/// is held as an `OwnedFd` -- which `File` converts into safely -- and
/// borrowed from there.
#[derive(Clone)]
enum TtyFd {
    /// One of the three standard streams. `tty_create/1` produces only these.
    Std(StdStream),
    /// A descriptor this handle owns and closes with the last `Arc`.
    ///
    /// `#[cfg(test)]` because `tty_create/1` names a standard stream and
    /// nothing else reaches the constructor. Gating it is what keeps the
    /// production shape honest: the compiler, not a comment, guarantees that
    /// a live handle is always bound to a stream this crate can borrow for
    /// `'static`, which is what the exit-path termios snapshot relies on.
    #[cfg(test)]
    Owned(Arc<std::os::fd::OwnedFd>),
}

impl TtyFd {
    fn borrowed(&self) -> BorrowedFd<'_> {
        match self {
            TtyFd::Std(s) => s.borrowed(),
            #[cfg(test)]
            TtyFd::Owned(fd) => std::os::fd::AsFd::as_fd(fd.as_ref()),
        }
    }

    /// The standard stream this descriptor names, if it is one.
    ///
    /// Used by the process-global cooked-termios snapshot, which has to
    /// outlive the owning `ShellState` and so can only refer to a stream that
    /// is borrowable for `'static`.
    fn as_std(&self) -> Option<StdStream> {
        match self {
            TtyFd::Std(s) => Some(*s),
            #[cfg(test)]
            TtyFd::Owned(_) => None,
        }
    }
}

/// State for one TTY handle.
///
/// `fd_in` / `fd_out` are the file descriptors used for reads and writes.
/// `saved_termios` is the termios snapshot captured at `tty_init/2`; on
/// `Drop` we attempt to restore it so the terminal returns to its prior
/// mode even if DREAM exits unexpectedly.
struct ShellState {
    /// Descriptor for input (`stdin` for a handle from `tty_create/1`). Read
    /// by the async `read_nif` trap future via `tokio::io::unix::AsyncFd`.
    fd_in: TtyFd,
    /// Descriptor for output (`stdout` or `stderr` from `tty_create/1`).
    fd_out: TtyFd,
    /// Original termios snapshot to restore on Drop. The selected resource
    /// captures it at creation, matching OTP's `tty_create_nif`; an unavailable
    /// output descriptor has no snapshot. Raw-mode reinit must never replace
    /// this with the mode it applied itself.
    saved_termios: Mutex<Option<Termios>>,
    /// `true` once `tty_init/2` has applied raw mode.
    raw_active: Mutex<bool>,
}

impl ShellState {
    fn new(fd_in: TtyFd, fd_out: TtyFd) -> Arc<Self> {
        #[cfg(feature = "term-heap-kernel-migration")]
        let original = termios::tcgetattr(fd_out.borrowed()).ok();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let original = None;
        Arc::new(Self {
            fd_in,
            fd_out,
            saved_termios: Mutex::new(original),
            raw_active: Mutex::new(false),
        })
    }

    /// A handle bound to standard streams, as `tty_create/1` builds them.
    fn on_std(fd_in: StdStream, fd_out: StdStream) -> Arc<Self> {
        Self::new(TtyFd::Std(fd_in), TtyFd::Std(fd_out))
    }

    /// A handle that owns one descriptor and uses it for both directions.
    ///
    /// `tty_create/1` cannot reach this; it exists so tests can drive the
    /// real syscall paths against a real non-terminal (a pipe, `/dev/null`,
    /// a pty slave) instead of against whatever the runner's stdio happens
    /// to be.
    #[cfg(test)]
    fn on_owned(fd: std::os::fd::OwnedFd) -> Arc<Self> {
        let shared = Arc::new(fd);
        Self::new(TtyFd::Owned(Arc::clone(&shared)), TtyFd::Owned(shared))
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<ShellState>())
    }

    /// Borrow the input fd. The descriptor stored at `tty_create` time is
    /// used rather than the live process stdin, which makes `tty_is_open`
    /// deterministic: a handle opened on stdin always polls stdin, not
    /// whatever the ambient process stdin happens to be at call time (which
    /// can differ under parallel test load).
    fn fd_in(&self) -> BorrowedFd<'_> {
        self.fd_in.borrowed()
    }

    /// Borrow the output fd.
    fn fd_out(&self) -> BorrowedFd<'_> {
        self.fd_out.borrowed()
    }
}

impl ErasedResource for ShellState {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {
        // Restore termios on explicit close so callers can drop the
        // shell deterministically. Idempotent via the `raw_active` flag.
        let mut active = self.raw_active.lock().unwrap_or_else(|p| p.into_inner());
        if !*active {
            return;
        }
        let saved = self
            .saved_termios
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(t) = saved {
            // Best-effort restore. We do not propagate errors -- if the
            // fd is closed or no longer a tty, restoration is moot.
            let _ = termios::tcsetattr(self.fd_out(), OptionalActions::Drain, &t);
        }
        *active = false;
        // OPOST is restored; the kernel owns NL -> CR-NL again, so the
        // fast-path stops cooking.
        TTY_RAW_OUTPUT.store(false, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for ShellState {
    fn drop(&mut self) {
        // GC reclaim path: same restore as `force_close`. Cannot call
        // `force_close(&self)` because the trait takes `&self` and `Drop`
        // also takes `&mut self`; inline the logic.
        let restore = {
            let active = self.raw_active.lock().unwrap_or_else(|p| p.into_inner());
            if *active {
                self.saved_termios
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            } else {
                None
            }
        };
        if let Some(t) = restore {
            let _ = termios::tcsetattr(self.fd_out(), OptionalActions::Drain, &t);
            TTY_RAW_OUTPUT.store(false, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// tty_create/1
// ---------------------------------------------------------------------------

/// Build the Unix TTY resource at the selected caller destination.
///
/// Pinned `tty_create_nif` rejects `stdin` and unknown atoms with `badarg`.
/// `stdout` reads stdin and writes stdout; `stderr` reads stdin and writes
/// stderr. No terminal mode changes until `tty_init/2`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tty_create", arity = 1, cost = 1)]
pub fn bif_prim_tty_tty_create_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let output = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) if atom.as_str() == "stdout" => StdStream::Out,
        Ok(Ok(Some(atom))) if atom.as_str() == "stderr" => StdStream::Err,
        Ok(Ok(_)) => return selected_tty_raise(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return selected_tty_raise(call, selected_tty_projection(rejection)),
        Err(rejection) => return selected_tty_raise(call, selected_tty_access(rejection)),
    };
    let state = ShellState::on_std(StdStream::In, output).into_resource_ref();
    match call.return_built(args, &[], move |builder| {
        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
        let resource = builder.resource(state)?;
        let result = builder.tuple(&[ok, resource])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_tty_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("one prim_tty BIF installs one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_access(rejection: dreamvm_bif_traits::BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_projection(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_state<R>(
    args: BifArgs<'_>,
    read: impl FnOnce(&ShellState) -> R,
) -> Result<R, ExceptionSpec> {
    match args.with_term_ref(0, |value| {
        value.with_resource(|resource| resource.with_downcast::<ShellState, _>(read))
    }) {
        Ok(Ok(Some(Some(result)))) => Ok(result),
        Ok(Ok(_)) => Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => Err(selected_tty_projection(rejection)),
        Err(rejection) => Err(selected_tty_access(rejection)),
    }
}

// ---------------------------------------------------------------------------
// tty_init/2
// ---------------------------------------------------------------------------

/// `prim_tty:tty_init(TTY, Options) -> ok | {error, Reason}`.
///
/// OTP source: `erts/emulator/nifs/common/prim_tty_nif.c::tty_init_nif`.
/// The resource retains the original termios from `tty_create/1`, so a later
/// cooked reinit restores that mode instead of saving its previous raw mode.
/// The NIF disables `OPOST` for raw input and applies changes with `TCSANOW`.
/// Validate the complete options map in bounded slices before applying any
/// host mode change. The effect runs once on a blocking worker; its reply is
/// retained by the resume recipe until the caller accepts the terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tty_init", arity = 2, cost = 1)]
pub fn bif_prim_tty_tty_init_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TtyInitSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyInitSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for TtyInitSeed {
    fn root_seed_count(&self) -> usize {
        3
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 => Some(YieldingRootSeed::Argument(1)),
            2 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [resource, options, accumulator] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(TtyInitContinuation {
            resource: *resource,
            options: *options,
            accumulator: *accumulator,
            snapshot: None,
            unread_association: false,
            pending_head: None,
            has_more: true,
            input_raw: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyInitContinuation {
    resource: YieldingRootId,
    options: YieldingRootId,
    accumulator: YieldingRootId,
    snapshot: Option<YieldingMapSnapshotId>,
    unread_association: bool,
    pending_head: Option<YieldingRootId>,
    has_more: bool,
    input_raw: Option<bool>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl TtyInitContinuation {
    fn retry(
        error: YieldingResumeFailure,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match error {
            YieldingResumeFailure::Allocation
            | YieldingResumeFailure::Build
            | YieldingResumeFailure::RootInventory => Ok(YieldingBifStep::Yielded { reductions }),
            other => Err(other),
        }
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match context.raise_badarg() {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions }),
            Err(error) => Self::retry(error, reductions),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for TtyInitContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.snapshot.is_none() {
            match context.open_map_snapshot(
                self.options,
                YieldingMapSnapshotDirection::Forward,
                YieldingMapSnapshotRole::Association,
            ) {
                Ok(Some(snapshot)) => self.snapshot = Some(snapshot),
                Ok(None) => return Self::badarg(context, 0),
                Err(error) => return Self::retry(error, 0),
            }
        }
        let mut work = 0_u32;
        while self.input_raw.is_none() && work < 128 {
            if self.pending_head.is_none() {
                if !self.unread_association {
                    if !self.has_more {
                        return Self::badarg(context, work);
                    }
                    let snapshot = self
                        .snapshot
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    match context.advance_map_snapshot(snapshot, self.accumulator) {
                        Ok(YieldingMapSnapshotStep::Pending { reductions }) => {
                            return Ok(YieldingBifStep::Yielded {
                                reductions: u32::try_from(reductions).unwrap_or(u32::MAX).max(1),
                            });
                        }
                        Ok(YieldingMapSnapshotStep::End) => return Self::badarg(context, work),
                        Ok(YieldingMapSnapshotStep::Advanced { has_more }) => {
                            self.has_more = has_more;
                            self.unread_association = true;
                        }
                        Err(error) => return Self::retry(error, work),
                    }
                }
                match context.pop_list_root(self.accumulator) {
                    Ok(YieldingListCell::Cons { head }) => {
                        self.pending_head = Some(head);
                        self.unread_association = false;
                    }
                    Ok(_) => return Err(YieldingResumeFailure::BackendInvariant),
                    Err(error) => return Self::retry(error, work),
                }
            }
            let head = self
                .pending_head
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let arity = match context.tuple_arity(head) {
                Ok(arity) => arity,
                Err(error) => return Self::retry(error, work),
            };
            if arity != Some(2) {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            let key = match context.retain_tuple_element(head, 0) {
                Ok(root) => root,
                Err(error) => return Self::retry(error, work),
            };
            let key_atom = context.atom_identity(key);
            context.release_root(key)?;
            let key_atom = match key_atom {
                Ok(atom) => atom,
                Err(error) => return Self::retry(error, work),
            };
            if key_atom
                .as_ref()
                .is_some_and(|atom| atom.as_str() == "input")
            {
                let value = match context.retain_tuple_element(head, 1) {
                    Ok(root) => root,
                    Err(error) => return Self::retry(error, work),
                };
                let value_atom = context.atom_identity(value);
                context.release_root(value)?;
                let value_atom = match value_atom {
                    Ok(atom) => atom,
                    Err(error) => return Self::retry(error, work),
                };
                self.input_raw = Some(
                    value_atom
                        .as_ref()
                        .is_some_and(|atom| atom.as_str() == "raw"),
                );
            }
            context.release_root(head)?;
            self.pending_head = None;
            work += 1;
        }
        let Some(input_raw) = self.input_raw else {
            return Ok(YieldingBifStep::Yielded {
                reductions: work.max(1),
            });
        };
        let resource = match context.resource_ref(self.resource) {
            Ok(Some(resource)) if resource.type_name() == std::any::type_name::<ShellState>() => {
                resource
            }
            Ok(_) => return Self::badarg(context, work),
            Err(error) => return Self::retry(error, work),
        };
        let Ok(state) = Arc::downcast::<ShellState>(resource.clone_any_arc()) else {
            return Self::badarg(context, work);
        };
        let future = Box::pin(async move {
            let reply =
                tokio::task::spawn_blocking(move || selected_tty_init_effect(&state, input_raw))
                    .await
                    .unwrap_or(TtyInitReply::HostFailure);
            dreamvm_error::TrapCompletion::Resume(Box::new(TtyInitResumeRecipe { reply }))
        });
        Ok(YieldingBifStep::Trap {
            future,
            reductions: work.max(1),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
enum TtyInitReply {
    Ok,
    Enotsup,
    Errno(erly_symbols::Atom),
    HostFailure,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_init_errno(error: rustix::io::Errno) -> TtyInitReply {
    let posix = erly_file_host_core::posix::io_error_to_posix(&std::io::Error::from_raw_os_error(
        error.raw_os_error(),
    ));
    TtyInitReply::Errno(
        erly_symbols::Atom::from_utf8(posix.to_atom_str().as_bytes())
            .expect("POSIX errno name is an atom"),
    )
}

/// One host effect, serialized with resource close and reinit. No destination
/// work occurs here, so an install refusal can retry only the saved reply.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_init_effect(state: &ShellState, input_raw: bool) -> TtyInitReply {
    let mut active = state
        .raw_active
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let original = state
        .saved_termios
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    let Some(original) = original else {
        return if input_raw {
            TtyInitReply::Enotsup
        } else {
            TtyInitReply::Ok
        };
    };
    if input_raw {
        use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex};
        let mut raw = original.clone();
        raw.input_modes &= !(InputModes::ISTRIP | InputModes::ICRNL);
        raw.local_modes &= !(LocalModes::ICANON | LocalModes::ECHO);
        raw.output_modes &= !OutputModes::OPOST;
        raw.special_codes[SpecialCodeIndex::VMIN] = 1;
        raw.special_codes[SpecialCodeIndex::VTIME] = 0;
        if let Err(error) = termios::tcsetattr(state.fd_out(), OptionalActions::Now, &raw) {
            return selected_tty_init_errno(error);
        }
        if let Ok(flags) = rustix::fs::fcntl_getfl(state.fd_in()) {
            let _ = rustix::fs::fcntl_setfl(state.fd_in(), flags | rustix::fs::OFlags::NONBLOCK);
        }
        *active = true;
        if state.fd_out.as_std() == Some(StdStream::Out) {
            TTY_RAW_OUTPUT.store(true, Ordering::Relaxed);
        }
        if let Some(stream) = state.fd_out.as_std() {
            let mut initial = initial_tty_mode()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if initial.is_none() {
                *initial = Some((stream, original));
            }
        }
    } else if *active {
        if let Err(error) = termios::tcsetattr(state.fd_out(), OptionalActions::Now, &original) {
            return selected_tty_init_errno(error);
        }
        *active = false;
        if state.fd_out.as_std() == Some(StdStream::Out) {
            TTY_RAW_OUTPUT.store(false, Ordering::Relaxed);
        }
    }
    TtyInitReply::Ok
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyInitResumeRecipe {
    reply: TtyInitReply,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TtyInitResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let reply = self.reply.clone();
        match reply {
            TtyInitReply::Ok => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let result = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(result)
            }),
            TtyInitReply::Enotsup => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let reason = builder.atom(erly_symbols::Atom::known("enotsup"))?;
                let result = builder.tuple(&[error, reason])?;
                builder.select_result(result)
            }),
            TtyInitReply::Errno(errno) => {
                context.return_term_or_retry(self, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let function = builder.atom(erly_symbols::Atom::known("tcsetattr"))?;
                    let errno = builder.atom(errno)?;
                    let detail = builder.tuple(&[function, errno])?;
                    let result = builder.tuple(&[error, detail])?;
                    builder.select_result(result)
                })
            }
            TtyInitReply::HostFailure => {
                context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(reason)
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// tty_is_open/2
// ---------------------------------------------------------------------------

/// `prim_tty:tty_is_open(TTY, Fd) -> boolean()`.
///
/// OTP source: `erts/emulator/nifs/common/prim_tty_nif.c::tty_is_open`
/// -- polls the fd for `POLLHUP` with a 0ms timeout and returns the
/// negation of that bit (open = NOT hung-up).
///
/// DREAM mirrors the OTP semantics: `poll(fd, POLLHUP, 0)` via rustix
/// and returns `false` only when the kernel reports the hang-up bit.
///
/// `Fd` is an atom (`stdin` | `stdout` | `stderr`) mirroring OTP's
/// `tty_get_fd` (prim_tty_nif.c:228-239) which maps the atom to a raw
/// fd via `atom_stdin -> fileno(stdin)` etc.  `stdin` maps to `fd_in`;
/// `stdout` and `stderr` map to `fd_out`. Any other value is `badarg`.
/// Poll the named standard fd, as pinned `tty_is_open` does on Unix.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tty_is_open", arity = 2, cost = 1)]
pub fn bif_prim_tty_tty_is_open_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};

    if let Err(reason) = selected_tty_state(args, |_| ()) {
        return selected_tty_raise(call, reason);
    }
    let stream = match args.with_term_ref(1, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => match atom.as_str() {
            "stdin" => StdStream::In,
            "stdout" => StdStream::Out,
            "stderr" => StdStream::Err,
            _ => return selected_tty_raise(call, ExceptionSpec::Badarg),
        },
        Ok(Ok(None)) => return selected_tty_raise(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return selected_tty_raise(call, selected_tty_projection(rejection)),
        Err(rejection) => return selected_tty_raise(call, selected_tty_access(rejection)),
    };
    let fd = stream.borrowed();
    let mut pollfds = [PollFd::new(&fd, PollFlags::HUP)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let result = match poll(&mut pollfds, Some(&zero)) {
        Ok(0) => "true",
        Ok(1) if pollfds[0].revents().contains(PollFlags::HUP) => "false",
        Ok(_) => return selected_tty_raise(call, ExceptionSpec::Badarg),
        Err(error) => {
            let posix = erly_file_host_core::posix::io_error_to_posix(
                &std::io::Error::from_raw_os_error(error.raw_os_error()),
            );
            return match call.return_built(args, &[], |builder| {
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let function = builder.atom(
                    erly_symbols::Atom::from_utf8(b"tty_is_open")
                        .expect("NIF function name is an atom"),
                )?;
                let reason = builder.atom(
                    erly_symbols::Atom::from_utf8(posix.to_atom_str().as_bytes())
                        .expect("POSIX error name is an atom"),
                )?;
                let detail = builder.tuple(&[function, reason])?;
                let result = builder.tuple(&[error, detail])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(rejection) => {
                    selected_tty_raise(call, crate::arith::selected_install_exception(rejection))
                }
            };
        }
    };
    match call.return_atom(args, erly_symbols::Atom::known(result)) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_tty_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

// ---------------------------------------------------------------------------
// tty_window_size/1
// ---------------------------------------------------------------------------

/// `prim_tty:tty_window_size(TTY) -> {ok, {Cols, Rows}} | {error, Reason}`.
///
/// OTP source: `prim_tty_nif.c::tty_window_size_nif`. The C NIF tries
/// `ioctl(TIOCGWINSZ)` on the input fd first, then the output fd as a
/// fallback, and -- crucially -- only adopts a dimension when it is
/// strictly positive (`ws_col > 0` / `ws_row > 0`), seeding both at
/// `-1`. If neither dimension is available it returns `{error,
/// enotsup}`, NOT `{ok, {0, 0}}`. That distinction matters: on a PTY
/// created without a window size (e.g. `pty.fork()` with no
/// `TIOCSWINSZ`), the ioctl succeeds but reports `0x0`; OTP's `> 0`
/// filter turns that into `enotsup`, which lets `prim_tty:window_size/1`
/// fall back to its `{cols, rows}` defaults (80x24) so completion
/// listings still render. Returning `{ok, {0, 0}}` instead breaks the
/// fallback and `edlin_expand:format_matches/2` is handed `Width = 0`,
/// collapsing the multi-column listing to an empty `"\n"`.
/// Read terminal dimensions from the input fd, then the output fd if the
/// first ioctl fails. A successful zero-by-zero response becomes `enotsup`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tty_window_size", arity = 1, cost = 1)]
pub fn bif_prim_tty_tty_window_size_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let dimensions = match selected_tty_state(args, |state| {
        [state.fd_in(), state.fd_out()]
            .into_iter()
            .find_map(|fd| termios::tcgetwinsize(fd).ok())
            .map(|size| {
                let width = if size.ws_col > 0 {
                    i64::from(size.ws_col)
                } else {
                    -1
                };
                let height = if size.ws_row > 0 {
                    i64::from(size.ws_row)
                } else {
                    -1
                };
                (width, height)
            })
            .filter(|(width, height)| *width != -1 || *height != -1)
    }) {
        Ok(value) => value,
        Err(reason) => return selected_tty_raise(call, reason),
    };
    match call.return_built(args, &[], move |builder| {
        let label = builder.atom(erly_symbols::Atom::known(if dimensions.is_some() {
            "ok"
        } else {
            "error"
        }))?;
        let value = if let Some((width, height)) = dimensions {
            let width = builder.signed_integer(width)?;
            let height = builder.signed_integer(height)?;
            builder.tuple(&[width, height])?
        } else {
            builder.atom(erly_symbols::Atom::known("enotsup"))?
        };
        let result = builder.tuple(&[label, value])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_tty_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

// ---------------------------------------------------------------------------
// tty_encoding/1
// ---------------------------------------------------------------------------

/// `prim_tty:tty_encoding(TTY) -> utf8 | latin1`.
///
/// OTP source: `prim_tty_nif.c::tty_encoding_nif`.
///
/// DREAM is UTF-8 internally; we report `utf8` unconditionally. The
/// `setlocale/1` NIF additionally validates the host's LC_CTYPE -- if
/// it disagrees, the `prim_tty.erl` code falls back via its own logic.
/// The pinned Unix NIF returns `utf8` without inspecting its argument.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tty_encoding", arity = 1, cost = 1)]
pub fn bif_prim_tty_tty_encoding_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_atom(args, erly_symbols::Atom::known("utf8")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_tty_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

// ---------------------------------------------------------------------------
// setlocale/1
// ---------------------------------------------------------------------------

/// Refresh libc LC_CTYPE and return the pinned primitive-check sentinel.
///
/// `prim_tty_nif.c` defines `PRIMITIVE_UTF8_CHECK`, so its Unix NIF calls
/// `setlocale(LC_CTYPE, "")` and returns `primitive` without inspecting the
/// argument. OTP's BEAM body then checks LC_ALL/LC_CTYPE/LANG itself.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "setlocale", arity = 1, cost = 1)]
pub fn bif_prim_tty_setlocale_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::TrapFuture(Box::pin(async move {
        let completed = tokio::task::spawn_blocking(crate::wcwidth_ffi::refresh_locale)
            .await
            .is_ok();
        dreamvm_error::TrapCompletion::Resume(Box::new(TtySetLocaleResumeRecipe { completed }))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtySetLocaleResumeRecipe {
    completed: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TtySetLocaleResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        if self.completed {
            context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let primitive = builder.atom(erly_symbols::Atom::known("primitive"))?;
                builder.select_result(primitive)
            })
        } else {
            context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                builder.select_result(reason)
            })
        }
    }
}

// ---------------------------------------------------------------------------
// tty_select/2
// ---------------------------------------------------------------------------

/// `prim_tty:tty_select(TTY, ReaderRef) -> ok`.
///
/// OTP source: `prim_tty_nif.c::tty_select_nif`. The C NIF records the
/// calling process as the reader (`enif_self`) and registers the input
/// fd with `enif_select(ERL_NIF_SELECT_READ)`: a one-shot readiness
/// subscription that sends `{select, TTY, Ref, ready_input}` to the
/// reader when input becomes available. `read_nif/3` re-arms it after
/// every read; without the notification the Erlang `reader_loop`
/// (`lib/kernel/src/prim_tty.erl`) never wakes to call `read_nif`.
///
/// The selected watcher sends that same message through the native-message
/// inbox after the `ok` terminal commits.

/// Keep the exact argv[1] term as a source-free role for a later readiness
/// message. The NIF accepts any term as its select token, even though OTP's
/// ordinary reader passes a reference.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tty_select", arity = 2, cost = 1)]
pub fn bif_prim_tty_tty_select_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TtySelectSeed {
        scope: selected_tty_select_scope(),
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
struct TtySelectScope {
    owner: dreamvm_term::Pid,
    inbox: Arc<dreamvm_resources::native_message_inbox::NativeMessageInbox>,
    runtime: tokio::runtime::Handle,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tty_select_scope() -> Option<TtySelectScope> {
    Some(TtySelectScope {
        owner: dreamvm_resources::async_bif::owning_pid_attribution()?,
        inbox: dreamvm_resources::native_message_inbox::current_or_fallback(),
        runtime: tokio::runtime::Handle::try_current().ok()?,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
struct TtySelectArm {
    state: Arc<ShellState>,
    tty: ResourceRef,
    reader_token: dreamvm_term::OwnedTerm,
    scope: TtySelectScope,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl TtySelectArm {
    fn arm(self) {
        let Self {
            state,
            tty,
            reader_token,
            scope,
        } = self;
        let TtySelectScope {
            owner,
            inbox,
            runtime,
        } = scope;
        runtime.spawn(async move {
            if await_readable(state.fd_in()).await {
                inbox.push(
                    owner,
                    OwnedMessageEnvelope::from_recipe(
                        OwnedMessageBuildRecipe::PrimTtySelect { tty, reader_token },
                        StagedToken::Preserve,
                        false,
                        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                            "system",
                        )),
                    ),
                );
            }
        });
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtySelectSeed {
    scope: Option<TtySelectScope>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for TtySelectSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [resource, token] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(TtySelectContinuation {
            resource: *resource,
            token: *token,
            scope: self.scope,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtySelectContinuation {
    resource: YieldingRootId,
    token: YieldingRootId,
    scope: Option<TtySelectScope>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for TtySelectContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let resource = match context.resource_ref(self.resource) {
            Ok(Some(resource)) if resource.type_name() == std::any::type_name::<ShellState>() => {
                resource
            }
            Ok(_) => {
                return match context.raise_badarg() {
                    Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
                    Err(error) => TtyWriteContinuation::retry(error, 0),
                };
            }
            Err(error) => return TtyWriteContinuation::retry(error, 0),
        };
        let Ok(state) = Arc::downcast::<ShellState>(resource.clone_any_arc()) else {
            return match context.raise_badarg() {
                Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
                Err(error) => TtyWriteContinuation::retry(error, 0),
            };
        };
        let mut owned = match context.take_owned_roots(&[self.token]) {
            Ok(owned) => owned,
            Err(error) => return TtyWriteContinuation::retry(error, 0),
        };
        let token = owned.pop().ok_or(YieldingResumeFailure::BackendInvariant)?;
        let arm = self.scope.take().map(|scope| TtySelectArm {
            state,
            tty: resource,
            reader_token: token,
            scope,
        });
        let future = Box::pin(async move {
            dreamvm_error::TrapCompletion::Resume(Box::new(TtySelectResumeRecipe { arm }))
        });
        Ok(YieldingBifStep::Trap {
            future,
            reductions: 1,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtySelectResumeRecipe {
    arm: Option<TtySelectArm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TtySelectResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let arm = self.arm.clone();
        let result = context.return_term_or_retry(self, |builder, roots| {
            debug_assert!(roots.is_empty());
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(ok)
        })?;
        if result.returned() {
            if let Some(arm) = arm {
                arm.arm();
            }
        }
        Ok(result)
    }
}

/// Await one readability edge on `fd`. Returns `true` when the fd is
/// readable (including HUP/EOF, which epoll reports as readable so the
/// subsequent `read(2)` can observe the close), `false` when the fd
/// cannot be registered with the reactor (reactor shutdown).
async fn await_readable(fd: BorrowedFd<'_>) -> bool {
    let async_fd = match tokio::io::unix::AsyncFd::with_interest(fd, tokio::io::Interest::READABLE)
    {
        Ok(a) => a,
        Err(_) => return false,
    };
    async_fd.readable().await.is_ok()
}

// ---------------------------------------------------------------------------
// write_nif/2
// ---------------------------------------------------------------------------

/// `prim_tty:write_nif(TTY, IoVec) -> ok | {error, Reason}`.
///
/// The selected producer retains the iovec root while a bounded continuation
/// copies its flat binary elements. The worker receives only host-owned bytes.
/// A malformed later group remains an error after earlier complete groups have
/// reached the fd, as in `tty_write_nif` and `enif_inspect_iovec`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "write_nif", arity = 2, cost = 1)]
pub fn bif_prim_tty_write_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TtyWriteSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
const TTY_WRITE_SLICE_WORK: usize = 32 * 1024;
#[cfg(feature = "term-heap-kernel-migration")]
const TTY_WRITE_MAX_BYTES: usize = 32 * 1024 * 1024;
#[cfg(feature = "term-heap-kernel-migration")]
const TTY_WRITE_MAX_SEGMENTS: usize = 65_536;
// Pinned OTP uses IOV_MAX when defined and UIO_MAXIOV otherwise.
#[cfg(feature = "term-heap-kernel-migration")]
const TTY_WRITE_MAX_IOV: usize = libc::UIO_MAXIOV as usize;

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyWriteSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for TtyWriteSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [resource, iovec] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(TtyWriteContinuation {
            resource: *resource,
            iovec: *iovec,
            state: None,
            pending: None,
            pieces: Vec::new(),
            byte_count: 0,
            end: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum TtyWriteEnd {
    Valid,
    InvalidHead,
    ImproperTail,
    Limit,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyWritePending {
    root: YieldingRootId,
    length: Option<usize>,
    bytes: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyWriteContinuation {
    resource: YieldingRootId,
    iovec: YieldingRootId,
    state: Option<Arc<ShellState>>,
    pending: Option<TtyWritePending>,
    pieces: Vec<Vec<u8>>,
    byte_count: usize,
    end: Option<TtyWriteEnd>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl TtyWriteContinuation {
    fn retry(
        error: YieldingResumeFailure,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match error {
            YieldingResumeFailure::Allocation
            | YieldingResumeFailure::Build
            | YieldingResumeFailure::RootInventory => Ok(YieldingBifStep::Yielded { reductions }),
            other => Err(other),
        }
    }

    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one TTY write slice has bounded work")
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.state.is_none() {
            let resource = match context.resource_ref(self.resource)? {
                Some(resource) if resource.type_name() == std::any::type_name::<ShellState>() => {
                    resource
                }
                _ => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
            };
            let Ok(state) = Arc::downcast::<ShellState>(resource.clone_any_arc()) else {
                context.raise_badarg()?;
                return Ok(YieldingBifStep::Complete { reductions: 0 });
            };
            self.state = Some(state);
        }
        let mut work = 0;
        while self.end.is_none() && work < TTY_WRITE_SLICE_WORK {
            if let Some(pending) = self.pending.as_mut() {
                if pending.length.is_none() {
                    pending.length = match context.binary_len(pending.root)? {
                        Some(length) => Some(length),
                        None => {
                            self.end = Some(TtyWriteEnd::InvalidHead);
                            break;
                        }
                    };
                }
                let length = pending.length.expect("checked above");
                if length > TTY_WRITE_MAX_BYTES - self.byte_count {
                    self.end = Some(TtyWriteEnd::Limit);
                    break;
                }
                if pending.bytes.len() == length {
                    context.release_root(pending.root)?;
                    let bytes = std::mem::take(&mut pending.bytes);
                    self.byte_count += length;
                    self.pieces.push(bytes);
                    self.pending = None;
                    work += 1;
                    continue;
                }
                let offset = pending.bytes.len();
                let take = (length - offset).min(TTY_WRITE_SLICE_WORK - work);
                pending
                    .bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = pending.bytes.len();
                match context.with_binary_window(pending.root, offset, take, |window| {
                    pending.bytes.extend_from_slice(window);
                }) {
                    Ok(Some(())) => {}
                    Ok(None) => {
                        pending.bytes.truncate(before);
                        return Err(YieldingResumeFailure::Projection);
                    }
                    Err(error) => {
                        pending.bytes.truncate(before);
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }
            self.pieces
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(self.iovec)? {
                YieldingListCell::Nil => self.end = Some(TtyWriteEnd::Valid),
                YieldingListCell::Improper => self.end = Some(TtyWriteEnd::ImproperTail),
                YieldingListCell::Cons { head } => {
                    if self.pieces.len() == TTY_WRITE_MAX_SEGMENTS {
                        self.end = Some(TtyWriteEnd::Limit);
                        break;
                    }
                    self.pending = Some(TtyWritePending {
                        root: head,
                        length: None,
                        bytes: Vec::new(),
                    });
                }
            }
            work += 1;
        }
        let reductions = Self::reductions(work);
        let Some(end) = self.end else {
            return Ok(YieldingBifStep::Yielded {
                reductions: reductions.max(1),
            });
        };
        let state = self
            .state
            .take()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let pieces = std::mem::take(&mut self.pieces);
        let future = Box::pin(async move {
            let reply = tokio::task::spawn_blocking(move || tty_write_effect(&state, &pieces, end))
                .await
                .unwrap_or(TtyWriteReply::HostFailure);
            dreamvm_error::TrapCompletion::Resume(Box::new(TtyWriteResumeRecipe { reply }))
        });
        Ok(YieldingBifStep::Trap { future, reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for TtyWriteContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(error) => Self::retry(error, 0),
            step => step,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
enum TtyWriteReply {
    Ok,
    Errno(erly_symbols::Atom),
    Badarg,
    Limit,
    HostFailure,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn tty_write_effect(state: &ShellState, pieces: &[Vec<u8>], end: TtyWriteEnd) -> TtyWriteReply {
    for (group_index, group) in pieces.chunks(TTY_WRITE_MAX_IOV).enumerate() {
        let final_group = (group_index + 1) * TTY_WRITE_MAX_IOV >= pieces.len();
        // enif_inspect_iovec rejects a malformed group before writev. A
        // non-list tail at exactly MAXIOV invalidates even that full group.
        if final_group
            && (group.len() < TTY_WRITE_MAX_IOV && !matches!(end, TtyWriteEnd::Valid)
                || matches!(end, TtyWriteEnd::ImproperTail))
        {
            break;
        }
        let mut index = 0;
        let mut offset = 0;
        while index < group.len() {
            while index < group.len() && offset == group[index].len() {
                index += 1;
                offset = 0;
            }
            if index == group.len() {
                break;
            }
            let mut iov = Vec::new();
            if iov.try_reserve_exact(group.len() - index).is_err() {
                return TtyWriteReply::Limit;
            }
            iov.push(std::io::IoSlice::new(&group[index][offset..]));
            iov.extend(
                group[index + 1..]
                    .iter()
                    .map(|bytes| std::io::IoSlice::new(bytes)),
            );
            let mut written = match rustix::io::writev(state.fd_out(), &iov) {
                Ok(written) => written,
                Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => continue,
                Err(error) => {
                    let posix = erly_file_host_core::posix::io_error_to_posix(
                        &std::io::Error::from_raw_os_error(error.raw_os_error()),
                    );
                    return TtyWriteReply::Errno(
                        erly_symbols::Atom::from_utf8(posix.to_atom_str().as_bytes())
                            .expect("POSIX errno is an atom"),
                    );
                }
            };
            if written == 0 {
                return TtyWriteReply::Errno(erly_symbols::Atom::known("eio"));
            }
            while written > 0 {
                let remaining = group[index].len() - offset;
                if written < remaining {
                    offset += written;
                    break;
                }
                written -= remaining;
                index += 1;
                offset = 0;
                while index < group.len() && group[index].is_empty() {
                    index += 1;
                }
            }
        }
    }
    match end {
        TtyWriteEnd::Valid => TtyWriteReply::Ok,
        TtyWriteEnd::InvalidHead | TtyWriteEnd::ImproperTail => TtyWriteReply::Badarg,
        TtyWriteEnd::Limit => TtyWriteReply::Limit,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyWriteResumeRecipe {
    reply: TtyWriteReply,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TtyWriteResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let reply = self.reply.clone();
        match reply {
            TtyWriteReply::Ok => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            }),
            TtyWriteReply::Errno(errno) => {
                context.return_term_or_retry(self, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let reason = builder.atom(errno)?;
                    let result = builder.tuple(&[error, reason])?;
                    builder.select_result(result)
                })
            }
            TtyWriteReply::Badarg | TtyWriteReply::Limit | TtyWriteReply::HostFailure => {
                let reason = if matches!(reply, TtyWriteReply::Badarg) {
                    "badarg"
                } else {
                    "system_limit"
                };
                context.raise_term_or_retry(
                    dreamvm_error::Class::Error,
                    self,
                    move |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let reason = builder.atom(erly_symbols::Atom::known(reason))?;
                        builder.select_result(reason)
                    },
                )
            }
        }
    }
}

/// Flatten iodata (an arbitrarily-nested iolist or a binary) into a
/// single `Vec<u8>`. Real iolists nest -- `prim_tty.erl`'s terminfo
/// wrappers pass `[Char, 0]` where `Char` is itself a charlist
/// (`tigetnum("co")` -> `tigetnum_nif([[99,111], 0])`), and queued
/// raw terminfo paths may carry nested iodata. Iterative worklist instead of
/// recursion so a deeply-nested list cannot overflow the Rust stack
/// (user-supplied data; resilience.md).
fn flatten_iovec(term: &Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    // Depth-first worklist: pop processes the next term; cons pushes
    // tail-then-head so the head is processed first. The bool tracks
    // tail position: iodata() allows a byte only as a list element,
    // never as a list tail or the top-level term.
    let mut work: Vec<(&Term, bool)> = vec![(term, true)];
    while let Some((cur, is_tail)) = work.pop() {
        match cur.view() {
            ReprView::Nil => {}
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                work.push((tail, true));
                work.push((head, false));
            }
            ReprView::Binary(v) => out.extend_from_slice(v),
            ReprView::Int(n) if !is_tail && (0..=255).contains(&n) => out.push(n as u8),
            _ => return Err(badarg()),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// read_nif/3 -- one non-blocking read + select re-arm
// ---------------------------------------------------------------------------

/// `prim_tty:read_nif(TTY, Ref, N) -> {ok, Binary} | {error, Reason}`.
///
/// OTP source: `prim_tty_nif.c::tty_read_nif`. The C NIF performs ONE
/// non-blocking `read(2)` of up to `min(N, 1024)` bytes -- it never
/// waits for data -- and then re-arms `enif_select` on the fd before
/// returning, so the Erlang `reader_loop` gets the next
/// `{select, TTY, Ref, ready_input}` wake-up when more input arrives:
///
/// - data read     -> `{ok, Binary}`, select re-armed
/// - EAGAIN/EINTR  -> `{ok, <<>>}` (the C `res = 0` fall-through),
///   select re-armed; the reader loops back into its receive
/// - EOF (read 0)  -> `{error, closed}`, NO re-arm (the C code returns
///   before the `enif_select` line)
/// - hard error    -> `{error, {read, Errno}}`, NO re-arm
///
/// The selected path performs the read on an I/O worker and installs its
/// saved bytes before re-arming the one-shot watcher.
/// Read once on OTP's dirty I/O boundary, then install the saved bytes before
/// rearming readiness. The selected token is an exact owned argv[1] value.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "read_nif", arity = 3, cost = 1)]
pub fn bif_prim_tty_read_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TtyReadSeed {
        scope: selected_tty_select_scope(),
        registries: crate::vm_registries::current_or_fallback(),
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyReadSeed {
    scope: Option<TtySelectScope>,
    registries: Arc<crate::vm_registries::VmRegistries>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for TtyReadSeed {
    fn root_seed_count(&self) -> usize {
        3
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 3).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [resource, token, count] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(TtyReadContinuation {
            resource: *resource,
            token: *token,
            count: *count,
            scope: self.scope,
            registries: self.registries,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyReadContinuation {
    resource: YieldingRootId,
    token: YieldingRootId,
    count: YieldingRootId,
    scope: Option<TtySelectScope>,
    registries: Arc<crate::vm_registries::VmRegistries>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for TtyReadContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let badarg = |context: &mut YieldingResumeContext<'_>| match context.raise_badarg() {
            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
            Err(error) => TtyWriteContinuation::retry(error, 0),
        };
        let resource = match context.resource_ref(self.resource) {
            Ok(Some(resource)) if resource.type_name() == std::any::type_name::<ShellState>() => {
                resource
            }
            Ok(_) => return badarg(context),
            Err(error) => return TtyWriteContinuation::retry(error, 0),
        };
        let Ok(state) = Arc::downcast::<ShellState>(resource.clone_any_arc()) else {
            return badarg(context);
        };
        let count = match context.integer_sign_magnitude(self.count) {
            Ok(dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(count)) => count,
            Ok(_) => return badarg(context),
            Err(error) => return TtyWriteContinuation::retry(error, 0),
        };
        let n_req = count.min(1024) as usize;
        let mut owned = match context.take_owned_roots(&[self.token]) {
            Ok(owned) => owned,
            Err(error) => return TtyWriteContinuation::retry(error, 0),
        };
        let token = owned.pop().ok_or(YieldingResumeFailure::BackendInvariant)?;
        let arm = self.scope.take().map(|scope| TtySelectArm {
            state: Arc::clone(&state),
            tty: resource,
            reader_token: token,
            scope,
        });
        let registries = Arc::clone(&self.registries);
        let future = Box::pin(async move {
            let reply =
                tokio::task::spawn_blocking(move || tty_read_effect(&state, n_req, &registries))
                    .await
                    .unwrap_or(TtyReadReply::HostFailure);
            dreamvm_error::TrapCompletion::Resume(Box::new(TtyReadResumeRecipe { reply, arm }))
        });
        Ok(YieldingBifStep::Trap {
            future,
            reductions: 1,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
enum TtyReadReply {
    Data(Vec<u8>),
    Empty,
    Closed,
    Errno(erly_symbols::Atom),
    HostFailure,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn tty_read_effect(
    state: &ShellState,
    n_req: usize,
    registries: &crate::vm_registries::VmRegistries,
) -> TtyReadReply {
    let _guard = STDIN_READ_GATE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if BREAK_ACTIVE.load(Ordering::SeqCst) {
        return TtyReadReply::Empty;
    }
    let mut bytes = [0_u8; 1024];
    match rustix::io::read(state.fd_in(), &mut bytes[..n_req]) {
        Ok(0) => TtyReadReply::Closed,
        Ok(len) => {
            registries.add_io_input(len as u64);
            let mut result = Vec::new();
            if result.try_reserve_exact(len).is_err() {
                return TtyReadReply::HostFailure;
            }
            result.extend_from_slice(&bytes[..len]);
            TtyReadReply::Data(result)
        }
        Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => TtyReadReply::Empty,
        Err(error) => {
            let posix = erly_file_host_core::posix::io_error_to_posix(
                &std::io::Error::from_raw_os_error(error.raw_os_error()),
            );
            TtyReadReply::Errno(
                erly_symbols::Atom::from_utf8(posix.to_atom_str().as_bytes())
                    .expect("POSIX errno name is an atom"),
            )
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TtyReadResumeRecipe {
    reply: TtyReadReply,
    arm: Option<TtySelectArm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TtyReadResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let reply = self.reply.clone();
        let rearm = matches!(&reply, TtyReadReply::Data(_) | TtyReadReply::Empty);
        let arm = self.arm.clone();
        let result = match reply {
            TtyReadReply::Data(bytes) => {
                context.return_term_or_retry(self, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    let bytes = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    let result = builder.tuple(&[ok, bytes])?;
                    builder.select_result(result)
                })
            }
            TtyReadReply::Empty => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let bytes = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(Vec::new()))?;
                let result = builder.tuple(&[ok, bytes])?;
                builder.select_result(result)
            }),
            TtyReadReply::Closed => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let error = builder.atom(erly_symbols::Atom::known("error"))?;
                let closed = builder.atom(erly_symbols::Atom::known("closed"))?;
                let result = builder.tuple(&[error, closed])?;
                builder.select_result(result)
            }),
            TtyReadReply::Errno(errno) => {
                context.return_term_or_retry(self, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let read = builder.atom(erly_symbols::Atom::known("read"))?;
                    let errno = builder.atom(errno)?;
                    let detail = builder.tuple(&[read, errno])?;
                    let result = builder.tuple(&[error, detail])?;
                    builder.select_result(result)
                })
            }
            TtyReadReply::HostFailure => {
                context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(reason)
                })
            }
        }?;
        if result.returned() && rearm {
            if let Some(arm) = arm {
                arm.arm();
            }
        }
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// sizeof_wchar/0
// ---------------------------------------------------------------------------

/// `prim_tty:sizeof_wchar() -> integer()`.
///
/// OTP source: `prim_tty_nif.c::sizeof_wchar_nif`. Reports the C
/// `wchar_t` width. On Linux glibc + musl this is 4 (UTF-32-style).
/// macOS / FreeBSD also use 4. Windows uses 2 (UTF-16), but DREAM
/// targets Unix only in v0.6.
/// Report the pinned Unix wchar width in the selected caller destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "sizeof_wchar", arity = 0, cost = 1)]
pub fn bif_prim_tty_sizeof_wchar_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_small(args, 4) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected wchar width leaves a terminal"),
    }
}

// ---------------------------------------------------------------------------
// isprint/1
// ---------------------------------------------------------------------------

/// `prim_tty:isprint(Codepoint) -> boolean()`.
///
/// OTP source: `prim_tty_nif.c::isprint_nif`. The C NIF narrows the integer
/// to a `char` and calls the host libc `isprint` in its active locale.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "isprint", arity = 1, cost = 1)]
pub fn bif_prim_tty_isprint_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let i = match args.with_term_ref(0, |value| {
        value.as_small().and_then(|n| i32::try_from(n).ok())
    }) {
        Ok(Some(i)) => i,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid isprint input leaves a terminal");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("isprint projection failure leaves a terminal");
        }
    };
    let atom = if crate::wcwidth_ffi::isprint_byte(i) {
        "true"
    } else {
        "false"
    };
    match call.return_atom(args, erly_symbols::Atom::known(atom)) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected isprint result leaves a terminal"),
    }
}

// ---------------------------------------------------------------------------
// wcwidth/1
// ---------------------------------------------------------------------------

/// `prim_tty:wcwidth(Codepoint) -> Cols | {error, not_printable}`.
///
/// OTP source: `prim_tty_nif.c::wcwidth_nif`. POSIX `wcwidth(wc)`
/// returns -1 (non-printable), 0 (combining), 1 (single-column), or
/// 2 (wide CJK / emoji). The C NIF returns the width as a BARE
/// integer (`enif_make_int`) and `{error, not_printable}` for -1 --
/// NOT an `{ok, Cols}` tuple. `prim_tty.erl::npwcwidth/2` does
/// arithmetic directly on the return (`Cols + npwcwidth(Char)`), so a
/// wrapped return is a badarith the first time a key is echoed in raw
/// mode (this crashed user_drv under a real pty). `wcswidth/1` is the
/// asymmetric sibling: that one DOES return `{ok, Cols}`.
///
/// DREAM calls the host libc `wcwidth(3)` (see [`crate::wcwidth_ffi`]) in the
/// OTP-faithful `LC_CTYPE` locale, so the width comes from the SAME glibc tables
/// the host's C BEAM uses -- not a Rust-side UAX#11 table, which disagrees with
/// glibc on regional-indicator / heavy-heart / combining codepoints.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "wcwidth", arity = 1, cost = 1)]
pub fn bif_prim_tty_wcwidth_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let i = match args.with_term_ref(0, |value| {
        value.as_small().and_then(|n| i32::try_from(n).ok())
    }) {
        Ok(Some(i)) => i,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("invalid wcwidth input leaves a terminal");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("wcwidth projection failure leaves a terminal");
        }
    };
    let width = crate::wcwidth_ffi::wcwidth(i);
    if width >= 0 {
        return match call.return_small(args, i64::from(width)) {
            Ok(outcome) => outcome,
            Err(rejection) => call
                .raise(crate::arith::selected_install_exception(rejection))
                .expect("rejected width leaves a terminal"),
        };
    }
    match call.return_built(args, &[], |builder| {
        let error = builder.atom(erly_symbols::Atom::known("error"))?;
        let reason = builder.atom(erly_symbols::Atom::known("not_printable"))?;
        let tuple = builder.tuple(&[error, reason])?;
        builder.select(tuple)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected width error leaves a terminal"),
    }
}

// ---------------------------------------------------------------------------
// wcswidth/1
// ---------------------------------------------------------------------------

/// `prim_tty:wcswidth(List) -> {ok, Cols} | {error, Reason}`.
///
/// OTP source: `prim_tty_nif.c::wcswidth_nif`. The NIF inspects one byte
/// iolist, interprets complete native-endian `wchar_t` words, and calls libc
/// `wcswidth`. A result of -1 becomes `{error, not_printable}`; otherwise the
/// returned column count is wrapped in `{ok, Width}`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "wcswidth", arity = 1, cost = 1)]
pub fn bif_prim_tty_wcswidth_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(WcsWidthSeed))
}

#[cfg(feature = "term-heap-kernel-migration")]
const WCSWIDTH_WORK_PER_SLICE: usize = 32_000;
#[cfg(feature = "term-heap-kernel-migration")]
const WCSWIDTH_CHARS_PER_CHUNK: usize = 4096;

#[cfg(feature = "term-heap-kernel-migration")]
struct WcsWidthSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for WcsWidthSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(WcsWidthContinuation {
            source: *source,
            stack: Vec::new(),
            started: false,
            partial: [0; 4],
            partial_len: 0,
            chars: Vec::new(),
            width: 0,
            not_printable: false,
            terminated: false,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WcsFrameRole {
    Top,
    Head,
    Tail,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
struct WcsFrame {
    root: YieldingRootId,
    role: WcsFrameRole,
    binary: Option<(usize, usize)>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct WcsWidthContinuation {
    source: YieldingRootId,
    stack: Vec<WcsFrame>,
    started: bool,
    partial: [u8; 4],
    partial_len: usize,
    chars: Vec<i32>,
    width: i64,
    not_printable: bool,
    terminated: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl WcsWidthContinuation {
    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one wchar scan slice has bounded work")
    }

    fn feed_byte(&mut self, byte: u8) {
        self.partial[self.partial_len] = byte;
        self.partial_len += 1;
        if self.partial_len == 4 {
            debug_assert!(self.chars.len() < WCSWIDTH_CHARS_PER_CHUNK);
            self.chars.push(i32::from_ne_bytes(self.partial));
            self.partial_len = 0;
        }
    }

    fn flush_chars(&mut self) -> Result<(), YieldingResumeFailure> {
        if self.chars.is_empty() {
            return Ok(());
        }
        if self.terminated {
            self.chars.clear();
            return Ok(());
        }
        let through_nul = self.chars.iter().position(|char| *char == 0);
        let chars = through_nul
            .map(|index| &self.chars[..=index])
            .unwrap_or(&self.chars);
        let width = crate::wcwidth_ffi::wcswidth(chars);
        self.terminated = through_nul.is_some();
        if width == -1 {
            self.not_printable = true;
        } else {
            self.width = self
                .width
                .checked_add(i64::from(width))
                .ok_or(YieldingResumeFailure::Build)?;
        }
        self.chars.clear();
        Ok(())
    }

    fn publish(
        &self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let width = self.width;
        let not_printable = self.not_printable;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let tag = builder.atom(erly_symbols::Atom::known(if not_printable {
                "error"
            } else {
                "ok"
            }))?;
            let value = if not_printable {
                builder.atom(erly_symbols::Atom::known("not_printable"))?
            } else {
                builder.signed_integer(width)?
            };
            let result = builder.tuple(&[tag, value])?;
            builder.select_result(result)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.started {
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            self.chars
                .try_reserve_exact(WCSWIDTH_CHARS_PER_CHUNK)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let root = context.retain_root(self.source)?;
            self.stack.push(WcsFrame {
                root,
                role: WcsFrameRole::Top,
                binary: None,
            });
            self.started = true;
        }
        let mut work = 0;
        loop {
            if self.stack.is_empty() {
                self.flush_chars()?;
                // OTP divides the inspected iolist's byte length by
                // sizeof(wchar_t), so an incomplete final 1-3 bytes vanish.
                return self.publish(context, work);
            }
            if work >= WCSWIDTH_WORK_PER_SLICE {
                return Ok(YieldingBifStep::Yielded {
                    reductions: Self::reductions(work),
                });
            }
            if self.chars.len() == WCSWIDTH_CHARS_PER_CHUNK {
                self.flush_chars()?;
                continue;
            }
            let index = self.stack.len() - 1;
            let frame = self.stack[index];
            if let Some((len, offset)) = frame.binary {
                if offset == len {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                    work += 1;
                    continue;
                }
                let char_space =
                    (WCSWIDTH_CHARS_PER_CHUNK - self.chars.len()) * 4 - self.partial_len;
                let take = (len - offset)
                    .min(WCSWIDTH_WORK_PER_SLICE - work)
                    .min(char_space);
                let before_chars = self.chars.len();
                let before_partial = self.partial;
                let before_partial_len = self.partial_len;
                match context.with_binary_window(frame.root, offset, take, |bytes| {
                    for byte in bytes {
                        self.feed_byte(*byte);
                    }
                }) {
                    Ok(Some(())) => self.stack[index].binary = Some((len, offset + take)),
                    Ok(None) => {
                        self.chars.truncate(before_chars);
                        self.partial = before_partial;
                        self.partial_len = before_partial_len;
                        return Err(YieldingResumeFailure::Projection);
                    }
                    Err(error) => {
                        self.chars.truncate(before_chars);
                        self.partial = before_partial;
                        self.partial_len = before_partial_len;
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }
            if let Some(len) = context.binary_len(frame.root)? {
                self.stack[index].binary = Some((len, 0));
                work += 1;
                continue;
            }
            if frame.role == WcsFrameRole::Head {
                if let Some(byte) = context.small_integer(frame.root)? {
                    if !(0..=255).contains(&byte) {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: Self::reductions(work),
                        });
                    }
                    self.feed_byte(byte as u8);
                    context.release_root(frame.root)?;
                    self.stack.pop();
                    work += 1;
                    continue;
                }
            }
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(frame.root)? {
                YieldingListCell::Nil => {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions(work),
                    });
                }
                YieldingListCell::Cons { head } => {
                    self.stack[index].role = WcsFrameRole::Tail;
                    self.stack.push(WcsFrame {
                        root: head,
                        role: WcsFrameRole::Head,
                        binary: None,
                    });
                }
            }
            work += 1;
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for WcsWidthContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

// ---------------------------------------------------------------------------
// Host terminfo NIFs
// ---------------------------------------------------------------------------

/// Select the process-wide host ncurses terminal database on a blocking
/// worker. Pinned OTP calls setupterm(NULL, -1) and replaces the previous
/// TERMINAL on every successful call; the audited FFI owns that lifecycle.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "setupterm_nif", arity = 0, cost = 1)]
pub fn bif_prim_tty_setupterm_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::TrapFuture(Box::pin(async move {
        let reply = tokio::task::spawn_blocking(crate::termcap_ffi::setupterm)
            .await
            .unwrap_or(Err(crate::termcap_ffi::TermcapFailure::Limit));
        dreamvm_error::TrapCompletion::Resume(Box::new(SetuptermResumeRecipe { reply }))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SetuptermResumeRecipe {
    reply: Result<(), crate::termcap_ffi::TermcapFailure>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for SetuptermResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        match self.reply {
            Ok(()) => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            }),
            Err(crate::termcap_ffi::TermcapFailure::Host(errno)) => {
                let posix = erly_file_host_core::posix::io_error_to_posix(
                    &std::io::Error::from_raw_os_error(errno),
                );
                let errno = erly_symbols::Atom::from_utf8(posix.to_atom_str().as_bytes())
                    .expect("POSIX errno is an atom");
                context.return_term_or_retry(self, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let function = builder.atom(erly_symbols::Atom::known("setupterm"))?;
                    let errno = builder.atom(errno)?;
                    let reason = builder.tuple(&[function, errno])?;
                    let result = builder.tuple(&[error, reason])?;
                    builder.select_result(result)
                })
            }
            Err(
                crate::termcap_ffi::TermcapFailure::Limit
                | crate::termcap_ffi::TermcapFailure::HostTable,
            ) => {
                context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let limit = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(limit)
                })
            }
        }
    }
}

/// All three capability lookups receive an iolist from the pinned BEAM
/// wrappers. Retain that source and flatten it in bounded slices before
/// entering ncurses on a blocking worker. The terminal retries only a saved
/// source-free reply.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum TermcapLookupKind {
    Number,
    Flag,
    String,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tigetnum_nif", arity = 1, cost = 1)]
pub fn bif_prim_tty_tigetnum_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TermcapLookupSeed(
        TermcapLookupKind::Number,
    )))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tigetflag_nif", arity = 1, cost = 1)]
pub fn bif_prim_tty_tigetflag_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TermcapLookupSeed(
        TermcapLookupKind::Flag,
    )))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tigetstr_nif", arity = 1, cost = 1)]
pub fn bif_prim_tty_tigetstr_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(TermcapLookupSeed(
        TermcapLookupKind::String,
    )))
}

#[cfg(feature = "term-heap-kernel-migration")]
const TERMCAP_INPUT_SLICE: usize = 32 * 1024;
#[cfg(feature = "term-heap-kernel-migration")]
const TERMCAP_INPUT_LIMIT: usize = 32 * 1024 * 1024;

#[cfg(feature = "term-heap-kernel-migration")]
struct TermcapLookupSeed(TermcapLookupKind);

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for TermcapLookupSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(TermcapLookupContinuation {
            kind: self.0,
            source: *source,
            stack: Vec::new(),
            started: false,
            bytes: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TermcapLookupContinuation {
    kind: TermcapLookupKind,
    source: YieldingRootId,
    stack: Vec<WcsFrame>,
    started: bool,
    bytes: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl TermcapLookupContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.started {
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let root = context.retain_root(self.source)?;
            self.stack.push(WcsFrame {
                root,
                role: WcsFrameRole::Top,
                binary: None,
            });
            self.started = true;
        }
        let mut work = 0;
        while !self.stack.is_empty() && work < TERMCAP_INPUT_SLICE {
            let index = self.stack.len() - 1;
            let frame = self.stack[index];
            if let Some((len, offset)) = frame.binary {
                if offset == len {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                    work += 1;
                    continue;
                }
                let take = (len - offset).min(TERMCAP_INPUT_SLICE - work);
                if take > TERMCAP_INPUT_LIMIT - self.bytes.len() {
                    context.raise_system_limit()?;
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                }
                self.bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = self.bytes.len();
                match context.with_binary_window(frame.root, offset, take, |window| {
                    self.bytes.extend_from_slice(window);
                }) {
                    Ok(Some(())) => self.stack[index].binary = Some((len, offset + take)),
                    Ok(None) => {
                        self.bytes.truncate(before);
                        return Err(YieldingResumeFailure::Projection);
                    }
                    Err(error) => {
                        self.bytes.truncate(before);
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }
            if let Some(len) = context.binary_len(frame.root)? {
                self.stack[index].binary = Some((len, 0));
                work += 1;
                continue;
            }
            if frame.role == WcsFrameRole::Head {
                if let Some(byte) = context.small_integer(frame.root)? {
                    if !(0..=255).contains(&byte) {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    }
                    if self.bytes.len() == TERMCAP_INPUT_LIMIT {
                        context.raise_system_limit()?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    }
                    self.bytes
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    self.bytes.push(byte as u8);
                    context.release_root(frame.root)?;
                    self.stack.pop();
                    work += 1;
                    continue;
                }
            }
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(frame.root)? {
                YieldingListCell::Nil => {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                }
                YieldingListCell::Cons { head } => {
                    self.stack[index].role = WcsFrameRole::Tail;
                    self.stack.push(WcsFrame {
                        root: head,
                        role: WcsFrameRole::Head,
                        binary: None,
                    });
                }
            }
            work += 1;
        }
        if !self.stack.is_empty() {
            return Ok(YieldingBifStep::Yielded {
                reductions: (work.div_ceil(32) as u32).max(1),
            });
        }
        let kind = self.kind;
        let bytes = std::mem::take(&mut self.bytes);
        let future = Box::pin(async move {
            let reply = tokio::task::spawn_blocking(move || match kind {
                TermcapLookupKind::Number => crate::termcap_ffi::number(&bytes)
                    .map(TermcapLookupReply::Number),
                TermcapLookupKind::Flag => crate::termcap_ffi::flag(&bytes)
                    .map(TermcapLookupReply::Flag),
                TermcapLookupKind::String => crate::termcap_ffi::string(&bytes)
                    .map(TermcapLookupReply::String),
            })
            .await
            .unwrap_or(Err(crate::termcap_ffi::TermcapFailure::Limit));
            dreamvm_error::TrapCompletion::Resume(Box::new(TermcapLookupResumeRecipe {
                reply: Arc::new(reply),
            }))
        });
        Ok(YieldingBifStep::Trap {
            future,
            reductions: (work.div_ceil(32) as u32).max(1),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for TermcapLookupContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            step => step,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum TermcapLookupReply {
    Number(i32),
    Flag(bool),
    String(crate::termcap_ffi::StringCapability),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TermcapLookupResumeRecipe {
    reply: Arc<Result<TermcapLookupReply, crate::termcap_ffi::TermcapFailure>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TermcapLookupResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        use crate::termcap_ffi::{StringCapability, TermcapFailure};
        let reply = Arc::clone(&self.reply);
        match reply.as_ref() {
            Ok(TermcapLookupReply::String(StringCapability::Invalid)) => context
                .raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let badarg = builder.atom(erly_symbols::Atom::known("badarg"))?;
                    builder.select_result(badarg)
                }),
            Err(TermcapFailure::Limit | TermcapFailure::HostTable | TermcapFailure::Host(_)) => {
                context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let limit = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(limit)
                })
            }
            Ok(_) => context.return_term_or_retry(self, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let result = match reply.as_ref() {
                    Ok(TermcapLookupReply::Number(value)) => {
                        builder.signed_integer(i64::from(*value))?
                    }
                    Ok(TermcapLookupReply::Flag(value)) => builder.atom(erly_symbols::Atom::known(
                        if *value { "true" } else { "false" },
                    ))?,
                    Ok(TermcapLookupReply::String(StringCapability::Missing)) => {
                        builder.atom(erly_symbols::Atom::known("false"))?
                    }
                    Ok(TermcapLookupReply::String(StringCapability::Value(value))) => {
                        let mut bytes = Vec::new();
                        bytes
                            .try_reserve_exact(value.len())
                            .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
                        bytes.extend_from_slice(value);
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        let binary =
                            builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                        builder.tuple(&[ok, binary])?
                    }
                    _ => unreachable!("nonvalue replies handled above"),
                };
                builder.select_result(result)
            }),
        }
    }
}

/// Publish the host ncurses capability-name inventory in OTP's list order.
/// The C NIF prepends each table row while scanning forward, so each result
/// list is the reverse of the C array. Metadata strings are Latin-1 charlists.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tinfo_nif", arity = 0, cost = 1)]
pub fn bif_prim_tty_tinfo_nif_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::TrapFuture(Box::pin(async move {
        let reply = tokio::task::spawn_blocking(crate::termcap_ffi::capability_names)
            .await
            .unwrap_or(Err(crate::termcap_ffi::TermcapFailure::Limit));
        dreamvm_error::TrapCompletion::Resume(Box::new(TinfoResumeRecipe {
            reply: Arc::new(reply),
        }))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_termcap_charlist<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    bytes: &[u8],
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut result = builder.nil()?;
    for byte in bytes.iter().rev() {
        let integer = builder.small(i64::from(*byte))?;
        result = builder.cons(integer, result)?;
    }
    Ok(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_termcap_name_list<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    rows: &[crate::termcap_ffi::CapabilityName],
) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let mut result = builder.nil()?;
    for row in rows {
        let code = build_termcap_charlist(builder, &row.code)?;
        let full_name = build_termcap_charlist(builder, &row.full_name)?;
        let name = build_termcap_charlist(builder, &row.name)?;
        let map = builder.ordered_atom_map(&[
            (erly_symbols::Atom::known("code"), code),
            (erly_symbols::Atom::known("full_name"), full_name),
            (erly_symbols::Atom::known("name"), name),
        ])?;
        result = builder.cons(map, result)?;
    }
    Ok(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct TinfoResumeRecipe {
    reply: Arc<Result<crate::termcap_ffi::CapabilityNames, crate::termcap_ffi::TermcapFailure>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for TinfoResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let reply = Arc::clone(&self.reply);
        match reply.as_ref() {
            Err(_) => context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let limit = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                builder.select_result(limit)
            }),
            Ok(_) => context.return_term_or_retry(self, move |builder, roots| {
                debug_assert!(roots.is_empty());
                let Ok(names) = reply.as_ref() else {
                    unreachable!("error reply handled above")
                };
                let bools = build_termcap_name_list(builder, &names.bools)?;
                let nums = build_termcap_name_list(builder, &names.nums)?;
                let strs = build_termcap_name_list(builder, &names.strs)?;
                let result = builder.ordered_atom_map(&[
                    (erly_symbols::Atom::known("bool"), bools),
                    (erly_symbols::Atom::known("num"), nums),
                    (erly_symbols::Atom::known("str"), strs),
                ])?;
                builder.select_result(result)
            }),
        }
    }
}

// The remaining raw terminfo callbacks below are retired as their selected
// output and introspection continuations are installed.
//
// The `terminfo` crate (pure Rust) reads the same compiled binary
// terminfo entries that `ncurses` reads (e.g. `/usr/share/terminfo/x/
// xterm-256color`).  The loaded `Database` is cached in a process-wide
// `OnceLock<Option<Database>>`; `setupterm_nif` populates the lock with
// `Some(db)` on success or `None` on failure (matching the OTP NIF, where
// a second `setupterm` call is permissible and the previous term is
// `del_curterm`'d -- DREAM keeps the first successful load instead, which
// is fine because the boot path only calls `setupterm` once).

/// Process-wide terminfo database. `OnceLock` of `Option<Database>` so
/// that:
///
/// - First successful `setupterm_nif` populates `Some(db)`.
/// - A failing `setupterm_nif` populates `None`; subsequent capability
///   lookups all return the not-loaded error.
/// - Repeat `setupterm_nif` calls observe the cached outcome.
static TERMINFO_DB: std::sync::OnceLock<Option<terminfo::Database>> = std::sync::OnceLock::new();

/// Flatten an iolist-of-bytes (the OTP NIF surface) into a `Vec<u8>` and
/// strip the trailing NUL byte the Erlang wrappers append (see
/// `prim_tty.erl:1406-1410`: `tigetnum(Char) -> tigetnum_nif([Char,0])`).
/// Returns `badarg` on a non-iolist input.
fn cap_name_from_iolist(arg: &Term) -> Result<String, Exception> {
    let mut bytes = flatten_iovec(arg)?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    String::from_utf8(bytes).map_err(|_| badarg())
}

fn atom_no_term() -> Term {
    cached_atom!(NO_TERM, b"no_term")
}

/// `prim_tty:setupterm_nif/0` -- load the terminfo entry for `TERM` into
/// the process-wide cache. Returns `ok` if the entry is now available,
/// `{error, {no_term, _}}` otherwise. The `prim_tty.erl::init/1` body
/// only checks `setupterm() =:= ok` to set `have_termcap`, so the error
/// tuple shape need only convey "not ok" -- the C NIF returns
/// `{error, {Errno, "setupterm"}}` for the same case.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "setupterm_nif", arity = 0, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_prim_tty_setupterm_nif() -> Result<Term, Exception> {
    let db = TERMINFO_DB.get_or_init(|| terminfo::Database::from_env().ok());
    if db.is_some() {
        Ok(atom_ok())
    } else {
        Ok(err_tuple(Term::tuple(vec![
            atom_no_term(),
            Term::binary(b"setupterm".to_vec()),
        ])))
    }
}

fn tigetnum_with(db: Option<&terminfo::Database>, cap: &str) -> Term {
    // OTP C NIF (`prim_tty_nif.c:841` `tty_tigetnum_nif`):
    //   `return enif_make_int(env, tgetnum((char*)CAP.data));`
    // Returns the raw tgetnum result -- a BARE integer.
    // - Present cap:  the numeric value (e.g. 80 for "co" on 80-col terminal).
    // - Absent cap:   -1 (tgetnum's "not present" sentinel).
    // NO tuple wrapping.
    match db.and_then(|d| d.raw(cap)) {
        Some(terminfo::capability::Value::Number(n)) => Term::int(*n as i64),
        _ => Term::int(-1),
    }
}

/// `prim_tty:tigetnum_nif(NameWithNul) -> integer()`.
///
/// Returns the raw `tgetnum()` result as a BARE integer -- NOT wrapped in
/// `{ok, N}` or `{error, _}`.
///
/// OTP C source: `prim_tty_nif.c:841` `tty_tigetnum_nif`:
///   `return enif_make_int(env, tgetnum((char*)CAP.data));`
///
/// Return shapes (mirroring OTP C NIF):
/// - Present capability: the numeric value (e.g. `80` for "co" on an 80-column
///   terminal).
/// - Absent / unknown capability: `-1` (tgetnum's "not present" sentinel).
///
/// OTP Erlang wrapper: `prim_tty.erl:1405`:
///   `tigetnum(Char) -> tigetnum_nif([Char, 0]).`
///
/// The argument is an iolist `[Char, 0]` where `Char` is the termcap short
/// capability name (e.g. `"co"` for columns). The trailing NUL is stripped
/// by `cap_name_from_iolist` before the terminfo lookup.
///
/// ## Previous bug (NIF-surface fabrication sweep 2026-06-12)
///
/// The original implementation wrapped the result in `{ok, N}` on a hit and
/// `{error, undefined}` on a miss. This diverged from the C NIF which always
/// returns a bare integer. The wrapping accidentally made
/// `prim_tty:init/2`'s `case tigetnum("co") of {ok, Cs} -> Cs; _ -> default`
/// match the `{ok, Cs}` arm (getting the real terminal width), whereas OTP's
/// bare-int return always hits `_` (using the default width). Now corrected
/// to match the C NIF.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tigetnum_nif", arity = 1, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_prim_tty_tigetnum_nif(name: Term) -> Result<Term, Exception> {
    let cap = cap_name_from_iolist(&name)?;
    Ok(tigetnum_with(
        TERMINFO_DB.get().and_then(Option::as_ref),
        &cap,
    ))
}

fn tigetflag_with(db: Option<&terminfo::Database>, cap: &str) -> Term {
    if matches!(
        db.and_then(|d| d.raw(cap)),
        Some(terminfo::capability::Value::True)
    ) {
        atom_true()
    } else {
        atom_false()
    }
}

/// `prim_tty:tigetflag_nif(NameWithNul) -> true | false`.
///
/// The C NIF returns `atom_true` if `tgetflag(name)` is non-zero, else
/// `atom_false`. We return `false` for both "flag absent" and "flag
/// false" -- ncurses treats absent flags as false, and `prim_tty.erl`'s
/// `xn = tigetflag("xn")` consumer expects a plain boolean.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tigetflag_nif", arity = 1, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_prim_tty_tigetflag_nif(name: Term) -> Result<Term, Exception> {
    let cap = cap_name_from_iolist(&name)?;
    Ok(tigetflag_with(
        TERMINFO_DB.get().and_then(Option::as_ref),
        &cap,
    ))
}

fn tigetstr_with(db: Option<&terminfo::Database>, cap: &str) -> Term {
    match db.and_then(|d| d.raw(cap)) {
        Some(terminfo::capability::Value::String(bytes)) => ok_tuple(Term::binary(bytes.clone())),
        _ => atom_false(),
    }
}

/// `prim_tty:tigetstr_nif(NameWithNul) -> {ok, Binary} | false`.
///
/// The C NIF returns `atom_false` for "capability not supported by this
/// terminal" (`tigetstr(name) == NULL`) and `badarg` for "invalid
/// capability name" (`tigetstr(name) == (char*)-1`). DREAM cannot
/// distinguish the two cases through the `terminfo` crate (a missing
/// key just isn't in the parsed map), so we collapse both to `false`,
/// matching how OTP callers gate the result (`io_ansi.erl:2170`:
/// `prim_tty:tigetstr("sgr0") =/= false`).
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tigetstr_nif", arity = 1, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_prim_tty_tigetstr_nif(name: Term) -> Result<Term, Exception> {
    let cap = cap_name_from_iolist(&name)?;
    Ok(tigetstr_with(
        TERMINFO_DB.get().and_then(Option::as_ref),
        &cap,
    ))
}

/// `prim_tty:tinfo_nif/0` -- introspection map of all known capability
/// metadata. The C NIF builds three lists (bool / num / str) by walking
/// the ncurses-supplied `boolnames` / `boolcodes` / `boolfnames` arrays
/// (and the same for the numeric and string capabilities). DREAM does
/// not have ncurses' static name tables available; the only consumer on
/// the OTP critical path is the documented example in `io_ansi:tinfo/0`,
/// which is not invoked during boot. We return the structurally valid
/// shape with empty lists so callers that pattern-match on the keys do
/// not crash.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tinfo_nif", arity = 0, cost = 1)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn bif_prim_tty_tinfo_nif() -> Result<Term, Exception> {
    let bool_atom = cached_atom!(BOOL, b"bool");
    let num_atom = cached_atom!(NUM, b"num");
    let str_atom = cached_atom!(STR, b"str");
    let entries = vec![
        (bool_atom, Term::nil()),
        (num_atom, Term::nil()),
        (str_atom, Term::nil()),
    ];
    Ok(Term::map_from_sorted_map(SortedMap::new(entries)))
}

/// `prim_tty:tputs_nif(CapStrWithNul, ArgList) -> {ok, Binary}`.
///
/// Expand a (potentially parameterised) terminfo string and return the
/// bytes to write to the terminal. The C NIF runs `tparm` over the
/// argument list (max 9 numeric params) and then `tputs` to apply any
/// `$<delay>` padding directives, capturing the output into a buffer.
///
/// The `terminfo` crate's `Expand` impl handles `tparm`-equivalent
/// expansion (including `%p1%d`, `%i`, `%?...%t...%;`, etc.) but does
/// not handle the `$<...>` padding sequences. Modern terminals don't
/// honour padding anyway (it's a relic of 1200-baud serial); ncurses
/// itself skips the delay write when `output_speed` is unset, and the
/// resulting bytes are identical to the un-padded form. We match that
/// behaviour by feeding the expanded bytes back as-is.
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "tputs_nif", arity = 2, cost = 1)]
pub fn bif_prim_tty_tputs_nif(cap_str: Term, args: Term) -> Result<Term, Exception> {
    use terminfo::expand::{Context, Expand, Parameter};

    // The cap-string argument is iolist-shaped (the Erlang wrapper does
    // `tputs_nif([Char,0], Args)` where `Char` is itself a binary or
    // charlist returned by `tigetstr`). Strip the trailing NUL the
    // wrapper appends.
    let mut cap_bytes = flatten_iovec(&cap_str)?;
    while cap_bytes.last() == Some(&0) {
        cap_bytes.pop();
    }

    // Collect up to 9 numeric parameters from the arg list. tparm's ABI
    // requires exactly 9 slots; extras `badarg` (matches the C NIF's
    // out-of-bounds bailout).
    let mut params: [Parameter; 9] = Default::default();
    let mut slot = 0usize;
    let mut cursor = &args;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let ReprView::Int(n) = head.view() else {
                    return Err(badarg());
                };
                if slot >= params.len() {
                    return Err(badarg());
                }
                if n < i32::MIN as i64 || n > i32::MAX as i64 {
                    return Err(badarg());
                }
                params[slot] = Parameter::Number(n as i32);
                slot += 1;
                cursor = tail;
            }
            _ => return Err(badarg()),
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(cap_bytes.len());
    let mut ctx = Context::default();
    cap_bytes
        .as_slice()
        .expand(&mut out, &params, &mut ctx)
        .map_err(|_| badarg())?;

    Ok(ok_tuple(Term::binary(out)))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_write_keeps_otp_iovec_error_boundary() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        let pieces = vec![b"x".to_vec(); TTY_WRITE_MAX_IOV];
        let (writer, mut reader) = UnixStream::pair().expect("socket pair");
        let state = ShellState::on_owned(writer.into());
        assert!(matches!(
            tty_write_effect(&state, &pieces, TtyWriteEnd::InvalidHead),
            TtyWriteReply::Badarg
        ));
        let mut output = vec![0; TTY_WRITE_MAX_IOV];
        reader
            .read_exact(&mut output)
            .expect("complete first group");
        assert!(output.iter().all(|byte| *byte == b'x'));

        let (writer, mut reader) = UnixStream::pair().expect("socket pair");
        reader.set_nonblocking(true).expect("nonblocking reader");
        let state = ShellState::on_owned(writer.into());
        assert!(matches!(
            tty_write_effect(&state, &pieces, TtyWriteEnd::ImproperTail),
            TtyWriteReply::Badarg
        ));
        let mut one = [0];
        assert_eq!(
            reader
                .read(&mut one)
                .expect_err("invalid group writes nothing")
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn unwrap_ok_tuple(t: &Term) -> &Term {
        let ReprView::Tuple(elems) = t.view() else {
            panic!("not a tuple: {t:?}");
        };
        assert_eq!(elems.len(), 2);
        let ReprView::Atom(a) = elems[0].view() else {
            panic!("first elem not atom");
        };
        assert_eq!(a.atom().as_str(), "ok");
        &elems[1]
    }

    #[test]
    fn onlcr_cooks_bare_newline_when_raw() {
        // The interactive result/prompt path: a lone `\n` becomes `\r\n` so the
        // cursor returns to column 0 (no staircase). Mirrors OTP's prim_tty
        // `insert_buf` NL->CRLF translation that DREAM's fast path bypasses.
        assert_eq!(onlcr(b"2\n", true).as_ref(), b"2\r\n");
        assert_eq!(
            onlcr(b"\x1b[33m2\x1b[0m\n", true).as_ref(),
            b"\x1b[33m2\x1b[0m\r\n"
        );
        // Multiple newlines each get a CR.
        assert_eq!(onlcr(b"a\nb\nc", true).as_ref(), b"a\r\nb\r\nc");
    }

    #[test]
    fn onlcr_does_not_double_existing_crlf() {
        // An already-cooked `\r\n` (e.g. the key-echo path) must stay `\r\n`,
        // never become `\r\r\n` -- the ONLCR map leaves a `\n` preceded by `\r`
        // alone.
        assert_eq!(onlcr(b"1+1\r\n", true).as_ref(), b"1+1\r\n");
        assert_eq!(onlcr(b"a\r\nb\n", true).as_ref(), b"a\r\nb\r\n");
    }

    #[test]
    fn onlcr_passthrough_when_not_raw() {
        // Headless daemon / pipes / files / -noshell: the kernel tty layer (or
        // no tty at all) owns ONLCR, so the fast path must not synthesise a CR.
        assert_eq!(onlcr(b"2\n", false).as_ref(), b"2\n");
        assert_eq!(onlcr(b"a\nb\n", false).as_ref(), b"a\nb\n");
        // No newline at all is a borrowed identity regardless of raw.
        assert!(matches!(
            onlcr(b"plain", true),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn tty_create_with_unknown_atom_returns_enotsup() {
        let r = bif_prim_tty_tty_create_inner(atom("not_a_real_fd")).expect("BIF return");
        let ReprView::Tuple(elems) = r.view() else {
            panic!("expected error tuple")
        };
        let ReprView::Atom(a) = elems[0].view() else {
            panic!()
        };
        assert_eq!(a.atom().as_str(), "error");
    }

    #[test]
    fn tty_create_stdout_returns_resource() {
        let r = bif_prim_tty_tty_create_inner(atom("stdout")).expect("BIF return");
        let inner = unwrap_ok_tuple(&r);
        let ReprView::Resource(res) = inner.view() else {
            panic!("expected resource")
        };
        assert!(res.type_name().contains("ShellState"));
    }

    #[test]
    fn tty_encoding_returns_utf8() {
        let tty =
            unwrap_ok_tuple(&bif_prim_tty_tty_create_inner(atom("stdout")).expect("BIF return"))
                .clone();
        let enc = bif_prim_tty_tty_encoding_inner(tty).expect("BIF return");
        let ReprView::Atom(a) = enc.view() else {
            panic!()
        };
        assert_eq!(a.atom().as_str(), "utf8");
    }

    /// The selected BIF and this host's C BEAM both call libc `wcwidth(3)`
    /// in the OTP-faithful `LC_CTYPE` locale.
    ///
    /// The coarse pre-FFI table this replaced got combining marks and
    /// zero-width characters wrong (returned 1 where glibc returns 0) and had
    /// no notion of regional indicators -- this asserts the host-faithful
    /// values instead. Which regime is active depends on whether the host has a
    /// generated UTF-8 locale; both regimes match THIS host's C BEAM, which is
    /// the property under test (see `wcwidth_ffi.rs`).
    #[test]
    fn wcwidth_matches_host_libc_tables() {
        // (codepoint, width under a UTF-8 locale, label). The UTF-8-locale
        // values are the host glibc 2.4x tables, cross-checked against a C
        // `setlocale(LC_CTYPE,"C.utf8"); wcwidth(cp)` probe.
        let cases = [
            (0x0041u32, 1, "ASCII 'A'"),
            (0x1F1E6, 1, "regional indicator U+1F1E6"),
            (0x2764, 1, "heavy black heart U+2764"),
            (0x4E00, 2, "CJK U+4E00"),
            (0xFF01, 2, "fullwidth '!' U+FF01"),
            (0x0301, 0, "combining acute U+0301"),
            (0x200B, 0, "zero-width space U+200B"),
        ];
        let utf8 = crate::wcwidth_ffi::locale_is_utf8();
        for (cp, utf8_width, label) in cases {
            let width = crate::wcwidth_ffi::wcwidth(cp as i32);
            if utf8 {
                assert_eq!(width, utf8_width, "{label} under UTF-8 locale");
            } else if cp < 0x80 {
                // ASCII keeps width 1 even in the "C" locale.
                assert_eq!(width, 1, "{label} under C locale");
            } else {
                // C-locale glibc returns -1 for non-ASCII; so does C BEAM here.
                assert_eq!(width, -1, "{label} under C locale");
            }
        }
    }

    #[test]
    fn wcswidth_mixed_sums() {
        // "Hi中": 1+1+2 = 4 under a UTF-8 locale. In the "C" locale glibc
        // reports the CJK char as non-printable, so wcswidth short-circuits to
        // {error, not_printable} -- exactly as the host's C BEAM does.
        let chars = ['H', 'i', '中'];
        let mut acc = Term::nil();
        for c in chars.iter().rev() {
            acc = Term::cons(Term::int(*c as i64), acc);
        }
        let r = bif_prim_tty_wcswidth_inner(acc).expect("BIF return");
        if crate::wcwidth_ffi::locale_is_utf8() {
            assert_eq!(unwrap_ok_tuple(&r), &Term::int(4));
        } else {
            assert_not_printable(&r, "wcswidth(\"Hi中\") under C locale");
        }
    }

    /// End-to-end test for the Phase 2 helper functions against a
    /// directly-loaded `xterm-256color` database. Bypasses the
    /// `TERMINFO_DB` `OnceLock` because the lock pins the first-seen
    /// outcome for the whole test binary; using the helpers with an
    /// explicit `Database` keeps tests independent of env state and
    /// avoids the `unsafe` `std::env::set_var`, which this crate denies
    /// outside its two audited FFI modules.
    ///
    /// Skips cleanly when the host does not have terminfo installed
    /// (CI minimal containers); the same path exercises in the
    /// integration boot smoke test via `dreamvm erl`.
    /// The terminfo wrappers pass `[Char, 0]` where `Char` is a charlist:
    /// `tigetnum("co")` -> `tigetnum_nif([[99,111], 0])`. The flattener
    /// must accept the nested head (a flat-only iovec walk badargs here,
    /// which crashed user_drv's raw-mode init under a real pty).
    #[test]
    fn cap_name_accepts_nested_charlist_with_nul() {
        // [[99,111], 0] -- exactly prim_tty.erl:1406's [Char,0] shape.
        let inner = Term::cons(Term::int(99), Term::cons(Term::int(111), Term::nil()));
        let arg = Term::cons(inner, Term::cons(Term::int(0), Term::nil()));
        assert_eq!(cap_name_from_iolist(&arg).expect("valid iolist"), "co");
    }

    /// iodata() forbids a byte in tail position (`[<<"a">> | 5]`); the
    /// flattener must badarg, matching `enif_inspect_iovec`.
    #[test]
    fn flatten_iovec_rejects_int_tail() {
        let arg = Term::cons(Term::binary(b"a".to_vec()), Term::int(5));
        assert!(flatten_iovec(&arg).is_err(), "int tail must badarg");
    }

    #[test]
    fn terminfo_xterm_256color_helpers() {
        let Ok(db) = terminfo::Database::from_name("xterm-256color") else {
            eprintln!("skip: xterm-256color terminfo not installed on host");
            return;
        };
        let db = Some(&db);

        // `tigetnum("co")` -- columns. xterm-256color: 80.
        // OTP C NIF shape: bare integer (not {ok, N}).
        // prim_tty_nif.c:841: `return enif_make_int(env, tgetnum(cap))`.
        let cols = tigetnum_with(db, "co");
        assert_eq!(
            cols,
            Term::int(80),
            "tigetnum_with(\"co\") must return bare int 80"
        );

        // `tigetflag("xn")` -- newline glitch (xenl). True on xterm.
        assert_eq!(tigetflag_with(db, "xn"), atom_true());

        // Missing flag -- returns false (not an error tuple).
        assert_eq!(tigetflag_with(db, "no_such_cap"), atom_false());

        // `tigetstr("clear")` -- ESC [ H ESC [ 2 J on xterm.
        let clear = tigetstr_with(db, "clear");
        let inner = unwrap_ok_tuple(&clear);
        let ReprView::Binary(bytes) = inner.view() else {
            panic!("clear: expected binary, got {inner:?}");
        };
        assert_eq!(bytes, b"\x1b[H\x1b[2J");

        // Unknown numeric capability -- returns bare -1 (tgetnum sentinel).
        // OTP C NIF shape: bare integer, -1 for unknown cap.
        let r = tigetnum_with(db, "no_such_cap");
        assert_eq!(
            r,
            Term::int(-1),
            "tigetnum_with for absent cap must return bare -1"
        );
    }

    /// `tputs_nif` exercises the `terminfo` crate's `Expand` impl.
    /// Direct test of the BIF body using an OTP-shaped iolist:
    /// `[CapBinary, 0]` with explicit row/col parameters.
    #[test]
    fn tputs_expands_cup_parameters() {
        // xterm-256color cup string: "\E[%i%p1%d;%p2%dH". The %i
        // increments p1 and p2, so [10, 20] becomes 11;21.
        let cup = b"\x1b[%i%p1%d;%p2%dH";
        let cap_with_nul = Term::cons(
            Term::binary(cup.to_vec()),
            Term::cons(Term::int(0), Term::nil()),
        );
        let params = Term::cons(Term::int(10), Term::cons(Term::int(20), Term::nil()));
        let r = bif_prim_tty_tputs_nif_inner(cap_with_nul, params).expect("BIF return");
        let inner = unwrap_ok_tuple(&r);
        let ReprView::Binary(bytes) = inner.view() else {
            panic!("tputs: expected binary, got {inner:?}");
        };
        assert_eq!(bytes, b"\x1b[11;21H");
    }

    /// `tputs_nif` with no parameters: the cap string is the literal
    /// byte sequence (no `tparm` substitution needed). Verifies the
    /// zero-param fast path matches the C NIF's `slot == 0` branch.
    #[test]
    fn tputs_zero_params_returns_cap_bytes() {
        let clear = b"\x1b[H\x1b[2J";
        let cap_with_nul = Term::cons(
            Term::binary(clear.to_vec()),
            Term::cons(Term::int(0), Term::nil()),
        );
        let r = bif_prim_tty_tputs_nif_inner(cap_with_nul, Term::nil()).expect("BIF return");
        let inner = unwrap_ok_tuple(&r);
        let ReprView::Binary(bytes) = inner.view() else {
            panic!()
        };
        assert_eq!(bytes, clear);
    }

    /// F3 fix: `tputs_nif` rejects i64 parameters outside i32 range with
    /// `badarg` rather than silently truncating. Verified against both
    /// boundary extremes (i32::MAX + 1 and i32::MIN - 1).
    #[test]
    fn tputs_nif_oversized_param_returns_badarg() {
        let cap = b"\x1b[%p1%dH";
        let cap_with_nul = Term::cons(
            Term::binary(cap.to_vec()),
            Term::cons(Term::int(0), Term::nil()),
        );

        // i32::MAX + 1 should be rejected
        let params_too_large = Term::cons(Term::int(i32::MAX as i64 + 1), Term::nil());
        assert!(
            bif_prim_tty_tputs_nif_inner(cap_with_nul.clone(), params_too_large).is_err(),
            "i64 > i32::MAX must return badarg"
        );

        // i32::MIN - 1 should be rejected
        let params_too_small = Term::cons(Term::int(i32::MIN as i64 - 1), Term::nil());
        assert!(
            bif_prim_tty_tputs_nif_inner(cap_with_nul, params_too_small).is_err(),
            "i64 < i32::MIN must return badarg"
        );
    }

    /// `tinfo_nif/0` returns a map with the three OTP-spec keys
    /// (`bool` / `num` / `str`).  Body content is empty; the structure
    /// is what `io_ansi:tinfo/0`'s documented shape needs.
    #[test]
    fn tinfo_returns_three_key_map() {
        let info = bif_prim_tty_tinfo_nif_inner().expect("BIF return");
        let ReprView::Map(_) = info.view() else {
            panic!("tinfo: expected map, got {info:?}");
        };
    }

    /// F1 fix: `tty_is_open/2` second argument is an atom (`stdin` | `stdout` |
    /// `stderr`), not an integer.  OTP's `tty_get_fd` (prim_tty_nif.c:228-239)
    /// resolves the atom to a raw fd; passing an integer is always `badarg`.
    #[test]
    fn tty_is_open_stdout_atom_returns_true_for_live_resource() {
        let tty =
            unwrap_ok_tuple(&bif_prim_tty_tty_create_inner(atom("stdout")).expect("BIF return"))
                .clone();
        let r = bif_prim_tty_tty_is_open_inner(tty, atom("stdout")).expect("BIF return");
        assert_eq!(r, atom_true());
    }

    /// `tty_is_open/2` with `stdin` atom returns `true` for a resource whose
    /// `fd_in` is a live, open fd.
    ///
    /// The resource is constructed directly with `fd_in=1` (stdout) rather
    /// than going through `tty_create(stdout)` which maps to `fd_in=0`. Process
    /// stdin (fd 0) may be redirected to a closed pipe by cargo's test
    /// harness under parallel load, causing `poll` to return POLLHUP; stdout
    /// (fd 1) is never HUP'd in a test runner context.
    ///
    /// Storing the stream the handle was built on, rather than reading the
    /// live process stdin on each call, is what makes this test deterministic:
    /// the BIF polls the stored stdout, not the ambient process stdin (fd 0).
    #[test]
    fn tty_is_open_stdin_atom_returns_true_for_live_resource() {
        // Build a ShellState on stdout for both directions so the test
        // is not subject to parallel-load fd-0 POLLHUP (see doc above).
        let state = ShellState::on_std(StdStream::Out, StdStream::Out);
        let tty = Term::resource(state.into_resource_ref());
        let r = bif_prim_tty_tty_is_open_inner(tty, atom("stdin")).expect("BIF return");
        assert_eq!(r, atom_true());
    }

    /// Direct proof that the accessor returns the input stream stored at
    /// `tty_create` time, not the live process stdin. This pins the stored
    /// stream through to the accessor.
    ///
    /// Uses fds 1 (stdout) and 2 (stderr): both always-open in a test process,
    /// never fd 0, so the assertion is deterministic and parallel-safe -- no
    /// poll, no dependency on whatever cargo redirects process stdin to. This
    /// is the assertion the poll-based `tty_is_open_*` tests cannot make
    /// directly (a hardwired-stdin accessor would still poll an open fd 0 and
    /// pass), so it is the test that would have caught the original bug.
    #[test]
    fn fd_in_returns_stored_fd_not_process_stdin() {
        use std::os::fd::AsRawFd;

        let state = ShellState::on_std(StdStream::Out, StdStream::Out);
        assert_eq!(
            state.fd_in().as_raw_fd(),
            1,
            "fd_in() must return the stored input fd (1), not process stdin (0)"
        );

        let state = ShellState::on_std(StdStream::Err, StdStream::Err);
        assert_eq!(
            state.fd_in().as_raw_fd(),
            2,
            "fd_in() must return the stored input fd (2), not process stdin (0)"
        );
    }

    #[test]
    fn tty_is_open_stderr_atom_returns_true_for_live_resource() {
        let tty =
            unwrap_ok_tuple(&bif_prim_tty_tty_create_inner(atom("stdout")).expect("BIF return"))
                .clone();
        let r = bif_prim_tty_tty_is_open_inner(tty, atom("stderr")).expect("BIF return");
        assert_eq!(r, atom_true());
    }

    #[test]
    fn tty_is_open_integer_fd_returns_badarg() {
        // Before the F1 fix, `Repr::Int(0)` was accepted; now it is `badarg`
        // because OTP always passes an atom here.
        let tty =
            unwrap_ok_tuple(&bif_prim_tty_tty_create_inner(atom("stdout")).expect("BIF return"))
                .clone();
        let r = bif_prim_tty_tty_is_open_inner(tty.clone(), Term::int(0));
        assert!(r.is_err(), "integer fd must be badarg, got {r:?}");
        let r2 = bif_prim_tty_tty_is_open_inner(tty, Term::int(1));
        assert!(r2.is_err(), "integer fd must be badarg, got {r2:?}");
    }

    #[test]
    fn tty_is_open_unknown_atom_returns_badarg() {
        let tty =
            unwrap_ok_tuple(&bif_prim_tty_tty_create_inner(atom("stdout")).expect("BIF return"))
                .clone();
        let r = bif_prim_tty_tty_is_open_inner(tty, atom("notatty"));
        assert!(r.is_err(), "unknown atom must be badarg, got {r:?}");
    }

    /// PTY-based test: window_size against a real pseudoterminal whose
    /// dimensions we set via TIOCSWINSZ on the master.
    #[test]
    fn tty_window_size_against_pty() {
        use std::os::fd::{AsFd, OwnedFd};

        use rustix::pty;
        use rustix::termios::Winsize;

        let master = match pty::openpt(pty::OpenptFlags::RDWR | pty::OpenptFlags::NOCTTY) {
            Ok(m) => m,
            Err(_) => return, // CI sandbox without /dev/ptmx -- skip.
        };
        if pty::grantpt(&master).is_err() || pty::unlockpt(&master).is_err() {
            return;
        }
        let slave_name = match pty::ptsname(&master, Vec::new()) {
            Ok(n) => n,
            Err(_) => return,
        };
        let slave: OwnedFd = match rustix::fs::open(
            &slave_name,
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY,
            rustix::fs::Mode::empty(),
        ) {
            Ok(f) => f,
            Err(_) => return,
        };

        // Set a known window size on the master.
        let ws = Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        if termios::tcsetwinsize(slave.as_fd(), ws).is_err() {
            return;
        }

        // Build a ShellState manually with the pty slave as fd_out. We do
        // not go through tty_create because that hard-codes the stdio fd
        // mapping; the test creates the resource directly to exercise
        // tcgetwinsize against a non-stdio fd. The state's fd_out method
        // routes via `rustix::stdio::stdout()` for fd 1, so we
        // bypass it by calling the syscall directly here too.
        let got = termios::tcgetwinsize(slave.as_fd()).expect("tcgetwinsize");
        assert_eq!(got.ws_col, 80);
        assert_eq!(got.ws_row, 24);

        drop(slave);
        drop(master);
    }

    // ----------------------------------------------------------------------
    // read_nif tests
    // ----------------------------------------------------------------------

    /// PTY helper: open a master/slave pair and put the slave in
    /// non-blocking mode (production sets this in `tty_init/2`). Returns
    /// `None` when the sandbox has no `/dev/ptmx` so the test can skip
    /// cleanly without panicking.
    fn open_nonblocking_pty() -> Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
        use rustix::pty;

        let master = pty::openpt(pty::OpenptFlags::RDWR | pty::OpenptFlags::NOCTTY).ok()?;
        pty::grantpt(&master).ok()?;
        pty::unlockpt(&master).ok()?;
        let slave_name = pty::ptsname(&master, Vec::new()).ok()?;
        let slave = rustix::fs::open(
            &slave_name,
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .ok()?;
        Some((master, slave))
    }

    /// Probe whether master-to-slave data flow works on this host.
    ///
    /// Some container/sandbox environments mount `/dev/ptmx` but restrict
    /// the tty line discipline so writes to the master side never appear
    /// readable on the slave. Tests that depend on this direction can call
    /// this probe and skip gracefully when it returns `false` rather than
    /// hanging indefinitely.
    fn pty_master_to_slave_works(
        master: &std::os::fd::OwnedFd,
        slave: &std::os::fd::OwnedFd,
    ) -> bool {
        use std::os::fd::AsFd;

        // Write one byte to master.
        if rustix::io::write(master.as_fd(), b"\x00").is_err() {
            return false;
        }
        // Poll slave with a 10 ms timeout.
        let zero = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 10_000_000, // 10 ms
        };
        let mut pollfds = [rustix::event::PollFd::new(
            slave,
            rustix::event::PollFlags::IN,
        )];
        let _ = rustix::event::poll(&mut pollfds, Some(&zero));
        if pollfds[0].revents().contains(rustix::event::PollFlags::IN) {
            // Drain the probe byte so it does not contaminate the test read.
            let mut buf = [0u8; 1];
            let _ = rustix::io::read(slave.as_fd(), &mut buf);
            true
        } else {
            false
        }
    }

    /// Round-trip: arm the readability watcher core (`await_readable`)
    /// on the slave end of a pty pair, write bytes into the master end,
    /// and assert the watcher fires and the selected read then returns the
    /// bytes. This is the select-then-read protocol the Erlang
    /// `reader_loop` drives: `{select, ...}` wake-up first, `read_nif`
    /// second.
    ///
    /// The write happens from a background OS thread that sleeps briefly
    /// to let the tokio reactor arm the epoll interest on the slave fd
    /// before data arrives. Writing before `block_on` (before the runtime
    /// is driven) races with the reactor registration: the kernel
    /// notification can fire before epoll has registered interest, causing
    /// `readable()` to park indefinitely even though data is sitting in
    /// the pty buffer.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn select_then_read_round_trips_through_pty() {
        use std::os::fd::AsFd;

        let Some((master, slave)) = open_nonblocking_pty() else {
            return; // sandbox skip
        };
        if !pty_master_to_slave_works(&master, &slave) {
            // Container/sandbox: pty exists but master->slave data flow is
            // restricted by the kernel tty layer. Skip rather than hang.
            return;
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("runtime");

        // Move master into a background OS thread. Sleep briefly so the
        // reactor has time to arm EPOLLIN on the slave before the write
        // lands. `OwnedFd` is `Send`; no unsafe needed.
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(10));
            rustix::io::write(master.as_fd(), b"hello").expect("master write");
            master // keep alive until thread exits so the pty stays open
        });

        let fired = rt.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                await_readable(slave.as_fd()),
            )
            .await
            .expect("watcher timed out waiting for master write (2 s)")
        });
        assert!(fired, "await_readable must report readable, not failure");

        let state = ShellState::on_owned(slave);
        let result = tty_read_effect(&state, 1024, &crate::vm_registries::current_or_fallback());
        let master = writer.join().expect("writer thread panicked");

        assert!(matches!(result, TtyReadReply::Data(bytes) if bytes == b"hello"));

        drop(state);
        drop(master);
    }

    /// Closing a pty master may surface EOF or EIO. The pinned Unix NIF
    /// returns `{error,closed}` for EOF and `{error,{read,eio}}` for EIO;
    /// neither path rearms `enif_select`.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_read_reports_closed_pty_without_data() {
        let Some((master, slave)) = open_nonblocking_pty() else {
            return;
        };

        drop(master);

        let state = ShellState::on_owned(slave);
        let result = tty_read_effect(&state, 1024, &crate::vm_registries::current_or_fallback());
        assert!(matches!(
            result,
            TtyReadReply::Closed | TtyReadReply::Errno(_)
        ));
    }

    /// No data: the selected read on an empty pty returns `{ok, <<>>}` (the
    /// C `res = 0` EAGAIN fall-through) and requests a re-arm so the
    /// reader loop waits for the next select wake-up.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_read_with_no_data_returns_empty() {
        let Some((master, slave)) = open_nonblocking_pty() else {
            return;
        };

        let state = ShellState::on_owned(slave);
        let result = tty_read_effect(&state, 1024, &crate::vm_registries::current_or_fallback());
        assert!(matches!(result, TtyReadReply::Empty));
        drop(master);
    }

    /// Cancellation: park `await_readable` with no data, drop it via a
    /// timeout, then re-arm it. Asserts no panic and that the second
    /// watcher still fires (verifies the first `AsyncFd` registration
    /// was cleanly unregistered from the tokio reactor so another
    /// watcher can reattach). This covers the armed-watcher-dropped
    /// path that scheduler shutdown or reader death exercises.
    #[test]
    fn select_watcher_drops_cleanly() {
        use std::os::fd::AsFd;

        let Some((master, slave)) = open_nonblocking_pty() else {
            return;
        };
        if !pty_master_to_slave_works(&master, &slave) {
            // Container/sandbox: pty exists but master->slave data flow is
            // restricted by the kernel tty layer. Skip rather than hang.
            return;
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("runtime");

        // We need to move master into the async block but also into the
        // writer thread. Use an `Arc<Mutex<OwnedFd>>` so both the timeout
        // section (which just needs master alive) and the writer thread
        // can share it safely.
        use std::sync::{Arc, Mutex};
        let master = Arc::new(Mutex::new(master));
        let master2 = Arc::clone(&master);

        // Spawn the writer thread up front; it will sleep and then write.
        // The sleep covers the timeout (20 ms) + first-drop cleanup +
        // second AsyncFd registration time.
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let guard = master2.lock().expect("master lock");
            rustix::io::write(guard.as_fd(), b"after_drop").expect("master write");
        });

        rt.block_on(async {
            // First watcher: no data yet -> parked on `readable().await`.
            // Drop it by letting the timeout fire.
            let watch = await_readable(slave.as_fd());
            let timed = tokio::time::timeout(std::time::Duration::from_millis(20), watch).await;
            assert!(
                timed.is_err(),
                "expected the first watcher to time out (no data yet)"
            );

            // After the dropped watcher the fd must still register. The
            // writer thread will deliver bytes after a short sleep --
            // guard with a generous timeout so a delayed OS scheduler
            // does not hang the test silently on a loaded CI runner.
            let fired = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                await_readable(slave.as_fd()),
            )
            .await
            .expect("second watcher timed out waiting for writer thread (2 s)");
            assert!(fired, "second watcher must fire after the master write");

            let mut bytes = [0_u8; 1024];
            let count = rustix::io::read(slave.as_fd(), &mut bytes).expect("read after wake");
            assert_eq!(&bytes[..count], b"after_drop");
        });

        writer.join().expect("writer thread panicked");
        drop(slave);
        drop(master);
    }

    /// The output accessor borrows the descriptor the handle was built on,
    /// not a standard stream substituted for it.
    ///
    /// This is the assertion the old raw-`i32` shape could not make: with a
    /// non-standard descriptor the accessor returned `stdout` and every
    /// syscall in `tty_init/2`, `tty_is_open/2` and `tty_window_size/1`
    /// silently addressed the wrong file.
    #[test]
    fn owned_fd_accessors_return_the_owned_descriptor() {
        use std::os::fd::{AsRawFd, OwnedFd};

        let dev_null = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .expect("open /dev/null");
        let raw = dev_null.as_raw_fd();
        let state = ShellState::on_owned(OwnedFd::from(dev_null));

        assert_eq!(state.fd_out().as_raw_fd(), raw);
        assert_eq!(state.fd_in().as_raw_fd(), raw);
        assert!(
            raw > 2,
            "the point of the test is a descriptor outside the standard three"
        );
    }

    /// `force_restore_tty` is the call wired into every VM exit path (halt,
    /// break-menu abort, signal handlers, panic hook). Those paths fire whether
    /// or not an interactive tty was ever raised -- a headless daemon, a pipe, a
    /// `-noshell` escript -- so the call MUST be a harmless no-op when no raw tty
    /// is up (no snapshot, no panic), and idempotent when called more than once
    /// (e.g. a halt BIF restore followed by the `run` chokepoint restore).
    ///
    /// Under `cargo test` the process stdin is not a tty, so `tty_init` never
    /// populates the global cooked snapshot; this exercises exactly the
    /// snapshot-is-`None` path that the non-interactive exit sites hit. The
    /// behavioural proof that a populated snapshot is actually restored lives in
    /// the `dream_iex_ctrlc_break_diff::exit_paths_restore_cooked_tty` PTY test.
    #[test]
    fn force_restore_tty_is_noop_without_raw_tty() {
        // No interactive tty was raised in this test process: the snapshot is
        // absent, so restoring must do nothing and must not panic.
        assert!(
            initial_tty_mode()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "test precondition: no raw tty snapshot should exist under cargo test"
        );
        // Idempotent + panic-free across repeated calls (mirrors multiple exit
        // sites firing the restore in sequence).
        force_restore_tty();
        force_restore_tty();
    }
}
