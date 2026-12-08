//! `prim_tty` NIFs (`erts/emulator/nifs/common/prim_tty_nif.c`).
//!
//! OTP's `prim_tty` module drives the terminal through these functions. The
//! process-wide state they share with the rest of the runtime (the initial
//! termios snapshot, the break-menu stdin gate) lives in [`crate::prim_tty`].
//!
//! `tty_select/2` and `read_nif/3` re-arm a one-shot read readiness
//! notification, as `enif_select(ERL_NIF_SELECT_READ)` does: a dedicated
//! input thread waits for stdin and hands `{select, Tty, Ref, ready_input}`
//! to the sink the host installs with [`install_select_sink`]. No scheduler thread
//! waits for terminal input; `read_nif/3` reads only bytes that are ready.

use std::os::fd::BorrowedFd;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::cold_resources::{ColdRef, ResourceArc};
use dreamvm_core_word::RawWord;
use rustix::termios::{self, InputModes, LocalModes, OutputModes, SpecialCodeIndex, Termios};

use crate::prim_tty::{StdStream, break_active, enter_raw_mode, leave_raw_mode, stdin_read_gate};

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
    /// Whether `tty_init/2` put the terminal in raw mode. The terminal's original mode is
    /// kept per terminal, not per resource, by [`crate::prim_tty`].
    modified: bool,
}

/// The `TTYResource` behind the terms `tty_create/1` returns.
pub struct TtyResource {
    out: StdStream,
    state: Mutex<TtyState>,
}

impl TtyResource {
    fn new(out: StdStream) -> Self {
        let mode = if termios::tcgetattr(out.borrowed()).is_ok() {
            TtyMode::Disabled
        } else {
            TtyMode::Unavailable
        };
        Self {
            out,
            state: Mutex::new(TtyState {
                mode,
                modified: false,
            }),
        }
    }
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
) -> Option<(Arc<dyn core::any::Any + Send + Sync>, usize, &'static str)> {
    let out = match spec_bytes.first().copied()? {
        0 => StdStream::Out,
        1 => StdStream::Err,
        _ => return None,
    };
    Some((
        Arc::new(TtyResource::new(out)),
        core::mem::size_of::<TtyResource>(),
        core::any::type_name::<TtyResource>(),
    ))
}

fn tty_res(env: &CoreBifEnv<'_, '_, '_>, arg: Option<RawWord>) -> Option<ResourceArc<TtyResource>> {
    env.get_resource_arc::<TtyResource>(arg?)
}

fn tty_arg(env: &CoreBifEnv<'_, '_, '_>, arg: Option<RawWord>) -> Option<Arc<TtyResource>> {
    tty_res(env, arg).map(|res| Arc::clone(res.as_arc()))
}

/// The tty resource's custody, which an armed select holds until it delivers.
fn tty_handle(env: &CoreBifEnv<'_, '_, '_>, arg: Option<RawWord>) -> Option<ColdRef> {
    tty_res(env, arg)?.cold_ref().cloned()
}

