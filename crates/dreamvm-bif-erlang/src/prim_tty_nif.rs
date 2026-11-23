//! `prim_tty` NIFs (`erts/emulator/nifs/common/prim_tty_nif.c`).
//!
//! OTP's `prim_tty` module drives the terminal through these functions. The
//! process-wide state they share with the rest of the runtime (the initial
//! termios snapshot, the break-menu stdin gate) lives in [`crate::prim_tty`].
//!
//! `tty_select/2` and `read_nif/3` re-arm a one-shot read readiness
//! notification, as `enif_select(ERL_NIF_SELECT_READ)` does: a dedicated
//! input thread waits for stdin and hands `{select, Tty, Ref, ready_input}`
//! to the sink a VM installs with [`set_select_sink`]. No scheduler thread
//! waits for terminal input; `read_nif/3` reads only bytes that are ready.

use std::os::fd::BorrowedFd;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuilt, CompatExceptionSpec, CompatNativeCall, CompatOutcome,
    CompatProcessCtx, CompatTermRef,
};
use dreamvm_core_heap::cold_resources::ColdRef;
use dreamvm_core_word::RawWord;
use rustix::termios::{
    self, InputModes, LocalModes, OptionalActions, OutputModes, SpecialCodeIndex, Termios,
};

use crate::prim_tty::{
    StdStream, break_active, save_initial_tty_mode, set_raw_tty_active, stdin_read_gate,
};

// ---------------------------------------------------------------------------
// The tty resource
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TtyMode {
    /// The output stream is not a terminal.
    Unavailable,
    /// A terminal in its original (canonical, echoing) mode.
    Disabled,
    /// A terminal in raw input mode.
    Enabled,
}

struct TtyState {
    mode: TtyMode,
    /// The mode found at `tty_create/1` (`tty_rmode`).
    original: Option<Termios>,
    /// Whether `tty_init/2` installed a mode other than `original`.
    modified: bool,
}

/// The `TTYResource` behind the terms `tty_create/1` returns.
pub struct TtyResource {
    out: StdStream,
    state: Mutex<TtyState>,
}

pub(crate) fn try_capture_tty_resource(
    any: &(dyn core::any::Any + Send + Sync),
) -> Option<Vec<u8>> {
    let tty = any.downcast_ref::<TtyResource>()?;
    let tag = match tty.out {
        StdStream::Out => 0u8,
        StdStream::Err => 1u8,
    };
    Some(vec![tag])
}

pub(crate) fn rehydrate_tty_resource(
    spec_bytes: &[u8],
) -> Option<(
    Arc<dyn core::any::Any + Send + Sync>,
    usize,
    &'static str,
)> {
    let out = match spec_bytes.first().copied()? {
        0 => StdStream::Out,
        1 => StdStream::Err,
        _ => return None,
    };
    let original = termios::tcgetattr(out.borrowed()).ok();
    let mode = if original.is_some() {
        TtyMode::Disabled
    } else {
        TtyMode::Unavailable
    };
    Some((
        Arc::new(TtyResource {
            out,
            state: Mutex::new(TtyState {
                mode,
                original,
                modified: false,
            }),
        }),
        core::mem::size_of::<TtyResource>(),
        core::any::type_name::<TtyResource>(),
    ))
}

fn tty_arg(arg: Option<CompatTermRef<'_>>) -> Option<Arc<TtyResource>> {
    arg?.get_resource::<TtyResource>()
        .map(|res| Arc::clone(res.as_arc()))
}

/// The tty resource's handle, which the select message carries back.
/// The tty resource's custody, which an armed select holds until it delivers.
fn tty_handle(arg: Option<CompatTermRef<'_>>) -> Option<ColdRef> {
    arg?.get_resource::<TtyResource>()?.cold_ref().cloned()
}

fn std_stream(arg: Option<CompatTermRef<'_>>) -> Option<Option<StdStream>> {
    match arg?.as_atom_str()?.as_str() {
        "stdin" => Some(None),
        "stdout" => Some(Some(StdStream::Out)),
        "stderr" => Some(Some(StdStream::Err)),
        _ => None,
    }
}

fn fd_of(stream: Option<StdStream>) -> BorrowedFd<'static> {
    match stream {
        None => rustix::stdio::stdin(),
        Some(stream) => stream.borrowed(),
    }
}

/// The ERTS spelling of the errnos these calls report
/// (`erts/emulator/beam/erl_errno_str.c`).
pub(crate) fn errno_name(errno: rustix::io::Errno) -> String {
    errno_atom(errno).map_or_else(|| format!("{errno:?}").to_ascii_lowercase(), str::to_owned)
}

/// The ERTS name of `errno`, when it is one these calls and `display_string` report.
pub(crate) fn errno_atom(errno: rustix::io::Errno) -> Option<&'static str> {
    use rustix::io::Errno;
    Some(match errno {
        Errno::PERM => "eperm",
        Errno::NOENT => "enoent",
        Errno::INTR => "eintr",
        Errno::IO => "eio",
        Errno::NXIO => "enxio",
        Errno::BADF => "ebadf",
        Errno::AGAIN => "eagain",
        Errno::ACCESS => "eacces",
        Errno::FAULT => "efault",
        Errno::INVAL => "einval",
        Errno::NOTTY => "enotty",
        Errno::PIPE => "epipe",
        Errno::NOSPC => "enospc",
        Errno::FBIG => "efbig",
        Errno::ROFS => "erofs",
        Errno::NODEV => "enodev",
        _ => return None,
    })
}

/// `{error, {Function, Errno}}` (`make_errno_error`).
fn errno_error<'call>(
    call: &mut CompatNativeCall<'call>,
    function: &str,
    errno: rustix::io::Errno,
) -> CompatOutcome<'call> {
    let name = errno_name(errno);
    call.return_error_built(|b| {
        let f = b.atom_str(function)?;
        let e = b.atom_str(&name)?;
        b.tuple(&[f, e])
    })
}

fn enotsup<'call>(call: &mut CompatNativeCall<'call>) -> CompatOutcome<'call> {
    call.return_error_atom("enotsup")
}

fn badarg<'call>(call: &mut CompatNativeCall<'call>) -> CompatOutcome<'call> {
    call.raise(CompatExceptionSpec::Badarg)
}

pub(crate) fn impl_isatty_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(stream) = std_stream(args.get(0)) else {
        return badarg(call);
    };
    let fd = fd_of(stream);
    if termios::isatty(fd) {
        return call.return_atom_str("true");
    }
    match termios::tcgetattr(fd) {
        Err(rustix::io::Errno::NOTTY | rustix::io::Errno::INVAL) | Ok(_) => {
            call.return_atom_str("false")
        }
        Err(_) => call.return_atom_str("ebadf"),
    }
}

pub(crate) fn impl_tty_create_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    // Only stdout or stderr: `tty_get_fd` must succeed and not name fd 0.
    let Some(Some(out)) = std_stream(args.get(0)) else {
        return badarg(call);
    };
    let original = termios::tcgetattr(out.borrowed()).ok();
    let mode = if original.is_some() {
        TtyMode::Disabled
    } else {
        TtyMode::Unavailable
    };
    let resource = TtyResource {
        out,
        state: Mutex::new(TtyState {
            mode,
            original,
            modified: false,
        }),
    };
    call.return_built(|b| {
        let ok = b.atom_str("ok")?;
        let tty = b.resource(resource)?;
        b.tuple(&[ok, tty])
    })
}

/// OTP's raw-mode mask (`tty_init_nif`): it leaves `ISIG` on, so Ctrl+C still
/// raises SIGINT for the break handler.
fn raw_mode(original: &Termios) -> Termios {
    let mut raw = original.clone();
    raw.input_modes
        .remove(InputModes::ISTRIP | InputModes::ICRNL);
    raw.local_modes
        .remove(LocalModes::ICANON | LocalModes::ECHO);
    raw.output_modes.remove(OutputModes::OPOST);
    raw.special_codes[SpecialCodeIndex::VMIN] = 1;
    raw.special_codes[SpecialCodeIndex::VTIME] = 0;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        raw.special_codes[SpecialCodeIndex::VDSUSP] = 0;
    }
    raw
}