fn std_stream(env: &CoreBifEnv<'_, '_, '_>, arg: Option<RawWord>) -> Option<Option<StdStream>> {
    match env.atom_str(arg?)?.as_str() {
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

/// The ERTS errno name of a host writer's `error`. A writer error that carries
/// no OS errno is named by its kind, as `eio` when no closer name exists.
fn io_error_name(error: &std::io::Error) -> String {
    match rustix::io::Errno::from_io_error(error) {
        Some(errno) => errno_name(errno),
        None if error.kind() == std::io::ErrorKind::BrokenPipe => "epipe".to_owned(),
        None => "eio".to_owned(),
    }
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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    function: &str,
    errno: rustix::io::Errno,
) -> BifRet<'call> {
    let name = errno_name(errno);
    let (Ok(f), Ok(e)) = (env.intern_atom(function), env.intern_atom(&name)) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let Ok(tup) = env.alloc_tuple(&[f, e]) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    env.ret_error_tuple(tup)
}

pub(crate) fn impl_isatty_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(stream) = std_stream(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let fd = fd_of(stream);
    if termios::isatty(fd) {
        return env.ret_atom_str("true");
    }
    match termios::tcgetattr(fd) {
        Err(rustix::io::Errno::NOTTY | rustix::io::Errno::INVAL) | Ok(_) => {
            env.ret_atom_str("false")
        }
        Err(_) => env.ret_atom_str("ebadf"),
    }
}

pub(crate) fn impl_tty_create_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // Only stdout or stderr: `tty_get_fd` must succeed and not name fd 0.
    let Some(Some(out)) = std_stream(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let tty = env.alloc_resource(TtyResource::new(out));
    env.ret_ok_tuple(tty)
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

fn map_atom_value(env: &CoreBifEnv<'_, '_, '_>, map: RawWord, key: &str) -> Option<Option<String>> {
    let mut found = None;
    env.try_for_each_map_entry::<()>(map, |k, v| {
        if env.atom_str(k).as_deref() == Some(key) {
            found = Some(env.atom_str(v));
            return Ok(false);
        }
        Ok(true)
    })
    .ok()??;
    found
}

pub(crate) fn impl_tty_init_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(options) = args
        .get(1)
        .map(|v| v.raw(BIF_RAW))
        .filter(|&w| env.is_map(w))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(tty) = tty_arg(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(input) = map_atom_value(env, options, "input") else {
        return BifRet::err(BifErr::BadArg);
    };
    let raw = input.as_deref() == Some("raw");
    let mut state = tty.state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.mode == TtyMode::Unavailable {
        return if raw {
            drop(state);
            env.ret_error_atom("enotsup")
        } else {
            drop(state);
            env.ret_atom_str("ok")
        };
    }
    state.mode = if raw {
        TtyMode::Enabled
    } else {
        TtyMode::Disabled
    };
    let changed = if raw {
        enter_raw_mode(tty.out, raw_mode)
    } else if state.modified {
        leave_raw_mode(tty.out)
    } else {
        Ok(())
    };
    if let Err((function, errno)) = changed {
        drop(state);
        return errno_error(env, function, errno);
    }
    state.modified = raw;
    drop(state);
    env.ret_atom_str("ok")
}

/// `setlocale/1`. Like OTP, this sets the host process's `LC_CTYPE` locale,
/// also when an embedded VM opens a terminal.
pub(crate) fn impl_setlocale_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if tty_arg(env, args.first().map(|v| v.raw(BIF_RAW))).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    // `setlocale(LC_CTYPE, "")` then `nl_langinfo(CODESET) == "UTF-8"`; on
    // Windows OTP switches the console to UTF-8 and answers true.
    #[cfg(unix)]
    let utf8 = crate::locale_ffi::ctype_is_utf8();
    #[cfg(not(unix))]
    let utf8 = true;
    env.ret_atom_str(if utf8 { "true" } else { "false" })
}

pub(crate) fn impl_tty_encoding_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_atom_str("utf8")
}

pub(crate) fn impl_tty_is_open_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if tty_arg(env, args.first().map(|v| v.raw(BIF_RAW))).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(stream) = std_stream(env, args.get(1).map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let fd = fd_of(stream);
    let mut fds = [rustix::event::PollFd::new(
        &fd,
        rustix::event::PollFlags::HUP,
    )];
    match rustix::event::poll(&mut fds, Some(&rustix::event::Timespec::default())) {
        Err(errno) => errno_error(env, "tty_is_open", errno),
        Ok(0) => env.ret_atom_str("true"),
        Ok(_) if fds[0].revents().contains(rustix::event::PollFlags::HUP) => {
            env.ret_atom_str("false")
        }
        Ok(_) => BifRet::err(BifErr::BadArg),
    }
}

pub(crate) fn impl_tty_window_size_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(tty) = tty_arg(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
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
        return env.ret_error_atom("enotsup");
    }
    let w = env.alloc_i64(width.unwrap_or(-1));
    let h = env.alloc_i64(height.unwrap_or(-1));
    let Ok(tup) = env.alloc_tuple(&[w, h]) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    env.ret_ok_tuple(tup)
}