fn map_atom_value(map: CompatTermRef<'_>, key: &str) -> Option<Option<String>> {
    let mut found = None;
    map.try_for_each_map_entry::<()>(|k, v| {
        if k.as_atom_str().as_deref() == Some(key) {
            found = Some(v.as_atom_str());
            return Ok(false);
        }
        Ok(true)
    })
    .ok()??;
    found
}

pub(crate) fn impl_tty_init_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(options) = args.get(1).filter(|t| t.is_map()) else {
        return badarg(call);
    };
    let Some(tty) = tty_arg(args.get(0)) else {
        return badarg(call);
    };
    let Some(input) = map_atom_value(options, "input") else {
        return badarg(call);
    };
    let raw = input.as_deref() == Some("raw");
    let mut state = tty.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.mode == TtyMode::Unavailable {
        return if raw {
            drop(state);
            enotsup(call)
        } else {
            drop(state);
            call.return_atom_str("ok")
        };
    }
    state.mode = if raw {
        TtyMode::Enabled
    } else {
        TtyMode::Disabled
    };
    let Some(original) = state.original.clone() else {
        drop(state);
        return call.return_atom_str("ok");
    };
    if raw || state.modified {
        let wanted = if raw {
            raw_mode(&original)
        } else {
            original.clone()
        };
        if let Err(errno) = termios::tcsetattr(tty.out.borrowed(), OptionalActions::Now, &wanted) {
            drop(state);
            return errno_error(call, "tcsetattr", errno);
        }
        state.modified = raw;
        if raw {
            save_initial_tty_mode(tty.out == StdStream::Err, original);
        } else if tty.out == StdStream::Out {
            set_raw_tty_active(false);
        }
    }
    drop(state);
    call.return_atom_str("ok")
}

/// `setlocale/1`. Like OTP, this sets the host process's `LC_CTYPE` locale,
/// also when an embedded VM opens a terminal.
pub(crate) fn impl_setlocale_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    if tty_arg(args.get(0)).is_none() {
        return badarg(call);
    }
    // `setlocale(LC_CTYPE, "")` then `nl_langinfo(CODESET) == "UTF-8"`; on
    // Windows OTP switches the console to UTF-8 and answers true.
    #[cfg(unix)]
    let utf8 = crate::locale_ffi::ctype_is_utf8();
    #[cfg(not(unix))]
    let utf8 = true;
    call.return_atom_str(if utf8 { "true" } else { "false" })
}

pub(crate) fn impl_tty_encoding_1<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_atom_str("utf8")
}

pub(crate) fn impl_tty_is_open_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    if tty_arg(args.get(0)).is_none() {
        return badarg(call);
    }
    let Some(stream) = std_stream(args.get(1)) else {
        return badarg(call);
    };
    let fd = fd_of(stream);
    let mut fds = [rustix::event::PollFd::new(
        &fd,
        rustix::event::PollFlags::HUP,
    )];
    match rustix::event::poll(&mut fds, Some(&rustix::event::Timespec::default())) {
        Err(errno) => errno_error(call, "tty_is_open", errno),
        Ok(0) => call.return_atom_str("true"),
        Ok(_) if fds[0].revents().contains(rustix::event::PollFlags::HUP) => {
            call.return_atom_str("false")
        }
        Ok(_) => badarg(call),
    }
}

pub(crate) fn impl_tty_window_size_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(tty) = tty_arg(args.get(0)) else {
        return badarg(call);
    };
    let size = termios::tcgetwinsize(rustix::stdio::stdin())
        .or_else(|_| termios::tcgetwinsize(tty.out.borrowed()));
    let (width, height) = match size {
        Ok(ws) => (
            (ws.ws_col > 0).then_some(i64::from(ws.ws_col)),
            (ws.ws_row > 0).then_some(i64::from(ws.ws_row)),
        ),
        Err(_) => (None, None),
    };
    if width.is_none() && height.is_none() {
        return enotsup(call);
    }
    call.return_ok_built(|b| {
        let w = b.i64(width.unwrap_or(-1))?;
        let h = b.i64(height.unwrap_or(-1))?;
        b.tuple(&[w, h])
    })
}

/// Where `write_nif/2` sends a VM's terminal output: `(is_stderr, bytes)`.
pub type TtyOutput = Arc<dyn Fn(bool, &[u8]) + Send + Sync>;

thread_local! {
    static THREAD_OUTPUT: std::cell::RefCell<Option<TtyOutput>> =
        const { std::cell::RefCell::new(None) };
}

/// Binds the output of the VM running on this thread and returns the previous
/// binding. A thread with none writes straight to its standard streams.
pub fn bind_thread_output(output: Option<TtyOutput>) -> Option<TtyOutput> {
    THREAD_OUTPUT.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), output))
}

/// Runs `f` with `output` bound to this thread, then restores the previous
/// binding, also on unwind.
pub fn with_thread_output<R>(output: Option<TtyOutput>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<TtyOutput>);
    impl Drop for Restore {
        fn drop(&mut self) {
            bind_thread_output(self.0.take());
        }
    }
    let _restore = Restore(bind_thread_output(output));
    f()
}

pub(crate) fn impl_write_nif_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(tty) = tty_arg(args.get(0)) else {
        return badarg(call);
    };
    let Some(bytes) = args.get(1).and_then(crate::core_bifs::flatten_iodata_ref) else {
        return badarg(call);
    };
    if let Some(output) = THREAD_OUTPUT.with(|cell| cell.borrow().clone()) {
        output(tty.out == StdStream::Err, &bytes);
        return call.return_atom_str("ok");
    }
    let mut rest: &[u8] = &bytes;
    while !rest.is_empty() {
        match rustix::io::write(tty.out.borrowed(), rest) {
            Ok(n) => rest = &rest[n..],
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
            Err(errno) => {
                let name = errno_name(errno);
                return call.return_error_atom(&name);
            }
        }
    }
    call.return_atom_str("ok")
}

pub(crate) fn impl_read_nif_3<'call>(
    target_pid: RawWord,
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
    _process: &mut CompatProcessCtx<'_>,
) -> CompatOutcome<'call> {
    let Some(tty_ref) = args.get(0) else {
        return badarg(call);
    };
    let Some(tty) = tty_handle(Some(tty_ref)) else {
        return badarg(call);
    };
    let Some(limit) = args.get(2).and_then(|n| n.as_isize()).filter(|n| *n >= 0) else {
        return badarg(call);
    };
    let Some(select_ref) = args.get(1).and_then(|r| r.local_ref_id()) else {
        return badarg(call);
    };
    let limit = usize::try_from(limit).unwrap_or(0).min(1024);

    let mut buf = vec![0u8; limit];
    let read = {
        let _gate = stdin_read_gate();
        if break_active() || !stdin_ready(Duration::ZERO) {
            Ok(0)
        } else {
            match rustix::io::read(rustix::stdio::stdin(), &mut buf) {
                Ok(0) if limit > 0 => Err(None),
                Ok(n) => Ok(n),
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => Ok(0),
                Err(errno) => Err(Some(errno)),
            }
        }
    };
    let n = match read {
        Ok(n) => n,
        Err(None) => return call.return_error_atom("closed"),
        Err(Some(errno)) => return errno_error(call, "read", errno),
    };
    arm_select(TtySelect {
        target_pid,
        tty,
        select_ref,
    });
    call.return_ok_built(|b| b.bytes(&buf[..n]))
}

pub(crate) fn impl_tty_select_2<'call>(
    target_pid: RawWord,
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
    _process: &mut CompatProcessCtx<'_>,
) -> CompatOutcome<'call> {
    let Some(tty_ref) = args.get(0) else {
        return badarg(call);
    };
    let Some(tty) = tty_handle(Some(tty_ref)) else {
        return badarg(call);
    };
    let Some(select_ref) = args.get(1).and_then(|r| r.local_ref_id()) else {
        return badarg(call);
    };
    arm_select(TtySelect {
        target_pid,
        tty,
        select_ref,
    });
    call.return_atom_str("ok")
}

// ---------------------------------------------------------------------------
// Character classification
// ---------------------------------------------------------------------------

pub(crate) fn impl_isprint_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    // C `isprint((char) i)`: the printable ASCII range.
    let Some(c) = args.get(0).and_then(|t| t.as_isize()) else {
        return badarg(call);
    };
    call.return_atom_str(if (0x20..=0x7E).contains(&c) {
        "true"
    } else {
        "false"
    })
}