/// Where `write_nif/2` sends a VM's terminal output: `(is_stderr, bytes)`.
///
/// A write error is returned to `prim_tty` as `{error, Errno}`, as a failed
/// `writev` is in OTP, so a closed stdout reader stops `user_drv`'s writer.
pub type TtyOutput = Arc<dyn Fn(bool, &[u8]) -> std::io::Result<()> + Send + Sync>;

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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(tty) = tty_arg(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(bytes) = args
        .get(1)
        .and_then(|w| crate::core_bifs::flatten_iodata_ref(env, w.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(output) = THREAD_OUTPUT.with(|cell| cell.borrow().clone()) {
        return match output(tty.out == StdStream::Err, &bytes) {
            Ok(()) => env.ret_atom_str("ok"),
            Err(error) => env.ret_error_atom(&io_error_name(&error)),
        };
    }
    let mut rest: &[u8] = &bytes;
    while !rest.is_empty() {
        match rustix::io::write(tty.out.borrowed(), rest) {
            Ok(n) => rest = &rest[n..],
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
            Err(errno) => {
                let name = errno_name(errno);
                return env.ret_error_atom(&name);
            }
        }
    }
    env.ret_atom_str("ok")
}

/// The byte count of one read: `enif_get_uint64` admits any unsigned 64-bit
/// count and the NIF caps it at 1024 afterwards.
fn read_limit(env: &CoreBifEnv<'_, '_, '_>, count: RawWord) -> Option<usize> {
    env.as_u64(count).map(|n| n.min(1024) as usize)
}

/// What a read of ready input comes to, as `prim_tty_nif.c` settles it on Unix: the
/// bytes read, nothing yet for `EAGAIN` or `EINTR`, `Err(None)` for end of input,
/// which is the same whatever the count asked for, or the failing errno.
fn ready_read_outcome(read: rustix::io::Result<usize>) -> Result<usize, Option<rustix::io::Errno>> {
    match read {
        Ok(0) => Err(None),
        Ok(n) => Ok(n),
        Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => Ok(0),
        Err(errno) => Err(Some(errno)),
    }
}

pub(crate) fn impl_read_nif_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let target_pid = env.meta.self_pid;
    let Some(tty) = tty_handle(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(limit) = args.get(2).and_then(|n| read_limit(env, n.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(select_ref) = args
        .get(1)
        .and_then(|r| env.local_ref_parts(r.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let waiter = match input_waiter() {
        Ok(waiter) => waiter,
        Err(e) => return BifRet::err(e),
    };

    match read_ready_input(env, rustix::stdio::stdin(), limit) {
        Err(e) => BifRet::err(e),
        Ok(ReadInput::Closed) => env.ret_error_atom("closed"),
        Ok(ReadInput::Failed(errno)) => errno_error(env, "read", errno),
        Ok(ReadInput::Bytes(bin)) => {
            // A reader that got `system_limit` instead has no use for this message.
            waiter.arm(TtySelect {
                target_pid,
                tty,
                select_ref,
            });
            env.ret_ok_tuple(bin)
        }
    }
}

/// Heap words of the `{ok, Binary}` tuple built around a read's binary.
const OK_TUPLE_WORDS: usize = 3;

/// What one `read_nif/3` read of `input` produced.
#[derive(Debug)]
enum ReadInput {
    /// A binary of the bytes read, possibly none.
    Bytes(RawWord),
    /// End of input.
    Closed,
    /// The `read` failed.
    Failed(rustix::io::Errno),
}

/// Reads up to `limit` bytes of `input` that are ready into a binary, as `prim_tty_nif.c` does
/// on Unix: the binary's storage is taken first (`system_limit` when the isolate has no room),
/// so a refusal returns before the descriptor is touched and no input is consumed and lost.
fn read_ready_input(
    env: &mut CoreBifEnv<'_, '_, '_>,
    input: BorrowedFd<'_>,
    limit: usize,
) -> Result<ReadInput, BifErr> {
    let mut ended = None;
    let bin = env.alloc_bytes_filled(limit, OK_TUPLE_WORDS, |buf| {
        let _gate = stdin_read_gate();
        let read = if break_active() || !fd_ready(input, Duration::ZERO) {
            Ok(0)
        } else {
            ready_read_outcome(rustix::io::read(input, buf))
        };
        read.unwrap_or_else(|end| {
            ended = Some(end);
            0
        })
    })?;
    Ok(match ended {
        None => ReadInput::Bytes(bin),
        Some(None) => ReadInput::Closed,
        Some(Some(errno)) => ReadInput::Failed(errno),
    })
}

pub(crate) fn impl_tty_select_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let target_pid = env.meta.self_pid;
    let Some(tty) = tty_handle(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(select_ref) = args
        .get(1)
        .and_then(|r| env.local_ref_parts(r.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match input_waiter() {
        Ok(waiter) => waiter.arm(TtySelect {
            target_pid,
            tty,
            select_ref,
        }),
        Err(e) => return BifRet::err(e),
    }
    env.ret_atom_str("ok")
}

// ---------------------------------------------------------------------------
// Character classification
// ---------------------------------------------------------------------------

pub(crate) fn impl_isprint_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // C `isprint((char) i)`: the printable ASCII range.
    let Some(c) = args.first().and_then(|t| env.as_isize(t.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    env.ret_atom_str(if (0x20..=0x7E).contains(&c) {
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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(cp) = args
        .first()
        .and_then(|t| env.as_isize(t.raw(BIF_RAW)))
        .and_then(|c| i32::try_from(c).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match u32::try_from(cp).ok().and_then(wcwidth) {
        Some(width) => {
            let w = env.alloc_i64(width as i64);
            env.ret_raw(w)
        }
        None => env.ret_error_atom("not_printable"),
    }
}

pub(crate) fn impl_wcswidth_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(bytes) = args
        .first()
        .and_then(|w| crate::core_bifs::flatten_iodata_ref(env, w.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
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
            None => return env.ret_error_atom("not_printable"),
        }
    }
    let w = env.alloc_i64(width as i64);
    env.ret_ok_tuple(w)
}

pub(crate) fn impl_sizeof_wchar_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_raw(RawWord::small(4))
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
fn cap_name(env: &mut CoreBifEnv<'_, '_, '_>, arg: Option<RawWord>) -> Option<String> {
    let mut bytes = crate::core_bifs::flatten_iodata_ref(env, arg?)?;
    if let Some(nul) = bytes.iter().position(|b| *b == 0) {
        bytes.truncate(nul);
    }
    String::from_utf8(bytes).ok()
}

pub(crate) fn impl_setupterm_nif_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    // `setupterm(NULL, -1, &errret)` reads `$TERM` from the environment.
    match terminfo::Database::from_env() {
        Ok(db) => {
            *TERMINFO.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(db));
            env.ret_atom_str("ok")
        }
        Err(_) => errno_error(env, "setupterm", rustix::io::Errno::NOENT),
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
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(code) = cap_name(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let value = database()
        .zip(termcap_full_name(&code))
        .and_then(|(db, full)| match db.raw(full) {
            Some(terminfo::Value::Number(n)) => Some(i64::from(*n)),
            _ => None,
        })
        .unwrap_or(-1);
    let w = env.alloc_i64(value);
    env.ret_raw(w)
}

pub(crate) fn impl_tigetflag_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(code) = cap_name(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let set = database()
        .zip(termcap_full_name(&code))
        .is_some_and(|(db, full)| matches!(db.raw(full), Some(terminfo::Value::True)));
    env.ret_atom_str(if set { "true" } else { "false" })
}

pub(crate) fn impl_tigetstr_nif_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(name) = cap_name(env, args.first().map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    // `tigetstr` takes a terminfo name; `(char *) -1` marks a name that is
    // not a string capability.
    let Some(&(_, _, full)) = crate::prim_tty_caps::STRING
        .iter()
        .find(|(n, _, _)| *n == name.as_str())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match database().and_then(|db| match db.raw(full) {
        Some(terminfo::Value::String(s)) => Some(s.clone()),
        _ => None,
    }) {
        Some(value) => match env.alloc_bytes(&value) {
            Ok(bin) => env.ret_ok_tuple(bin),
            Err(e) => BifRet::err(e),
        },
        None => env.ret_atom_str("false"),
    }
}

/// Removes `$<delay>` padding as ncurses `tputs` does with no output speed
/// set. A delay starts at `$<` followed by a digit or `.` when a `>` follows
/// somewhere later; it is digits, an optional `.` fraction, and any `*` or `/`
/// flags, and is dropped together with the one byte after it (normally `>`).
/// Any other `$` passes through with the byte after it.
fn strip_padding(input: &[u8]) -> Vec<u8> {
    let last_gt = memchr::memrchr(b'>', input);
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] != b'$' {
            out.push(input[i]);
            i += 1;
            continue;
        }
        if input.get(i + 1) != Some(&b'<') {
            out.extend_from_slice(&input[i..input.len().min(i + 2)]);
            i += 2;
            continue;
        }
        let mut j = i + 2;
        let opens_delay = input
            .get(j)
            .is_some_and(|b| b.is_ascii_digit() || *b == b'.');
        if !opens_delay || !last_gt.is_some_and(|pos| pos >= j) {
            out.extend_from_slice(b"$<");
            i = j;
            continue;
        }
        while input.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if input.get(j) == Some(&b'.') {
            j += 1;
            while input.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
        }
        while matches!(input.get(j), Some(b'*' | b'/')) {
            j += 1;
        }
        i = j + 1;
    }
    out
}

/// The most `tparm` parameters `tputs_nif/2` takes.
const TPARM_MAX_PARAMS: usize = 9;

pub(crate) fn impl_tputs_nif_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    use dreamvm_core_bif::term_ops::ListItem;
    let Some(mut cap) = args
        .first()
        .and_then(|w| crate::core_bifs::flatten_iodata_ref(env, w.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(nul) = cap.iter().position(|b| *b == 0) {
        cap.truncate(nul);
    }
    let mut params = Vec::new();
    let mut ok = true;
    if let Some(list) = args.get(1).map(|v| v.raw(BIF_RAW)) {
        // Visiting one parameter past the limit rejects a longer list. A
        // parameter is a C `long` that ncurses narrows to `int`, so it wraps.
        env.visit_list(list, TPARM_MAX_PARAMS + 1, |item| {
            let number = match item {
                ListItem::Element(head) => env.as_i64(head).map(|n| n as i32),
                ListItem::ImproperTail(_) => None,
            };
            match number {
                Some(n) => params.push(terminfo::expand::Parameter::Number(n)),
                None => ok = false,
            }
            ok
        });
    }
    if !ok || params.len() > TPARM_MAX_PARAMS {
        return BifRet::err(BifErr::BadArg);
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
            return errno_error(env, "tparm", rustix::io::Errno::INVAL);
        }
        out
    };
    let output = strip_padding(&expanded);
    match env.alloc_bytes(&output) {
        Ok(bin) => env.ret_ok_tuple(bin),
        Err(e) => BifRet::err(e),
    }
}

pub(crate) fn impl_tinfo_nif_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    use crate::prim_tty_caps::{BOOLEAN, NUMBER, STRING};

    fn table(
        env: &mut CoreBifEnv<'_, '_, '_>,
        caps: &[(&str, &str, &str)],
    ) -> Result<RawWord, BifErr> {
        let name_key = env.intern_atom("name")?;
        let code_key = env.intern_atom("code")?;
        let full_key = env.intern_atom("full_name")?;
        // `tty_tinfo_make_map` conses in table order, so the list is reversed.
        let mut entries = Vec::with_capacity(caps.len());
        for &(name, code, full) in caps.iter().rev() {
            let pairs = [
                (name_key, env.alloc_charlist(name)?),
                (code_key, env.alloc_charlist(code)?),
                (full_key, env.alloc_charlist(full)?),
            ];
            entries.push(env.alloc_map_from_pairs(&pairs)?);
        }
        env.alloc_proper_list(&entries)
    }

    let res = (|| -> Result<RawWord, BifErr> {
        let pairs = [
            (env.intern_atom("bool")?, table(env, BOOLEAN)?),
            (env.intern_atom("num")?, table(env, NUMBER)?),
            (env.intern_atom("str")?, table(env, STRING)?),
        ];
        env.alloc_map_from_pairs(&pairs)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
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
    /// The `(payload, word1)` parts of the `HDR_LOCAL_REF` select reference.
    pub select_ref: (u32, u64),
}

/// What became of one [`TtySelect`] handed to a [`TtySelectSink`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TtySelectDelivery {
    /// The target process has the message.
    Delivered,
    /// The VM or the process that asked is gone, so the request is dropped.
    VmOrTargetGone,
    /// No sink is installed, so the request stays armed for a later try.
    NoSink,
}

/// Delivers `{select, Tty, Ref, ready_input}` for one [`TtySelect`].
pub type TtySelectSink = Arc<dyn Fn(&TtySelect) -> TtySelectDelivery + Send + Sync>;

static SELECT_SINK: OnceLock<TtySelectSink> = OnceLock::new();

/// Installs the process-wide delivery for read readiness, which every VM in
/// the process shares. The first sink stays; later calls change nothing.
pub fn install_select_sink(sink: TtySelectSink) {
    let _ = SELECT_SINK.set(sink);
}

/// Drops the armed request when its tty belongs to the resource table
/// `table_id`, whether or not input ever arrives. Returns whether it did.
pub fn clear_armed_for_table(table_id: usize) -> bool {
    WAITER.clear_for_table(table_id)
}

struct ArmedSelect {
    /// The armed request and the generation [`InputWaiter::arm`] gave it.
    request: Option<(u64, TtySelect)>,
    last_gen: u64,
}

/// Holds the one armed request: a process has one standard input, so the
/// latest request replaces an earlier one, another VM's included.
struct InputWaiter {
    armed: Mutex<ArmedSelect>,
    wake: Condvar,
}

static WAITER: InputWaiter = InputWaiter::new();

impl InputWaiter {
    const fn new() -> Self {
        Self {
            armed: Mutex::new(ArmedSelect {
                request: None,
                last_gen: 0,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ArmedSelect> {
        self.armed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Arms a one-shot notification, replacing any earlier one.
    fn arm(&self, request: TtySelect) {
        let replaced = {
            let mut armed = self.lock();
            armed.last_gen += 1;
            let generation = armed.last_gen;
            armed.request.replace((generation, request))
        };
        self.wake.notify_one();
        // Releasing a tty's custody can run its finalizer, so no lock is held.
        drop(replaced);
    }

    /// Removes the armed request if `retire` accepts it, and drops it unlocked.
    fn retire_if(&self, retire: impl FnOnce(&(u64, TtySelect)) -> bool) -> bool {
        let retired = self.lock().request.take_if(|armed| retire(armed));
        retired.is_some()
    }

    fn clear_for_table(&self, table_id: usize) -> bool {
        self.retire_if(|(_, request)| request.tty.table_id() == table_id)
    }

    /// Hands the armed request to `sink`, which runs without a lock, and
    /// returns whether the request is settled. Without a sink it stays armed
    /// for a later readiness. A request armed while the sink ran stays armed.
    fn deliver(&self, sink: Option<&TtySelectSink>) -> bool {
        let Some((sampled, request)) = self.lock().request.clone() else {
            return false;
        };
        match sink.map_or(TtySelectDelivery::NoSink, |sink| sink(&request)) {
            TtySelectDelivery::Delivered | TtySelectDelivery::VmOrTargetGone => {
                self.retire_if(|(generation, _)| *generation == sampled);
                true
            }
            TtySelectDelivery::NoSink => false,
        }
    }
}

/// The input thread's waiter, starting the thread on first use. A thread the
/// host cannot start is `system_limit`, and the next call tries again.
fn input_waiter() -> Result<&'static InputWaiter, BifErr> {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let mut started = STARTED.lock().unwrap_or_else(PoisonError::into_inner);
    if !*started {
        std::thread::Builder::new()
            .name("dream-tty-input".to_owned())
            .spawn(|| input_thread(&WAITER))
            .map_err(|_| BifErr::SystemLimit)?;
        *started = true;
    }
    Ok(&WAITER)
}

fn fd_ready(fd: BorrowedFd<'_>, timeout: Duration) -> bool {
    let mut fds = [rustix::event::PollFd::new(
        &fd,
        rustix::event::PollFlags::IN
            | rustix::event::PollFlags::HUP
            | rustix::event::PollFlags::ERR,
    )];
    let timeout = rustix::event::Timespec::try_from(timeout).unwrap_or_default();
    matches!(rustix::event::poll(&mut fds, Some(&timeout)), Ok(n) if n > 0)
}

fn input_thread(waiter: &'static InputWaiter) {
    const POLL: Duration = Duration::from_millis(100);
    loop {
        {
            let mut armed = waiter.lock();
            while armed.request.is_none() {
                armed = waiter
                    .wake
                    .wait(armed)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        // While the break menu owns the keyboard, input belongs to it.
        if break_active() || !fd_ready(rustix::stdio::stdin(), POLL) {
            if break_active() {
                std::thread::sleep(POLL);
            }
            continue;
        }
        if !waiter.deliver(SELECT_SINK.get()) {
            std::thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each pair is what pinned OTP's `prim_tty:tputs(Cap, [])` returns.
    #[test]
    fn tputs_drops_padding_as_ncurses_does() {
        let cases: [(&[u8], &[u8]); 25] = [
            (b"\x1b[?5h$<100/>\x1b[?5l", b"\x1b[?5h\x1b[?5l"),
            (b"a$<5>b", b"ab"),
            (b"a$<5x>b", b"a>b"),
            (b"a$<.>b", b"ab"),
            (b"a$<5.55>b", b"ab"),
            (b"a$<5*/*>b", b"ab"),
            (b"a$<*>b", b"a$<*>b"),
            (b"a$<5>", b"a"),
            (b"a$", b"a$"),
            (b"a$x", b"a$x"),
            (b"a$<5 >b", b"a>b"),
            (b"a$<5>>b", b"a>b"),
            (b"a$<5x", b"a$<5x"),
            (b"a$<1>$<2>b", b"ab"),
            (b"a$<x>b>", b"a$<x>b>"),
            (b"a$<5.x>b", b"a>b"),
            (b"a$$<5>b", b"a$$<5>b"),
            (b"a$<5*x>b", b"a>b"),
            (b"a$<5/>c", b"ac"),
            (b"a$<", b"a$<"),
            (b"a$<5", b"a$<5"),
            (b"a$<.5>b", b"ab"),
            (b"a$<5>$", b"a$"),
            (b"a$<5yz>b", b"az>b"),
            (b"a$<abc>b", b"a$<abc>b"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                strip_padding(input),
                expected,
                "{}",
                String::from_utf8_lossy(input)
            );
        }
        // Repeated unclosed `$<1` tokens without `>` must scan in O(N) time.
        let pathological = b"$<1".repeat(200_000);
        assert_eq!(strip_padding(&pathological), pathological);
    }

    /// A read whose result cannot be allocated returns before it touches the descriptor, so
    /// the terminal input it would have consumed is still there for the next read.
    #[test]
    fn a_refused_read_leaves_the_terminal_input_unread() {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::AtomTable;
        use std::os::fd::AsFd;

        let (master, slave) = crate::prim_tty::open_pty();
        // A canonical-mode terminal hands its input over once a line is complete.
        let input = format!("{}\n", "x".repeat(200));
        rustix::io::write(&master, input.as_bytes()).expect("type into the terminal");

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(256, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let tight = Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 100,
                    max_total_bytes: 8192,
                    ..IsolateMemoryQuota::default()
                }));
                let refused = with_isolate_quota(Some(&tight), || {
                    read_ready_input(&mut env, slave.as_fd(), 1024)
                });
                assert_eq!(refused.map(|_| ()), Err(BifErr::SystemLimit));

                // Reading again, with room, returns every byte of the first line.
                let Ok(ReadInput::Bytes(bin)) = read_ready_input(&mut env, slave.as_fd(), 1024)
                else {
                    panic!("the retried read should return the input");
                };
                let bytes = env.copy_aligned_bitstring_bytes(bin).expect("a binary");
                assert_eq!(bytes, input.as_bytes());

                // With nothing more typed, a read is ready-less and returns no bytes.
                let Ok(ReadInput::Bytes(none)) = read_ready_input(&mut env, slave.as_fd(), 1024)
                else {
                    panic!("an idle terminal reads as an empty binary");
                };
                assert_eq!(env.copy_aligned_bitstring_bytes(none).unwrap(), b"");
            })
            .unwrap();
    }

    #[test]
    fn read_count_admits_any_unsigned_64_bit_value_and_caps_it() {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::bigint::from_sign_and_limbs;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::AtomTable;

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(256, 0);
        owner
            .with_bif_ctx(|ctx| {
                let env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let mut big = |negative: bool, limbs: &[u64]| {
                    from_sign_and_limbs(&mut env.ctx.heap, negative, limbs)
                };
                let (u64_max, i64_edge, negative, too_big) = (
                    big(false, &[u64::MAX]),
                    big(false, &[1 << 63]),
                    big(true, &[1]),
                    big(false, &[0, 1]),
                );
                assert_eq!(read_limit(&env, RawWord::small(0)), Some(0));
                assert_eq!(read_limit(&env, RawWord::small(7)), Some(7));
                assert_eq!(read_limit(&env, RawWord::small(5000)), Some(1024));
                assert_eq!(read_limit(&env, i64_edge), Some(1024));
                assert_eq!(read_limit(&env, u64_max), Some(1024));
                assert_eq!(read_limit(&env, RawWord::small(-1)), None);
                assert_eq!(read_limit(&env, negative), None);
                assert_eq!(read_limit(&env, too_big), None);
            })
            .unwrap();
    }

    /// `prim_tty:reader_loop/2` forwards a `{read, 0}` request unchanged, so a ready
    /// read that returns nothing is end of input for a zero count as for any other.
    #[test]
    fn a_ready_read_that_returns_no_bytes_is_closed_for_any_count() {
        use rustix::io::Errno;

        assert_eq!(ready_read_outcome(Ok(0)), Err(None));
        assert_eq!(ready_read_outcome(Ok(5)), Ok(5));
        assert_eq!(ready_read_outcome(Err(Errno::AGAIN)), Ok(0));
        assert_eq!(ready_read_outcome(Err(Errno::INTR)), Ok(0));
        assert_eq!(ready_read_outcome(Err(Errno::IO)), Err(Some(Errno::IO)));

        // End of input, read into a zero-length buffer as `{read, 0}` does.
        let null = std::fs::File::open("/dev/null").expect("open /dev/null");
        assert_eq!(
            ready_read_outcome(rustix::io::read(&null, &mut [0u8; 0][..])),
            Err(None)
        );
    }

    /// A request of `table` whose select reference is `id`.
    fn tty_select(
        table: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
        id: u64,
    ) -> TtySelect {
        let (tty, _arc) = table.alloc_resource_arc_sized(Arc::new(()), None, 0);
        TtySelect {
            target_pid: RawWord::nil(),
            tty,
            select_ref: (0, id),
        }
    }

    /// A sink that records each request's reference and answers `outcome`.
    fn recording_sink(outcome: TtySelectDelivery) -> (TtySelectSink, Arc<Mutex<Vec<u64>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let sink: TtySelectSink = Arc::new(move |ready: &TtySelect| {
            record.lock().unwrap().push(ready.select_ref.1);
            outcome
        });
        (sink, seen)
    }

    #[test]
    fn tty_readiness_without_a_sink_keeps_the_request_armed() {
        let table = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
        let waiter = InputWaiter::new();
        waiter.arm(tty_select(&table, 7));
        assert!(!waiter.deliver(None));
        let (absent, _) = recording_sink(TtySelectDelivery::NoSink);
        assert!(!waiter.deliver(Some(&absent)));

        let (sink, seen) = recording_sink(TtySelectDelivery::Delivered);
        assert!(waiter.deliver(Some(&sink)));
        assert!(!waiter.deliver(Some(&sink)), "a request is delivered once");
        assert_eq!(*seen.lock().unwrap(), [7]);
    }

    #[test]
    fn a_tty_request_whose_target_is_gone_is_tried_once() {
        let table = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
        let waiter = InputWaiter::new();
        waiter.arm(tty_select(&table, 7));
        let (sink, seen) = recording_sink(TtySelectDelivery::VmOrTargetGone);
        assert!(waiter.deliver(Some(&sink)));
        assert!(!waiter.deliver(Some(&sink)));
        assert_eq!(*seen.lock().unwrap(), [7]);
    }

    /// The process a message wakes can arm again before the sink returns.
    #[test]
    fn a_tty_request_armed_while_the_sink_runs_stays_armed() {
        for outcome in [
            TtySelectDelivery::Delivered,
            TtySelectDelivery::VmOrTargetGone,
        ] {
            let table = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
            let waiter = Arc::new(InputWaiter::new());
            waiter.arm(tty_select(&table, 1));
            let (rearm, next) = (Arc::clone(&waiter), tty_select(&table, 2));
            let sink: TtySelectSink = Arc::new(move |ready: &TtySelect| {
                assert_eq!(ready.select_ref.1, 1);
                rearm.arm(next.clone());
                outcome
            });
            assert!(waiter.deliver(Some(&sink)));

            let (sink, seen) = recording_sink(TtySelectDelivery::Delivered);
            assert!(waiter.deliver(Some(&sink)));
            assert_eq!(*seen.lock().unwrap(), [2]);
        }
    }

    #[test]
    fn clearing_a_table_drops_only_its_own_tty_request() {
        let ours = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
        let other = dreamvm_core_heap::cold_resources::SharedColdResourceTable::new();
        let waiter = InputWaiter::new();
        let request = tty_select(&ours, 7);
        let id = request.tty.id();
        waiter.arm(request);
        assert!(!waiter.clear_for_table(other.table_id()));
        assert!(ours.is_live(id), "the armed request holds its tty");
        assert!(waiter.clear_for_table(ours.table_id()));
        assert!(!ours.is_live(id), "the dropped request released its tty");
        assert!(!waiter.clear_for_table(ours.table_id()));
    }

    #[test]
    fn host_writer_errors_take_their_errno_names() {
        let os = std::io::Error::from_raw_os_error(rustix::io::Errno::PIPE.raw_os_error());
        assert_eq!(io_error_name(&os), "epipe");
        let kind = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        assert_eq!(io_error_name(&kind), "epipe");
        assert_eq!(io_error_name(&std::io::Error::other("sink")), "eio");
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
        let pty =
            rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
                .expect("open a pseudo-terminal");
        let original = termios::tcgetattr(&pty).expect("read pseudo-terminal modes");
        let raw = raw_mode(&original);
        assert!(
            !raw.local_modes
                .intersects(LocalModes::ICANON | LocalModes::ECHO)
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