/// `wcwidth(3)`: `None` for a code point that is not printable.
fn wcwidth(cp: u32) -> Option<usize> {
    if cp == 0 {
        return Some(0);
    }
    let ch = char::from_u32(cp)?;
    if ch.is_control() {
        return None;
    }
    unicode_width::UnicodeWidthChar::width(ch)
}

pub(crate) fn impl_wcwidth_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(cp) = args
        .get(0)
        .and_then(|t| t.as_isize())
        .and_then(|c| i32::try_from(c).ok())
    else {
        return badarg(call);
    };
    match u32::try_from(cp).ok().and_then(wcwidth) {
        Some(width) => call.return_built(|b| b.i64(width as i64)),
        None => call.return_error_atom("not_printable"),
    }
}

pub(crate) fn impl_wcswidth_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(bytes) = args.get(0).and_then(crate::core_bifs::flatten_iodata_ref) else {
        return badarg(call);
    };
    let mut width = 0usize;
    for chunk in bytes.as_chunks::<4>().0 {
        let cp = u32::from_ne_bytes(*chunk);
        // glibc's `wcswidth(s, n)` ends at the first `L'\0'` within `n`.
        if cp == 0 {
            break;
        }
        match wcwidth(cp) {
            Some(w) => width += w,
            None => return call.return_error_atom("not_printable"),
        }
    }
    call.return_ok_built(|b| b.i64(width as i64))
}

pub(crate) fn impl_sizeof_wchar_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_built(|b| b.i64(4))
}

// ---------------------------------------------------------------------------
// Terminfo
// ---------------------------------------------------------------------------

static TERMINFO: RwLock<Option<Arc<terminfo::Database>>> = RwLock::new(None);

fn database() -> Option<Arc<terminfo::Database>> {
    TERMINFO
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// A capability argument: an iolist, here always ending in the NUL that
/// `prim_tty` appends for the C string.
fn cap_name(arg: Option<CompatTermRef<'_>>) -> Option<String> {
    let mut bytes = arg.and_then(crate::core_bifs::flatten_iodata_ref)?;
    if let Some(nul) = bytes.iter().position(|b| *b == 0) {
        bytes.truncate(nul);
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn impl_setupterm_nif_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    // `setupterm(NULL, -1, &errret)` reads `$TERM` from the environment.
    match terminfo::Database::from_env() {
        Ok(db) => {
            *TERMINFO.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(db));
            call.return_atom_str("ok")
        }
        Err(_) => errno_error(call, "setupterm", rustix::io::Errno::NOENT),
    }
}

/// The full name of a termcap code (`tgetnum`, `tgetflag` take termcap codes).
fn termcap_full_name(code: &str) -> Option<&'static str> {
    use crate::prim_tty_caps::{BOOLEAN, NUMBER, STRING};
    BOOLEAN
        .iter()
        .chain(NUMBER)
        .chain(STRING)
        .find(|(_, c, _)| *c == code)
        .map(|&(_, _, full)| full)
}

pub(crate) fn impl_tigetnum_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(code) = cap_name(args.get(0)) else {
        return badarg(call);
    };
    let value = database()
        .zip(termcap_full_name(&code))
        .and_then(|(db, full)| match db.raw(full) {
            Some(terminfo::Value::Number(n)) => Some(i64::from(*n)),
            _ => None,
        })
        .unwrap_or(-1);
    call.return_built(|b| b.i64(value))
}

pub(crate) fn impl_tigetflag_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(code) = cap_name(args.get(0)) else {
        return badarg(call);
    };
    let set = database()
        .zip(termcap_full_name(&code))
        .is_some_and(|(db, full)| matches!(db.raw(full), Some(terminfo::Value::True)));
    call.return_atom_str(if set { "true" } else { "false" })
}

pub(crate) fn impl_tigetstr_nif_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(name) = cap_name(args.get(0)) else {
        return badarg(call);
    };
    // `tigetstr` takes a terminfo name; `(char *) -1` marks a name that is
    // not a string capability.
    let Some(&(_, _, full)) = crate::prim_tty_caps::STRING
        .iter()
        .find(|(n, _, _)| *n == name.as_str())
    else {
        return badarg(call);
    };
    match database().and_then(|db| match db.raw(full) {
        Some(terminfo::Value::String(s)) => Some(s.clone()),
        _ => None,
    }) {
        Some(value) => call.return_ok_built(|b| b.bytes(&value)),
        None => call.return_atom_str("false"),
    }
}

/// Removes `$<delay>` padding: with no output speed set, `tputs` emits none.
fn strip_padding(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'$'
            && input.get(i + 1) == Some(&b'<')
            && let Some(end) = input[i + 2..].iter().position(|b| *b == b'>')
        {
            i += end + 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

pub(crate) fn impl_tputs_nif_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(mut cap) = args.get(0).and_then(crate::core_bifs::flatten_iodata_ref) else {
        return badarg(call);
    };
    if let Some(nul) = cap.iter().position(|b| *b == 0) {
        cap.truncate(nul);
    }
    let mut params = Vec::new();
    let mut ok = true;
    if let Some(list) = args.get(1) {
        list.visit_list(9, |item| {
            let number = match item {
                dreamvm_core_bif::compat_v1_shim::CompatListItem::Element(head) => {
                    head.as_isize().and_then(|n| i32::try_from(n).ok())
                }
                dreamvm_core_bif::compat_v1_shim::CompatListItem::ImproperTail(_) => None,
            };
            match number {
                Some(n) => params.push(terminfo::expand::Parameter::Number(n)),
                None => ok = false,
            }
            ok
        });
    }
    if !ok {
        return badarg(call);
    }
    let expanded = if params.is_empty() {
        cap
    } else {
        use terminfo::Expand as _;
        let mut out = Vec::new();
        let mut context = terminfo::expand::Context::default();
        if cap
            .as_slice()
            .expand(&mut out, &params, &mut context)
            .is_err()
        {
            return errno_error(call, "tparm", rustix::io::Errno::INVAL);
        }
        out
    };
    let output = strip_padding(&expanded);
    call.return_ok_built(|b| b.bytes(&output))
}

pub(crate) fn impl_tinfo_nif_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    use crate::prim_tty_caps::{BOOLEAN, NUMBER, STRING};

    fn table<'call>(
        b: &mut dreamvm_core_bif::compat_v1_shim::CompatNativeBuild<'_, 'call>,
        caps: &[(&str, &str, &str)],
    ) -> Result<CompatBuilt<'call>, dreamvm_core_bif::compat_v1_shim::CompatBuildErr> {
        // `tty_tinfo_make_map` conses in table order, so the list is reversed.
        let mut entries = Vec::with_capacity(caps.len());
        for &(name, code, full) in caps.iter().rev() {
            let pairs = [
                (b.atom_str("name")?, b.string_charlist(name)?),
                (b.atom_str("code")?, b.string_charlist(code)?),
                (b.atom_str("full_name")?, b.string_charlist(full)?),
            ];
            entries.push(b.map_from_pairs(&pairs)?);
        }
        b.proper_list(&entries)
    }

    call.return_built(|b| {
        let pairs = [
            (b.atom_str("bool")?, table(b, BOOLEAN)?),
            (b.atom_str("num")?, table(b, NUMBER)?),
            (b.atom_str("str")?, table(b, STRING)?),
        ];
        b.map_from_pairs(&pairs)
    })
}

// ---------------------------------------------------------------------------
// Read readiness (`enif_select`)
// ---------------------------------------------------------------------------

/// One armed read-readiness request.
#[derive(Clone, Debug)]
pub struct TtySelect {
    /// The process `tty_select/2` or `read_nif/3` ran in.
    pub target_pid: RawWord,
    /// The tty resource's custody; the message carries the same handle term.
    pub tty: ColdRef,
    /// The `HDR_LOCAL_REF` id of the select reference.
    pub select_ref: u64,
}

/// Delivers `{select, Tty, Ref, ready_input}` for one [`TtySelect`].
pub type TtySelectSink = Arc<dyn Fn(TtySelect) + Send + Sync>;

static SELECT_SINK: RwLock<Option<TtySelectSink>> = RwLock::new(None);

/// Installs or clears the delivery for read readiness. Standard input is one
/// per OS process, so the last VM to install a sink receives it.
pub fn set_select_sink(sink: Option<TtySelectSink>) {
    *SELECT_SINK.write().unwrap_or_else(PoisonError::into_inner) = sink;
}

struct InputWaiter {
    armed: Mutex<Option<TtySelect>>,
    wake: Condvar,
}

fn waiter() -> &'static InputWaiter {
    static WAITER: OnceLock<&'static InputWaiter> = OnceLock::new();
    WAITER.get_or_init(|| {
        let waiter: &'static InputWaiter = Box::leak(Box::new(InputWaiter {
            armed: Mutex::new(None),
            wake: Condvar::new(),
        }));
        let _ = std::thread::Builder::new()
            .name("dream-tty-input".to_owned())
            .spawn(move || input_thread(waiter));
        waiter
    })
}

fn stdin_ready(timeout: Duration) -> bool {
    let stdin = rustix::stdio::stdin();
    let mut fds = [rustix::event::PollFd::new(
        &stdin,
        rustix::event::PollFlags::IN
            | rustix::event::PollFlags::HUP
            | rustix::event::PollFlags::ERR,
    )];
    let timeout = rustix::event::Timespec::try_from(timeout).unwrap_or_default();
    matches!(rustix::event::poll(&mut fds, Some(&timeout)), Ok(n) if n > 0)
}

/// Arms a one-shot notification, replacing any earlier one.
fn arm_select(request: TtySelect) {
    let waiter = waiter();
    *waiter.armed.lock().unwrap_or_else(PoisonError::into_inner) = Some(request);
    waiter.wake.notify_one();
}

fn input_thread(waiter: &'static InputWaiter) {
    const POLL: Duration = Duration::from_millis(100);
    loop {
        {
            let mut armed = waiter.armed.lock().unwrap_or_else(PoisonError::into_inner);
            while armed.is_none() {
                armed = waiter
                    .wake
                    .wait(armed)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        // While the break menu owns the keyboard, input belongs to it.
        if break_active() || !stdin_ready(POLL) {
            if break_active() {
                std::thread::sleep(POLL);
            }
            continue;
        }
        let request = waiter
            .armed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let sink = SELECT_SINK
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let (Some(request), Some(sink)) = (request, sink) {
            sink(request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tputs_drops_padding() {
        assert_eq!(
            strip_padding(b"\x1b[?5h$<100/>\x1b[?5l"),
            b"\x1b[?5h\x1b[?5l"
        );
        assert_eq!(strip_padding(b"$<"), b"$<");
    }

    #[test]
    fn widths_follow_wcwidth() {
        assert_eq!(wcwidth(u32::from('a')), Some(1));
        assert_eq!(wcwidth(0x4E2D), Some(2));
        assert_eq!(wcwidth(0), Some(0));
        assert_eq!(wcwidth(0x07), None);
    }

    #[test]
    fn raw_mode_keeps_isig() {
        let Ok(pty) =
            rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
        else {
            return;
        };
        let Ok(original) = termios::tcgetattr(&pty) else {
            return;
        };
        let raw = raw_mode(&original);
        assert!(
            !raw.local_modes
                .contains(LocalModes::ICANON | LocalModes::ECHO)
        );
        assert!(!raw.output_modes.contains(OutputModes::OPOST));
        assert_eq!(
            raw.local_modes.contains(LocalModes::ISIG),
            original.local_modes.contains(LocalModes::ISIG)
        );
    }

    #[test]
    fn capabilities_resolve_through_the_ncurses_tables() {
        let string = |name: &str| {
            crate::prim_tty_caps::STRING
                .iter()
                .find(|(n, _, _)| *n == name)
                .map(|&(_, _, full)| full)
        };
        assert_eq!(string("kcuu1"), Some("key_up"));
        assert_eq!(string("cols"), None);
        assert_eq!(termcap_full_name("co"), Some("columns"));
        // ncurses keeps obsolete termcap capabilities under an `OT` name.
        assert_eq!(termcap_full_name("kn"), Some("number_of_function_keys"));
    }
}
