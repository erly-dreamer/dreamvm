//! Native host for the modern `socket` API through `prim_socket`.
//!
//! OTP's `socket.erl` delegates to `prim_socket.erl` and its `esock` NIF.
//! DREAM does not implement the C NIF ABI; this module hosts the supported
//! IPv4 and IPv6 stream/datagram operations and Unix-domain streams directly
//! in Rust.
//!
//! ## Public wrappers and private NIF entries
//!
//! `socket.erl` calls the `prim_socket` public functions (`prim_socket:open/4`,
//! `bind/2`, `connect/3`, `accept/2`, `send/4`, `recv/4`, ...) **cross-module**
//! (`call_ext`), which DREAM's merged BIF table dispatches. The
//! selected interpreter also intercepts local calls into declared `-nifs`
//! entries. Most socket operations still use public entry points, whose
//! parsers operate directly on the Erlang arguments. The private
//! `nif_supports/1` entry serves OTP's `prim_socket:init/0` at boot, so its
//! `persistent_term` encode tables reflect this host's numeric capabilities.
//!
//! ## Async stance (resilience: no `block_on` on a scheduler thread)
//!
//! Two styles of wait-bearing op coexist:
//!
//! - `send`, `recv`, `recvfrom`, `accept`, and `connect` implement OTP's
//!   `select` async protocol directly (see "Async select-protocol delivery"
//!   below). They never block:
//!   a non-blocking attempt runs on the scheduler thread and, on would-block,
//!   returns the operation's `select` result and arms an off-scheduler
//!   readiness future that delivers `{'$socket', Socket, select, Handle}` (or
//!   `abort`) when the fd is ready. This is *required* for the `nowait` /
//!   `select_handle` mode
//!   (`socket:recv(S, Len, nowait)` must return `{select, SelectInfo}`
//!   immediately, not block), and because `socket.erl` calls `prim_socket` with
//!   an indistinguishable `reference()` handle for both the nowait and the
//!   blocking paths, the blocking (`*_deadline`) path is driven by `socket.erl`'s
//!   own `receive`-loop off those same messages. Modern sendfile uses this
//!   protocol too and retains its file descriptor across `/4` continuations.
//! - UDP `sendto` uses the same nonblocking write-select discipline. On Unix,
//!   explicit asynchronous handles are select handles; completion handles are
//!   the Windows IOCP form and are not produced by this host.
//!
//! Host-side non-waiting ops (`bind`, `listen`, `shutdown`, `getopt`, endpoint
//! queries, metadata, and capability queries) stay synchronous. An `open`,
//! `accept`, `close`, or false-to-true `use_registry` transition yields one
//! scheduler turn when it emits a registry lifecycle message. That ordering
//! barrier makes the add/delete visible to the registry before the caller can
//! issue a following enumeration or monitor request, matching the native NIF's
//! send-before-return contract; it performs no blocking host work.
//!
//! This is a partial host. Closed-handle metadata, most socket options,
//! message-vector and ancillary I/O, local-domain datagram sockets, and several
//! cancellation paths still differ from standard OTP. `stream`, `dgram`,
//! `seqpacket`, and `raw` descriptors all open here, with the host deciding
//! which domain/type/protocol combinations it will actually create.
//!
//! ## Socket handle
//!
//! `socket.erl` represents a socket as `{'$socket', SockRef}` and guards
//! `is_reference(SockRef)`, so the handle must be a real `reference()` (not a
//! `Resource` like the `gen_tcp` path uses). `open`/`accept` mint a fresh
//! node-local reference (same global counter as `erlang:make_ref/0`) and key the
//! current VM's socket registry on the reference's id words.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalBoundedMapField, NativeBuild,
    NativeBuilt, NativeCall, NativeCallInstallRejection, RegionSetBoundedMapProjection,
    TermIntegerSignMagnitude, TermRef, TermRefListItem, TermRefListVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(all(test, feature = "term-heap-kernel-migration"))]
use dreamvm_resources::OwnedMessagePayload;
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;
use dreamvm_resources::native_message_inbox::{self, NativeMessageInbox};
use dreamvm_resources::socket_delivery;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{
    OwnedMessageBuildRecipe, OwnedMessageEnvelope, SocketRegistryAction, SocketSelectEvent,
    StagedToken,
};
use dreamvm_term::Pid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, ReprView, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use erly_symbols::Atom;

#[cfg(test)]
thread_local! {
    /// Per-test-thread proof that a rejected contextless open never reaches
    /// the host descriptor allocation boundary.
    static HOST_SOCKET_OPEN_ATTEMPTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
use tokio::net::tcp::{OwnedReadHalf as TcpOwnedReadHalf, OwnedWriteHalf as TcpOwnedWriteHalf};
use tokio::net::unix::{OwnedReadHalf as UnixOwnedReadHalf, OwnedWriteHalf as UnixOwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixDatagram, UnixListener, UnixStream};
use tokio::task::AbortHandle;

use crate::socket_ioctl::{self, IoctlShape};
use crate::trap::trap_io;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid ASCII atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok() -> Term {
    atom("ok")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![atom("ok"), inner])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn err_atom(reason: &str) -> Term {
    Term::tuple(vec![atom("error"), atom(reason)])
}

/// `{error, {invalid, What}}` -- the shape `prim_socket` uses for bad arguments.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn err_invalid(what: Term) -> Term {
    Term::tuple(vec![
        atom("error"),
        Term::tuple(vec![atom("invalid"), what]),
    ])
}

/// The symbolic name of a Linux `errno`, lowercased, as `erl_errno_id` (and
/// glibc's `strerrorname_np`) reports it.
///
/// The table is exhaustive rather than a curated subset: a missing entry is
/// not a missing feature but a *wrong* answer, and the earlier partial table
/// silently renamed every unlisted error `einval` -- so `socket:ioctl/3` on a
/// device that does not exist reported `einval` where OTP reports `enodev`.
#[cfg(target_os = "linux")]
fn errno_name(code: i32) -> Option<&'static str> {
    match code {
        libc::EPERM => Some("eperm"),
        libc::ENOENT => Some("enoent"),
        libc::ESRCH => Some("esrch"),
        libc::EINTR => Some("eintr"),
        libc::EIO => Some("eio"),
        libc::ENXIO => Some("enxio"),
        libc::E2BIG => Some("e2big"),
        libc::ENOEXEC => Some("enoexec"),
        libc::EBADF => Some("ebadf"),
        libc::ECHILD => Some("echild"),
        libc::EAGAIN => Some("eagain"),
        libc::ENOMEM => Some("enomem"),
        libc::EACCES => Some("eacces"),
        libc::EFAULT => Some("efault"),
        libc::ENOTBLK => Some("enotblk"),
        libc::EBUSY => Some("ebusy"),
        libc::EEXIST => Some("eexist"),
        libc::EXDEV => Some("exdev"),
        libc::ENODEV => Some("enodev"),
        libc::ENOTDIR => Some("enotdir"),
        libc::EISDIR => Some("eisdir"),
        libc::EINVAL => Some("einval"),
        libc::ENFILE => Some("enfile"),
        libc::EMFILE => Some("emfile"),
        libc::ENOTTY => Some("enotty"),
        libc::ETXTBSY => Some("etxtbsy"),
        libc::EFBIG => Some("efbig"),
        libc::ENOSPC => Some("enospc"),
        libc::ESPIPE => Some("espipe"),
        libc::EROFS => Some("erofs"),
        libc::EMLINK => Some("emlink"),
        libc::EPIPE => Some("epipe"),
        libc::EDOM => Some("edom"),
        libc::ERANGE => Some("erange"),
        libc::EDEADLOCK => Some("edeadlock"),
        libc::ENAMETOOLONG => Some("enametoolong"),
        libc::ENOLCK => Some("enolck"),
        libc::ENOSYS => Some("enosys"),
        libc::ENOTEMPTY => Some("enotempty"),
        libc::ELOOP => Some("eloop"),
        libc::ENOMSG => Some("enomsg"),
        libc::EIDRM => Some("eidrm"),
        libc::ECHRNG => Some("echrng"),
        libc::EL2NSYNC => Some("el2nsync"),
        libc::EL3HLT => Some("el3hlt"),
        libc::EL3RST => Some("el3rst"),
        libc::ELNRNG => Some("elnrng"),
        libc::EUNATCH => Some("eunatch"),
        libc::ENOCSI => Some("enocsi"),
        libc::EL2HLT => Some("el2hlt"),
        libc::EBADE => Some("ebade"),
        libc::EBADR => Some("ebadr"),
        libc::EXFULL => Some("exfull"),
        libc::ENOANO => Some("enoano"),
        libc::EBADRQC => Some("ebadrqc"),
        libc::EBADSLT => Some("ebadslt"),
        libc::EBFONT => Some("ebfont"),
        libc::ENOSTR => Some("enostr"),
        libc::ENODATA => Some("enodata"),
        libc::ETIME => Some("etime"),
        libc::ENOSR => Some("enosr"),
        libc::ENONET => Some("enonet"),
        libc::ENOPKG => Some("enopkg"),
        libc::EREMOTE => Some("eremote"),
        libc::ENOLINK => Some("enolink"),
        libc::EADV => Some("eadv"),
        libc::ESRMNT => Some("esrmnt"),
        libc::ECOMM => Some("ecomm"),
        libc::EPROTO => Some("eproto"),
        libc::EMULTIHOP => Some("emultihop"),
        libc::EDOTDOT => Some("edotdot"),
        libc::EBADMSG => Some("ebadmsg"),
        libc::EOVERFLOW => Some("eoverflow"),
        libc::ENOTUNIQ => Some("enotuniq"),
        libc::EBADFD => Some("ebadfd"),
        libc::EREMCHG => Some("eremchg"),
        libc::ELIBACC => Some("elibacc"),
        libc::ELIBBAD => Some("elibbad"),
        libc::ELIBSCN => Some("elibscn"),
        libc::ELIBMAX => Some("elibmax"),
        libc::ELIBEXEC => Some("elibexec"),
        libc::EILSEQ => Some("eilseq"),
        libc::ERESTART => Some("erestart"),
        libc::ESTRPIPE => Some("estrpipe"),
        libc::EUSERS => Some("eusers"),
        libc::ENOTSOCK => Some("enotsock"),
        libc::EDESTADDRREQ => Some("edestaddrreq"),
        libc::EMSGSIZE => Some("emsgsize"),
        libc::EPROTOTYPE => Some("eprototype"),
        libc::ENOPROTOOPT => Some("enoprotoopt"),
        libc::EPROTONOSUPPORT => Some("eprotonosupport"),
        libc::ESOCKTNOSUPPORT => Some("esocktnosupport"),
        libc::ENOTSUP => Some("enotsup"),
        libc::EPFNOSUPPORT => Some("epfnosupport"),
        libc::EAFNOSUPPORT => Some("eafnosupport"),
        libc::EADDRINUSE => Some("eaddrinuse"),
        libc::EADDRNOTAVAIL => Some("eaddrnotavail"),
        libc::ENETDOWN => Some("enetdown"),
        libc::ENETUNREACH => Some("enetunreach"),
        libc::ENETRESET => Some("enetreset"),
        libc::ECONNABORTED => Some("econnaborted"),
        libc::ECONNRESET => Some("econnreset"),
        libc::ENOBUFS => Some("enobufs"),
        libc::EISCONN => Some("eisconn"),
        libc::ENOTCONN => Some("enotconn"),
        libc::ESHUTDOWN => Some("eshutdown"),
        libc::ETOOMANYREFS => Some("etoomanyrefs"),
        libc::ETIMEDOUT => Some("etimedout"),
        libc::ECONNREFUSED => Some("econnrefused"),
        libc::EHOSTDOWN => Some("ehostdown"),
        libc::EHOSTUNREACH => Some("ehostunreach"),
        libc::EALREADY => Some("ealready"),
        libc::EINPROGRESS => Some("einprogress"),
        libc::ESTALE => Some("estale"),
        libc::EUCLEAN => Some("euclean"),
        libc::ENOTNAM => Some("enotnam"),
        libc::ENAVAIL => Some("enavail"),
        libc::EISNAM => Some("eisnam"),
        libc::EREMOTEIO => Some("eremoteio"),
        libc::EDQUOT => Some("edquot"),
        libc::ENOMEDIUM => Some("enomedium"),
        libc::EMEDIUMTYPE => Some("emediumtype"),
        libc::ECANCELED => Some("ecanceled"),
        libc::ENOKEY => Some("enokey"),
        libc::EKEYEXPIRED => Some("ekeyexpired"),
        libc::EKEYREVOKED => Some("ekeyrevoked"),
        libc::EKEYREJECTED => Some("ekeyrejected"),
        libc::EOWNERDEAD => Some("eownerdead"),
        libc::ENOTRECOVERABLE => Some("enotrecoverable"),
        libc::ERFKILL => Some("erfkill"),
        libc::EHWPOISON => Some("ehwpoison"),
        _ => None,
    }
}

/// Hosts whose errno set DREAM does not enumerate fall back to the
/// `io::ErrorKind` mapping below.
#[cfg(not(target_os = "linux"))]
fn errno_name(_code: i32) -> Option<&'static str> {
    None
}

/// Map an OS error onto the POSIX atom name OTP reports (`erl_errno_id`).
///
/// Shared with the classic `gen_sctp` host, whose error surface is the same
/// POSIX set: the datagram host's narrower mapping folds everything it does not
/// name onto `closed`, which would hide `epipe` on an unknown association and
/// `enetunreach` on an unroutable connect.
pub(crate) fn io_reason(e: &io::Error) -> &'static str {
    use io::ErrorKind::*;
    // OTP names an error by its symbolic errno, lowercased, for every value
    // the platform defines. `io::ErrorKind` cannot do that: it folds `EPERM`
    // and `EACCES` into one kind and has no variant at all for `ENOTTY`,
    // `ENODEV`, or `ENOTSOCK`. Consult the errno first so an unfamiliar host
    // error keeps its own name instead of being renamed `einval`.
    if let Some(code) = e.raw_os_error()
        && let Some(name) = errno_name(code)
    {
        return name;
    }
    match e.kind() {
        ConnectionRefused => "econnrefused",
        ConnectionReset => "econnreset",
        ConnectionAborted => "econnaborted",
        AddrInUse => "eaddrinuse",
        AddrNotAvailable => "eaddrnotavail",
        NotConnected => "enotconn",
        BrokenPipe => "epipe",
        TimedOut => "etimedout",
        PermissionDenied => "eacces",
        NotFound => "enoent",
        WouldBlock => "eagain",
        UnexpectedEof => "closed",
        _ => match e.raw_os_error() {
            Some(24) => "emfile",
            Some(111) => "econnrefused",
            Some(101) => "enetunreach",
            Some(113) => "ehostunreach",
            Some(code) if code == libc::EPROTONOSUPPORT => "eprotonosupport",
            Some(code) if code == libc::ENOPROTOOPT => "enoprotoopt",
            Some(code) if code == libc::EOPNOTSUPP => "enotsup",
            Some(code) if code == libc::EMSGSIZE => "emsgsize",
            Some(code) if code == libc::ENAMETOOLONG => "enametoolong",
            _ => "einval",
        },
    }
}

enum SocketTrapReply {
    Ok,
    Ref(dreamvm_term::Ref),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_trap_reply_to_term(reply: SocketTrapReply) -> Term {
    match reply {
        SocketTrapReply::Ok => ok(),
        SocketTrapReply::Ref(reference) => ok_tuple(Term::reference(reference)),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl crate::trap::IntoTrapResult for SocketTrapReply {
    fn into_trap_term(self) -> Term {
        socket_trap_reply_to_term(self)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_socket_trap_reply(
    reply: SocketTrapReply,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match reply {
        SocketTrapReply::Ok => crate::selected_build::ok(builder)?,
        SocketTrapReply::Ref(reference) => {
            let reference = builder.reference(reference)?;
            crate::selected_build::ok_value(builder, reference)?
        }
    };
    builder.select_result(result)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok_reference(result: &Term) -> Option<dreamvm_term::Ref> {
    let ReprView::Tuple(elements) = result.view() else {
        return None;
    };
    let [tag, reference] = elements else {
        return None;
    };
    if atom_name(tag) != Some("ok") {
        return None;
    }
    let ReprView::Ref(reference) = reference.view() else {
        return None;
    };
    Some((*reference).clone())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn io_err(e: &io::Error) -> Term {
    err_atom(io_reason(e))
}

#[cfg(target_os = "linux")]
const MSG_FLAG_TABLE: &[(&str, i32)] = &[
    ("cmsg_cloexec", libc::MSG_CMSG_CLOEXEC),
    ("confirm", libc::MSG_CONFIRM),
    ("ctrunc", libc::MSG_CTRUNC),
    ("dontroute", libc::MSG_DONTROUTE),
    ("eor", libc::MSG_EOR),
    ("errqueue", libc::MSG_ERRQUEUE),
    ("more", libc::MSG_MORE),
    ("nosignal", libc::MSG_NOSIGNAL),
    ("oob", libc::MSG_OOB),
    ("peek", libc::MSG_PEEK),
    ("trunc", libc::MSG_TRUNC),
    // Linux exposes MSG_NOTIFICATION only through the optional SCTP headers,
    // which DREAM does not link against; it opens SCTP descriptors through
    // plain `socket(2)` and never asks for association notifications. OTP's
    // encoder likewise recognizes the name with value zero when its build
    // lacks that feature.
    ("notification", 0),
];

#[cfg(not(target_os = "linux"))]
const MSG_FLAG_TABLE: &[(&str, i32)] = &[
    ("cmsg_cloexec", 0),
    ("confirm", 0),
    ("ctrunc", 0),
    ("dontroute", 0),
    ("eor", 0),
    ("errqueue", 0),
    ("more", 0),
    ("nosignal", 0),
    ("oob", 0),
    ("peek", 0),
    ("trunc", 0),
    ("notification", 0),
];

#[cfg(not(feature = "term-heap-kernel-migration"))]
enum MsgFlagsDecode {
    Flags(i32),
    Return(Term),
    Raise(Exception),
}

/// Encode the raw public `prim_socket` message-flag list.
///
/// DREAM intercepts before `prim_socket.erl::enc_msg_flags/1`, so it must
/// reproduce that wrapper: known atoms contribute their host mask, unknown
/// atoms return `{error,{invalid,{msg_flag,Flag}}}`, nonnegative integers are
/// ORed in, and malformed list tails raise `{invalid,{msg_flags,Tail}}`.
/// An integer input is an opaque continuation produced by a prior send call.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_msg_flags(input: &Term) -> MsgFlagsDecode {
    use num_traits::ToPrimitive;

    fn checked(value: i64, original: &Term) -> MsgFlagsDecode {
        match i32::try_from(value) {
            Ok(value) if value >= 0 => MsgFlagsDecode::Flags(value),
            _ => MsgFlagsDecode::Raise(Exception::error(Term::tuple(vec![
                atom("case_clause"),
                Term::tuple(vec![
                    atom("invalid"),
                    Term::tuple(vec![atom("integer_range"), original.clone()]),
                ]),
            ]))),
        }
    }

    match input.view() {
        ReprView::Int(value) => return checked(value, input),
        ReprView::BigInt(value) => {
            return value
                .to_i64()
                .map_or_else(|| checked(i64::MAX, input), |value| checked(value, input));
        }
        _ => {}
    }

    let mut flags = 0i32;
    let mut current = input.clone();
    loop {
        match current.view() {
            ReprView::Nil => return MsgFlagsDecode::Flags(flags),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Atom(_) => {
                        let Some(name) = atom_name(head) else {
                            unreachable!("atom view has a name")
                        };
                        let Some((_, value)) = MSG_FLAG_TABLE
                            .iter()
                            .find(|(candidate, _)| *candidate == name)
                        else {
                            return MsgFlagsDecode::Return(err_invalid(Term::tuple(vec![
                                atom("msg_flag"),
                                head.clone(),
                            ])));
                        };
                        flags |= *value;
                    }
                    ReprView::Int(value) if value >= 0 => match i32::try_from(value) {
                        Ok(value) => flags |= value,
                        Err(_) => {
                            return MsgFlagsDecode::Raise(Exception::error(Term::tuple(vec![
                                atom("case_clause"),
                                Term::tuple(vec![
                                    atom("invalid"),
                                    Term::tuple(vec![atom("integer_range"), head.clone()]),
                                ]),
                            ])));
                        }
                    },
                    ReprView::BigInt(value) => match value.to_i32() {
                        Some(value) if value >= 0 => flags |= value,
                        _ => {
                            return MsgFlagsDecode::Raise(Exception::error(Term::tuple(vec![
                                atom("case_clause"),
                                Term::tuple(vec![
                                    atom("invalid"),
                                    Term::tuple(vec![atom("integer_range"), head.clone()]),
                                ]),
                            ])));
                        }
                    },
                    _ => {
                        return MsgFlagsDecode::Raise(Exception::error(Term::tuple(vec![
                            atom("invalid"),
                            Term::tuple(vec![atom("msg_flags"), current]),
                        ])));
                    }
                }
                current = tail.clone();
            }
            _ => {
                return MsgFlagsDecode::Raise(Exception::error(Term::tuple(vec![
                    atom("invalid"),
                    Term::tuple(vec![atom("msg_flags"), current]),
                ])));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Async select-protocol delivery (nowait / select mode)
// ---------------------------------------------------------------------------
//
// OTP's modern `socket` API exposes an asynchronous mode: a wait-bearing op
// (`send`/`recv`/`accept`/`connect`/...) called with `Timeout` set to the
// atom `nowait` or a `reference()` returns `{select, SelectInfo}` *immediately*
// when it would block, then later delivers a `{'$socket', Socket, select,
// Handle}` message to the caller when the fd is ready (the caller retries).
//
// Crucially, `socket.erl` cannot be told apart at the `prim_socket` boundary:
// both the `nowait` path (`recv_nowait`) and the blocking path (`recv_deadline`)
// call `prim_socket:recv(SockRef, Length, Flags, Handle)` with a *plain
// reference* handle. The NIF therefore always operates in "select" mode -- it
// never blocks; it returns `select` on would-block and sends the select message
// when ready. `socket.erl` then either returns `{select, SelectInfo}` (nowait)
// or does `receive ... after Timeout` and retries (deadline). Only the poll-only
// `zero` atom handle (Timeout == 0) is non-select.
//
// So DREAM's wait-bearing `prim_socket` ops do a *non-blocking* attempt on the
// scheduler thread and, on would-block, arm an off-scheduler readiness future
// that delivers the select (or `abort`) message when the fd is ready. The
// blocking (`deadline`) path stays observably correct because `socket.erl`'s
// own `receive`-loop drives it off those same messages.
//
// OTP sources: `lib/kernel/src/socket.erl` (`recv_nowait`/`recv_deadline`,
// `accept_nowait`/`accept_deadline`, `connect_nowait`/`connect_deadline`, the
// `?socket_msg`/`?SELECT_INFO` macros); `erts/emulator/nifs/common/
// prim_socket_nif.c` (`esock_mk_socket_msg` -> `{'$socket', Socket, Tag, Info}`,
// `esock_mk_socket` -> `{'$socket', SockRef}`).

/// Wrap a bare socket reference into the `socket:socket()` tuple
/// `{'$socket', SockRef}` (OTP `esock_mk_socket`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_handle(sref: &Term) -> Term {
    Term::tuple(vec![atom("$socket"), sref.clone()])
}

/// Build the async socket message `{'$socket', {'$socket', SockRef}, Tag, Info}`
/// (OTP `esock_mk_socket_msg`). `tag` is `select` or `abort`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_async_msg(sref: &Term, tag: &str, info: Term) -> Term {
    Term::tuple(vec![atom("$socket"), socket_handle(sref), atom(tag), info])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_ref_identity(sref: &Term) -> Option<dreamvm_term::Ref> {
    match sref.view() {
        ReprView::Ref(reference) => Some(reference.clone()),
        _ => None,
    }
}

/// Notify OTP's per-VM `socket_registry` process of a live-handle transition.
///
/// The pinned native implementation sends exactly
/// `{'$socket', add|del, {'$socket', SockRef}}`. DREAM queues that term through
/// the per-VM native-message inbox; the scheduler resolves the registered name
/// against its own process table before mailbox delivery.
fn notify_socket_registry(inbox: &NativeMessageInbox, tag: &str, sref: &dreamvm_term::Ref) {
    let registry = Atom::from_utf8(b"socket_registry").expect("valid registry atom");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let message = Term::tuple(vec![
            atom("$socket"),
            atom(tag),
            socket_handle(&Term::reference(sref.clone())),
        ]);
        inbox.push_registered(registry, OffHeapTerm::detach(&message));
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        // OTP's enif_send records the current NIF process as FROM, or
        // undefined when socket cleanup runs without a calling process
        // (erl_nif.c::enif_send). Resolve it at the actual send site: a
        // socket's owner may differ from the process closing it.
        let from = async_bif::owning_pid_attribution().map_or_else(
            || dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("undefined")),
            dreamvm_resources::SelectedMessageFrom::Process,
        );
        let action = match tag {
            "add" => SocketRegistryAction::Add,
            "del" => SocketRegistryAction::Delete,
            _ => panic!("socket registry transition must be add or del"),
        };
        inbox.push_registered(
            registry,
            OwnedMessageEnvelope::from_recipe(
                OwnedMessageBuildRecipe::SocketRegistry {
                    action,
                    socket: sref.clone(),
                },
                StagedToken::Preserve,
                false,
                from,
            ),
        );
    }
}

/// The async-mode select handle carried by a wait-bearing op, if this call is
/// in select mode.
///
/// `socket.erl` passes a `reference()` handle for BOTH the `nowait` and the
/// blocking (`deadline`) paths, so a reference selects async mode. The poll-only
/// `zero` atom (Timeout == 0) and any other shape are non-select (return
/// `timeout` on would-block, never a select message).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn select_handle(arg: &Term) -> Option<Term> {
    match arg.view() {
        ReprView::Ref(_) => Some(arg.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Reference minting / keying
// ---------------------------------------------------------------------------

/// The identity key for a socket: all three words of its node-local reference.
///
/// Word two carries the counter's high 32 bits in OTP's reference layout, so
/// omitting it would allow key reuse after `2^32` issued references.
type RefKey = [u32; 3];

/// Mint a fresh node-local reference, returning the term and its table key.
///
/// Uses the same global counter as `erlang:make_ref/0`
/// (`dreamvm_term::next_ref_counter`), so a socket handle can never collide
/// with a live `make_ref/0` / monitor / timer reference.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn mint_ref_in(registry: &PrimSocketRegistry) -> (Term, RefKey) {
    let counter = dreamvm_term::next_ref_counter();
    let words = dreamvm_term::ref_counter_words(counter);
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    (Term::reference(reference), words)
}

#[cfg(test)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn mint_ref() -> (Term, RefKey) {
    let registry = current_prim_socket_registry()
        .expect("socket tests must install an explicit PrimSocketRegistry");
    mint_ref_in(&registry)
}

/// Recover the table key from a socket reference term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ref_key_in(registry: &PrimSocketRegistry, t: &Term) -> Option<RefKey> {
    match t.view() {
        ReprView::Ref(r) => {
            r.local_parts(&registry.identity_domain)?;
            let ids = r.ids();
            if ids.len() >= 3 {
                Some([ids[0], ids[1], ids[2]])
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ref_key(t: &Term) -> Option<RefKey> {
    let registry = current_prim_socket_registry()?;
    ref_key_in(&registry, t)
}

// ---------------------------------------------------------------------------
// Socket table
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SockDomain {
    Inet,
    Inet6,
    Local,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SockType {
    Stream,
    Dgram,
    SeqPacket,
    Raw,
}

impl SockType {
    /// The public `socket:type()` atom name.
    fn name(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Dgram => "dgram",
            Self::SeqPacket => "seqpacket",
            Self::Raw => "raw",
        }
    }

    /// Whether the descriptor carries whole messages rather than a byte stream.
    ///
    /// These types share one host shape: `sendto`/`recvfrom`/`sendmsg`/`recvmsg`
    /// on a reactor-registered descriptor, no `accept(2)`, and an implicit bind
    /// on first use. SCTP one-to-many (`seqpacket`) sockets belong here even
    /// though they take associations -- `listen(2)` enables passive association
    /// setup, but peers stay addressed per message instead of being accepted
    /// onto separate descriptors.
    fn is_message_oriented(self) -> bool {
        matches!(self, Self::Dgram | Self::SeqPacket | Self::Raw)
    }
}

/// A connected stream, split so a parked `recv` never blocks a concurrent
/// `send`. The local/peer addresses are captured at accept/connect time because
/// the split halves do not expose them.
struct StreamState {
    rd: Arc<tokio::sync::Mutex<ModernReadHalf>>,
    /// `Option` lets abortive close consume the write half through
    /// `OwnedWriteHalf::forget`, suppressing Tokio's implicit graceful
    /// `shutdown(SHUT_WR)` so `SO_LINGER {true, 0}` can send an RST.
    wr: Arc<Mutex<Option<ModernWriteHalf>>>,
    /// A duplicated descriptor for synchronous control-plane operations.
    /// Socket options are shared by duplicated descriptors, and keeping this
    /// handle avoids contending with a receive that is awaiting readability.
    control: Option<socket2::Socket>,
    local: SocketEndpoint,
    peer: SocketEndpoint,
}

enum ModernReadHalf {
    Tcp(TcpOwnedReadHalf),
    Unix(UnixOwnedReadHalf),
}

impl AsFd for ModernReadHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(half) => half.as_ref().as_fd(),
            Self::Unix(half) => half.as_ref().as_fd(),
        }
    }
}

impl ModernReadHalf {
    async fn readable(&self) -> io::Result<()> {
        match self {
            Self::Tcp(half) => half.readable().await,
            Self::Unix(half) => half.readable().await,
        }
    }
}

enum ModernWriteHalf {
    Tcp(TcpOwnedWriteHalf),
    Unix(UnixOwnedWriteHalf),
}

impl AsFd for ModernWriteHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(half) => half.as_ref().as_fd(),
            Self::Unix(half) => half.as_ref().as_fd(),
        }
    }
}

impl ModernWriteHalf {
    fn forget(self) {
        match self {
            Self::Tcp(half) => half.forget(),
            Self::Unix(half) => half.forget(),
        }
    }
}

enum ModernListener {
    Tcp(TcpListener),
    Unix(UnixListener),
}

impl AsFd for ModernListener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(listener) => listener.as_fd(),
            Self::Unix(listener) => listener.as_fd(),
        }
    }
}

impl ModernListener {
    #[cfg(test)]
    fn local_addr(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Tcp(listener) => listener.local_addr(),
            Self::Unix(_) => Err(io::ErrorKind::AddrNotAvailable.into()),
        }
    }

    fn poll_accept(&self, context: &mut Context<'_>) -> Poll<io::Result<ModernStream>> {
        match self {
            Self::Tcp(listener) => match listener.poll_accept(context) {
                Poll::Ready(Ok((stream, _))) => Poll::Ready(Ok(ModernStream::Tcp(stream))),
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
            Self::Unix(listener) => match listener.poll_accept(context) {
                Poll::Ready(Ok((stream, _))) => Poll::Ready(Ok(ModernStream::Unix(stream))),
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

enum ModernStream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl From<TcpStream> for ModernStream {
    fn from(stream: TcpStream) -> Self {
        Self::Tcp(stream)
    }
}

impl From<UnixStream> for ModernStream {
    fn from(stream: UnixStream) -> Self {
        Self::Unix(stream)
    }
}

impl AsFd for ModernStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(stream) => stream.as_fd(),
            Self::Unix(stream) => stream.as_fd(),
        }
    }
}

impl ModernStream {
    fn take_error(&self) -> io::Result<Option<io::Error>> {
        match self {
            Self::Tcp(stream) => stream.take_error(),
            Self::Unix(stream) => stream.take_error(),
        }
    }

    fn into_socket(self) -> io::Result<socket2::Socket> {
        match self {
            Self::Tcp(stream) => stream.into_std().map(Into::into),
            Self::Unix(stream) => stream.into_std().map(Into::into),
        }
    }
}

/// A message-oriented descriptor registered with the reactor.
///
/// The host does its own `sendto`/`recvfrom`/`sendmsg`/`recvmsg` syscalls
/// directly on the fd -- so that a real syscall, not tokio's cached readiness
/// edge, decides whether a datagram is there -- and uses the tokio type only
/// for the readiness future the select lifecycle parks on. That is family-
/// independent, so the two variants differ only in which tokio type owns the
/// registration and in how a local address reads back.
enum ModernDatagram {
    /// An `AF_INET` / `AF_INET6` `dgram`, `seqpacket`, or `raw` descriptor.
    Inet(UdpSocket),
    /// An `AF_UNIX` `dgram`, `seqpacket`, or `raw` descriptor.
    Unix(UnixDatagram),
}

impl AsFd for ModernDatagram {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Inet(socket) => socket.as_fd(),
            Self::Unix(socket) => socket.as_fd(),
        }
    }
}

impl ModernDatagram {
    /// Register `socket` with the reactor under the tokio type for `domain`.
    ///
    /// The descriptor must already be non-blocking: both tokio types require
    /// it, and neither sets it.
    fn from_socket(domain: SockDomain, socket: socket2::Socket) -> io::Result<Self> {
        match domain {
            SockDomain::Inet | SockDomain::Inet6 => {
                let std_socket: std::net::UdpSocket = socket.into();
                UdpSocket::from_std(std_socket).map(Self::Inet)
            }
            SockDomain::Local => {
                let std_socket: std::os::unix::net::UnixDatagram = socket.into();
                UnixDatagram::from_std(std_socket).map(Self::Unix)
            }
        }
    }

    async fn readable(&self) -> io::Result<()> {
        match self {
            Self::Inet(socket) => socket.readable().await,
            Self::Unix(socket) => socket.readable().await,
        }
    }

    async fn writable(&self) -> io::Result<()> {
        match self {
            Self::Inet(socket) => socket.writable().await,
            Self::Unix(socket) => socket.writable().await,
        }
    }

    /// Run `operation` once the reactor agrees the descriptor is writable,
    /// clearing tokio's readiness on `WouldBlock` so the next poll re-arms.
    fn try_write_io<R>(&self, operation: impl FnMut() -> io::Result<R>) -> io::Result<R> {
        match self {
            Self::Inet(socket) => socket.try_io(tokio::io::Interest::WRITABLE, operation),
            Self::Unix(socket) => socket.try_io(tokio::io::Interest::WRITABLE, operation),
        }
    }

    /// The bound local address, or `None` when the host has not assigned one.
    fn local_endpoint(&self) -> Option<SocketEndpoint> {
        socket2::SockRef::from(self)
            .local_addr()
            .ok()
            .as_ref()
            .and_then(endpoint_from_sockaddr)
    }
}

enum SockState {
    /// Freshly `open`ed or `bind`ed: still owns the raw `socket2` handle, from
    /// which `listen` builds a `TcpListener` and `connect` builds a `TcpStream`.
    Raw(socket2::Socket),
    Listener(Arc<ModernListener>),
    Stream(StreamState),
    Udp(Arc<ModernDatagram>),
    /// A non-blocking connect awaiting writability and caller-side finalize.
    Connecting(ModernStream),
    Closed,
}

struct SocketRegistryEntry {
    /// The bare reference used to reconstruct this socket's public handle for
    /// registry deletion during owner-exit cleanup.
    socket_ref: dreamvm_term::Ref,
    /// Per-VM native ingress captured when the descriptor is created. Accepted
    /// sockets can be registered from a Tokio worker, where no scheduler
    /// thread-local is installed, so lifecycle delivery must not rediscover a
    /// fallback inbox there.
    registry_inbox: Arc<NativeMessageInbox>,
    /// Whether this descriptor currently participates in OTP's public socket
    /// registry. It can transition only from false to true via
    /// `{otp,use_registry}`.
    use_registry: AtomicBool,
}

enum SelectRegistrationState {
    /// The operation is FIFO-queued behind the current requestor. Its
    /// readiness watcher may run, but notification is withheld until promotion.
    Waiting,
    /// Readiness arrived while the operation was waiting for promotion.
    WaitingReady(SelectQueuedMessage),
    Armed,
    NotificationQueued(SelectQueuedMessage),
    Cancelled,
}

/// One outstanding Unix-select-style readiness registration.
///
/// Readiness tasks never perform the operation itself. They only queue a
/// select notification; the caller's retry does the I/O. Keeping the task and
/// its ingress state here lets `socket:cancel/2` stop both sides of the race.
struct SelectRegistration {
    handle: dreamvm_term::Ref,
    owner: Pid,
    inbox: Arc<NativeMessageInbox>,
    state: Mutex<SelectRegistrationState>,
    abort: Mutex<Option<AbortHandle>>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
type SelectQueuedMessage = OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
type SelectQueuedMessage = OwnedMessageEnvelope;

enum SelectNotification {
    Select,
    Abort(Atom),
}

fn select_abort_reason(error: &io::Error) -> SelectNotification {
    SelectNotification::Abort(
        Atom::from_utf8(io_reason(error).as_bytes()).expect("I/O reason is a valid atom"),
    )
}

fn select_closed() -> SelectNotification {
    SelectNotification::Abort(Atom::from_utf8(b"closed").expect("valid closed atom"))
}

/// OTP permits one active requestor for each socket operation class. Further
/// requestors are FIFO-queued and may not touch the descriptor until the head
/// completes, cancels, or exits.
#[derive(Default)]
struct OperationQueue {
    current: Option<RefKey>,
    waiting: VecDeque<RefKey>,
}

/// File state retained between the start and continuation calls of one public
/// `socket:sendfile` operation. OTP stores the duplicated input descriptor on
/// the socket descriptor because continuation `/4` intentionally omits it.
struct ActiveSendfile {
    file_fd: Arc<OwnedFd>,
    owner: Option<Pid>,
}

impl SocketRegistryEntry {
    fn new(socket_ref: dreamvm_term::Ref, inbox: Arc<NativeMessageInbox>, enabled: bool) -> Self {
        Self {
            socket_ref,
            registry_inbox: inbox,
            use_registry: AtomicBool::new(enabled),
        }
    }
}

/// OTP's `recv(2)` buffer size for a `Length = 0` call, and the control-message
/// buffer sizes for `recvmsg` and `sendmsg`.
///
/// OTP: `ESOCK_RECV_BUFFER_SIZE_DEFAULT`, `ESOCK_RECV_CTRL_BUFFER_SIZE_DEFAULT`,
/// and `ESOCK_SEND_CTRL_BUFFER_SIZE_DEFAULT` in
/// `erts/emulator/nifs/common/prim_socket_nif.c`. The 8 KiB read default is the
/// non-Windows arm; this host is Unix-only.
const OTP_RECV_BUFFER_SIZE_DEFAULT: usize = 8 * 1024;
const OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT: usize = 1024;
const OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT: usize = 1024;

/// The `otp` option level: descriptor-local state OTP keeps beside the socket
/// rather than in the kernel.
///
/// `socket:setopt(S, {otp, _}, _)` never reaches `setsockopt(2)`. OTP answers
/// these from the esock descriptor itself, which is why they survive on a
/// socket the kernel knows nothing about and why they are absent from
/// `socket:supports(options)`.
///
/// OTP: `esock_setopt_otp` and `esock_getopt_otp` in
/// `erts/emulator/nifs/common/prim_socket_nif.c`; the level is encoded by
/// `prim_socket.erl`'s `enc_sockopt({otp, Opt}, 0)`.
struct OtpLevel {
    /// `descP->dbg`. Stored and reported; DREAM emits no esock debug trace.
    debug: bool,
    /// `descP->iow`. Stored and reported; DREAM sends no inform-on-wrap
    /// counter messages.
    iow: bool,
    /// `descP->selectRead`. A completed selected stream receive with a handle
    /// keeps that reader current, arms the next read select, and returns
    /// `{select_read, Data}` instead of `{ok, Data}`.
    select_read: bool,
    /// `descP->meta.ref`. An arbitrary term only the controlling process may
    /// write; `None` reports OTP's initial `undefined`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    meta: Option<OffHeapTerm>,
    #[cfg(feature = "term-heap-kernel-migration")]
    meta: Option<()>,
    /// `descP->rNum`: how many `rbufsz`-sized reads a zero-length *stream*
    /// receive may make. Zero means one read, and makes `getopt` report a bare
    /// size instead of `{N, Size}`.
    rnum: u32,
    /// `descP->rBufSz`.
    rbufsz: usize,
    /// `descP->rCtrlSz`.
    rctrlsz: usize,
    /// `descP->wCtrlSz`. Stored and reported; DREAM sizes an outbound control
    /// buffer from the control messages it was handed.
    wctrlsz: usize,
}

impl Default for OtpLevel {
    fn default() -> Self {
        OtpLevel {
            debug: false,
            iow: false,
            select_read: false,
            meta: None,
            rnum: 0,
            rbufsz: OTP_RECV_BUFFER_SIZE_DEFAULT,
            rctrlsz: OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT,
            wctrlsz: OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT,
        }
    }
}

/// How a descriptor came into existence, which `socket:info/1` reports as
/// `ctype`.
///
/// OTP: `esock_socket_info_ctype`. `descP->origFD` is `INVALID_SOCKET` for a
/// socket the emulator created; otherwise `descP->closeOnClose` says whether
/// the adoption duplicated the caller's descriptor, and `socket:open/1,2`
/// duplicates unless told `#{dup => false}` (`open_todup`, whose default is
/// `TRUE`).
#[derive(Clone, Copy)]
enum SocketOrigin {
    /// `socket(2)`, or an `accept(2)` on one: `ctype => normal`. An accepted
    /// descriptor is normal even when its listener was adopted, because
    /// `esock_alloc_descriptor` gives it a fresh `origFD`.
    Created,
    /// `socket:open(FD)`: a `dup(2)` of the caller's descriptor. `ctype` still
    /// names the original number, `{fromfd, FD}`.
    Duplicated(i32),
    /// `socket:open(FD, #{dup => false})`: the caller's own descriptor, in use
    /// directly. `ctype => fromfd`, with no number, and `{otp, fd}` keeps
    /// reporting that same number because it is the one being used.
    Adopted(i32),
}

impl SocketOrigin {
    /// `socket:info/1`'s `ctype` value.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn ctype(self) -> Term {
        match self {
            SocketOrigin::Created => atom("normal"),
            SocketOrigin::Duplicated(fd) => Term::tuple2(atom("fromfd"), Term::from(i64::from(fd))),
            SocketOrigin::Adopted(_) => atom("fromfd"),
        }
    }

    /// The descriptor number `{otp, fd}` reports, when it is not the live one.
    fn reported_fd(self) -> Option<i32> {
        match self {
            SocketOrigin::Adopted(fd) => Some(fd),
            SocketOrigin::Created | SocketOrigin::Duplicated(_) => None,
        }
    }
}

struct Slot {
    registry: SocketRegistryEntry,
    /// How this descriptor was created, which drives `ctype` and the `{otp, fd}`
    /// answer for an adoption that kept the caller's own number.
    origin: SocketOrigin,
    domain: SockDomain,
    typ: SockType,
    /// Effective host protocol (`IPPROTO_TCP`, `IPPROTO_UDP`, ...). A default
    /// protocol is resolved by socket type when the slot is created, as the
    /// OTP socket descriptor does after `socket(2)` succeeds.
    protocol: i32,
    /// The controlling process. `{otp, controlling_process}` moves it, so it
    /// is not fixed at open time: a descriptor outlives the process that
    /// created it and dies with whoever holds it now.
    owner: Mutex<Option<Pid>>,
    /// The `otp` option level's descriptor-local state.
    otp: Mutex<OtpLevel>,
    state: Mutex<SockState>,
    bound: AtomicBool,
    /// Set by a successful `listen` on a message-oriented descriptor, whose
    /// state stays `Udp` because there is nothing to accept. Stream listeners
    /// carry the same fact in `SockState::Listener` instead.
    listening: AtomicBool,
    counters: Mutex<SocketCounters>,
    /// Listener-accept readiness registrations keyed by their select handle.
    pending_accept: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    accept_queue: Mutex<OperationQueue>,
    /// Stream-connect writability registrations keyed by their select handle.
    pending_connect: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    /// Stream-receive readiness registrations keyed by their select handle.
    pending_recv: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    read_queue: Mutex<OperationQueue>,
    /// UDP `recvfrom` readiness registrations keyed by their select handle.
    pending_recvfrom: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    /// UDP `recvmsg` readiness registrations keyed by their select handle.
    pending_recvmsg: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    /// Stream and datagram send writability registrations by select handle.
    pending_send: Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    write_queue: Mutex<OperationQueue>,
    /// Input descriptor retained while sendfile awaits writable readiness.
    active_sendfile: Mutex<Option<ActiveSendfile>>,
}

impl Slot {
    fn new(
        registry: SocketRegistryEntry,
        domain: SockDomain,
        typ: SockType,
        protocol: i32,
        owner: Option<Pid>,
        state: SockState,
    ) -> Self {
        Slot {
            registry,
            origin: SocketOrigin::Created,
            domain,
            typ,
            protocol,
            owner: Mutex::new(owner),
            otp: Mutex::new(OtpLevel::default()),
            state: Mutex::new(state),
            bound: AtomicBool::new(false),
            listening: AtomicBool::new(false),
            counters: Mutex::new(SocketCounters::default()),
            pending_accept: Mutex::new(HashMap::new()),
            accept_queue: Mutex::new(OperationQueue::default()),
            pending_connect: Mutex::new(HashMap::new()),
            pending_recv: Mutex::new(HashMap::new()),
            read_queue: Mutex::new(OperationQueue::default()),
            pending_recvfrom: Mutex::new(HashMap::new()),
            pending_recvmsg: Mutex::new(HashMap::new()),
            pending_send: Mutex::new(HashMap::new()),
            write_queue: Mutex::new(OperationQueue::default()),
            active_sendfile: Mutex::new(None),
        }
    }

    /// The process that currently controls this descriptor.
    fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("socket owner poisoned").clone()
    }

    /// Whether `pid` is the current controlling process.
    ///
    /// OTP compares the caller against `descP->ctrlPid` before honouring
    /// `{otp, controlling_process}` or `{otp, meta}`, and answers
    /// `{error, {invalid, not_owner}}` otherwise.
    fn is_owner(&self, pid: Option<&Pid>) -> bool {
        self.owner.lock().expect("socket owner poisoned").as_ref() == pid
    }

    /// Buffer plan for a `Length = 0` receive: how many reads, and how large.
    ///
    /// One read of `rBufSz` for a datagram; up to `rNum` of them for a stream,
    /// which is the only shape `recv_check_full_maybe_done` continues.
    fn zero_length_read_plan(&self) -> (u32, usize) {
        let otp = self.otp.lock().expect("socket otp options poisoned");
        (otp.rnum.max(1), otp.rbufsz)
    }

    /// `descP->rBufSz`: the buffer a `Length = 0` receive fills.
    fn recv_buffer_size(&self) -> usize {
        self.otp.lock().expect("socket otp options poisoned").rbufsz
    }

    /// `descP->rCtrlSz`: the control buffer `recvmsg` offers the kernel.
    fn recv_ctrl_buffer_size(&self) -> usize {
        self.otp
            .lock()
            .expect("socket otp options poisoned")
            .rctrlsz
    }
}

/// Counters exposed by OTP's `socket:info/1`. DREAM updates these at the
/// `prim_socket` operation boundary. That preserves the observable successful
/// byte/package/accept counts without coupling the API to Tokio's internal
/// syscall batching.
#[derive(Clone, Default)]
struct SocketCounters {
    read_byte: u64,
    read_fails: u64,
    read_pkg: u64,
    read_pkg_max: u64,
    read_tries: u64,
    read_waits: u64,
    write_byte: u64,
    write_fails: u64,
    write_pkg: u64,
    write_pkg_max: u64,
    write_tries: u64,
    write_waits: u64,
    acc_success: u64,
    acc_fails: u64,
    acc_tries: u64,
    acc_waits: u64,
}

impl SocketCounters {
    fn read_success(&mut self, bytes: usize) {
        let bytes = bytes as u64;
        self.read_byte += bytes;
        self.read_pkg += 1;
        self.read_pkg_max = self.read_pkg_max.max(bytes);
    }

    fn write_success(&mut self, bytes: usize) {
        let bytes = bytes as u64;
        self.write_byte += bytes;
        self.write_pkg += 1;
        self.write_pkg_max = self.write_pkg_max.max(bytes);
    }
}

/// Snapshot of a closed modern socket, retained so `socket:info/1` still reports
/// OTP's closed-state map after `close` instead of raising `badarg`.
///
/// OTP keeps the socket's NIF resource -- and thus its final metadata -- until
/// the `{'$socket', Ref}` term is garbage-collected. DREAM's ref-keyed registry
/// has no term-GC hook, so a closed snapshot is instead retained until its
/// owning process exits, when [`PrimSocketRegistry::close_owned_by`] reclaims it.
/// A pure-BEAM program observes the same `info/1` map either way; only the
/// internal retention duration differs. This is an additive difference recorded
/// in the crate scope doc and `docs/process/rust-interop-known-issues.md`.
///
/// The snapshot is dropped from the live `slots` map, so every other operation
/// still sees the handle as closed (`get_slot` misses -> `{error, closed}`) and
/// `socket:info/0`'s live-descriptor counts are unaffected.
#[derive(Clone)]
struct ClosedInfo {
    domain: SockDomain,
    typ: SockType,
    protocol: i32,
    /// The owner at close time, retained solely so `close_owned_by` reclaims
    /// this snapshot when the process exits -- guaranteeing no orphan leak past
    /// the owner's death. `info/1` reports `owner => undefined`, as OTP does for
    /// a closed socket.
    owner: Pid,
    counters: SocketCounters,
    /// Whether the socket had been bound, which adds `bound` to the read states.
    bound: bool,
    /// The registry toggle at close time. `esock_getopt_otp_use_registry` is
    /// the one `otp`-level read with no open check, so it still answers after
    /// `close`.
    use_registry: bool,
    /// How the descriptor was created. `esock_socket_info_ctype` reads
    /// `origFD` and `closeOnClose`, neither of which `close` clears, so a
    /// closed adopted socket still reports `fromfd`.
    origin: SocketOrigin,
}

/// Live modern `socket` resources owned by one VM.
pub struct PrimSocketRegistry {
    identity_domain: dreamvm_term::VmIdentityDomain,
    slots: Mutex<HashMap<RefKey, Arc<Slot>>>,
    /// VM-local PID liveness, bound before selected socket dispatch. A
    /// controller transfer checks this under `slots`, the same lock used by
    /// owner-exit reclamation after the live set begins closing a PID.
    process_liveness: OnceLock<Arc<dyn Fn(&Pid) -> bool + Send + Sync>>,
    /// Closed-socket snapshots retained for `socket:info/1` after `close`, keyed
    /// by the same ref. Held out of `slots` so no other operation or count sees
    /// them; reclaimed when the owning process exits (`close_owned_by`).
    closed: Mutex<HashMap<RefKey, ClosedInfo>>,
    default_use_registry: AtomicBool,
}

#[derive(Default)]
struct GlobalSocketCounters {
    num_sockets: u64,
    num_tdgrams: u64,
    num_tstreams: u64,
    num_tseqpkgs: u64,
    num_dinet: u64,
    num_dinet6: u64,
    num_dlocal: u64,
    num_pip: u64,
    num_ptcp: u64,
    num_pudp: u64,
    num_psctp: u64,
}

impl PrimSocketRegistry {
    /// Create an empty registry in an established VM identity domain.
    ///
    /// Use the same domain as the VM's process table. Requiring it here keeps
    /// socket ownership and handle lookup scoped to that exact VM.
    #[must_use]
    pub fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            slots: Mutex::new(HashMap::new()),
            process_liveness: OnceLock::new(),
            closed: Mutex::new(HashMap::new()),
            default_use_registry: AtomicBool::new(true),
        }
    }

    /// Bind the VM's exact local-process liveness view before selected socket
    /// operations begin. The view must use the same PID identity domain as
    /// this registry; the scheduler owns that construction invariant.
    #[doc(hidden)]
    pub fn bind_process_liveness(&self, probe: Arc<dyn Fn(&Pid) -> bool + Send + Sync>) {
        if let Some(bound) = self.process_liveness.get() {
            assert!(
                Arc::ptr_eq(bound, &probe),
                "prim_socket registry cannot replace its process-liveness view"
            );
        } else {
            assert!(
                self.process_liveness.set(probe).is_ok(),
                "prim_socket registry process-liveness bind raced another binder"
            );
        }
    }

    fn insert(&self, key: RefKey, slot: Arc<Slot>) {
        self.slots
            .lock()
            .expect("prim_socket registry poisoned")
            .insert(key, slot);
    }

    /// Retain a closed-socket snapshot for `socket:info/1`.
    fn insert_closed(&self, key: RefKey, info: ClosedInfo) {
        self.closed
            .lock()
            .expect("prim_socket registry poisoned")
            .insert(key, info);
    }

    /// The retained closed-socket snapshot for `key`, if any.
    fn closed_info(&self, key: &RefKey) -> Option<ClosedInfo> {
        self.closed
            .lock()
            .expect("prim_socket registry poisoned")
            .get(key)
            .cloned()
    }

    fn get(&self, key: &RefKey) -> Option<Arc<Slot>> {
        self.slots
            .lock()
            .expect("prim_socket registry poisoned")
            .get(key)
            .cloned()
    }

    fn remove(&self, key: &RefKey) -> Option<Arc<Slot>> {
        self.slots
            .lock()
            .expect("prim_socket registry poisoned")
            .remove(key)
    }

    fn global_counters(&self) -> GlobalSocketCounters {
        let slots = self.slots.lock().expect("prim_socket registry poisoned");
        let mut counters = GlobalSocketCounters {
            num_sockets: slots.len() as u64,
            ..GlobalSocketCounters::default()
        };
        for slot in slots.values() {
            match slot.typ {
                SockType::Stream => counters.num_tstreams += 1,
                SockType::Dgram => counters.num_tdgrams += 1,
                SockType::SeqPacket => counters.num_tseqpkgs += 1,
                // esock counts only the three types OTP names here; a raw
                // descriptor still lands in `num_sockets` and its domain and
                // protocol tallies.
                SockType::Raw => {}
            }
            match slot.domain {
                SockDomain::Inet => counters.num_dinet += 1,
                SockDomain::Inet6 => counters.num_dinet6 += 1,
                // OTP 29.0.5 increments its AF_LOCAL descriptors under the
                // IPv6 counter and leaves `num_dlocal` at zero. This is an
                // upstream typo, but these counters are observable and the
                // pinned behavior is the compatibility contract.
                SockDomain::Local => counters.num_dinet6 += 1,
            }
            match slot.protocol {
                libc::IPPROTO_IP => counters.num_pip += 1,
                libc::IPPROTO_TCP => counters.num_ptcp += 1,
                libc::IPPROTO_UDP => counters.num_pudp += 1,
                IPPROTO_SCTP => counters.num_psctp += 1,
                _ => {}
            }
        }
        counters
    }

    /// Close every socket initially owned or accepted by `owner`.
    ///
    /// # Panics
    ///
    /// Panics if the socket-slot registry mutex is poisoned, which only
    /// happens if a prior holder of that lock panicked while it was held.
    pub fn close_owned_by(&self, owner: &Pid) -> usize {
        if owner.local_parts(&self.identity_domain).is_none() {
            return 0;
        }
        // A process may issue socket operations without controlling the
        // descriptor. OTP removes it from every operation queue on exit and
        // promotes a surviving FIFO successor.
        let live_slots: Vec<Arc<Slot>> = self
            .slots
            .lock()
            .expect("prim_socket registry poisoned")
            .values()
            .cloned()
            .collect();
        for slot in &live_slots {
            retire_owner_operation(&slot.accept_queue, &slot.pending_accept, owner);
            retire_owner_operation(&slot.read_queue, &slot.pending_recv, owner);
            retire_owner_operation(&slot.write_queue, &slot.pending_send, owner);
            retire_owner_select(&slot.pending_connect, Some(owner));
            retire_owner_select(&slot.pending_recvfrom, Some(owner));
            retire_owner_select(&slot.pending_recvmsg, Some(owner));
        }
        // Select and remove victims under one registry lock. A successful
        // selected controlling-process transfer holds this same lock through
        // owner publication, so an exiting old controller cannot reclaim a
        // socket after it has moved to its new controller.
        let victims: Vec<Arc<Slot>> = {
            let mut slots = self.slots.lock().expect("prim_socket registry poisoned");
            let keys: Vec<RefKey> = slots
                .iter()
                .filter_map(|(key, slot)| (slot.owner().as_ref() == Some(owner)).then_some(*key))
                .collect();
            keys.into_iter()
                .filter_map(|key| slots.remove(&key))
                .collect()
        };
        let mut closed = 0;
        for slot in victims {
            close_slot_after_controller_exit(&slot);
            closed += 1;
        }
        // Reclaim retained closed-socket snapshots owned by the exiting process,
        // so a closed handle's `info/1` metadata cannot outlive its owner.
        self.closed
            .lock()
            .expect("prim_socket registry poisoned")
            .retain(|_, info| &info.owner != owner);
        closed
    }
}

thread_local! {
    static CURRENT_PRIM_SOCKET_REGISTRY: RefCell<Option<Arc<PrimSocketRegistry>>> = const { RefCell::new(None) };
}

/// Install the modern socket registry for this scheduler thread.
pub fn set_current_prim_socket_registry(registry: Arc<PrimSocketRegistry>) {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the scheduler thread's modern socket registry.
pub fn clear_current_prim_socket_registry() {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| *current.borrow_mut() = None);
}

fn current_prim_socket_registry() -> Option<Arc<PrimSocketRegistry>> {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| current.borrow().clone())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn get_slot(t: &Term) -> Option<Arc<Slot>> {
    let registry = current_prim_socket_registry()?;
    let key = ref_key_in(&registry, t)?;
    registry.get(&key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelSelectResult {
    Ok,
    SelectSent,
    NotFound,
}

/// Stop one readiness task and remove a select notification that has reached
/// native ingress but not yet the BEAM mailbox.
fn cancel_select_registration(registration: &SelectRegistration) -> CancelSelectResult {
    let (result, abort) = {
        let mut state = registration
            .state
            .lock()
            .expect("select registration poisoned");
        let result = match std::mem::replace(&mut *state, SelectRegistrationState::Cancelled) {
            SelectRegistrationState::Waiting | SelectRegistrationState::WaitingReady(_) => {
                CancelSelectResult::Ok
            }
            SelectRegistrationState::Armed => CancelSelectResult::Ok,
            SelectRegistrationState::NotificationQueued(queued) => {
                registration.inbox.remove_where(|message| {
                    message.to == registration.owner && {
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        {
                            message.msg == queued
                        }
                        #[cfg(feature = "term-heap-kernel-migration")]
                        {
                            message.message.same_publication(&queued)
                        }
                    }
                });
                CancelSelectResult::SelectSent
            }
            SelectRegistrationState::Cancelled => CancelSelectResult::NotFound,
        };
        let abort = registration
            .abort
            .lock()
            .expect("select abort handle poisoned")
            .take();
        (result, abort)
    };
    if let Some(abort) = abort {
        abort.abort();
    }
    result
}

/// Install a spawned readiness task's abort handle without leaving a window in
/// which cancellation can miss it. Both this function and cancellation hold
/// the state lock while touching the handle. If cancellation won the race, the
/// newly-installed task is aborted immediately instead of leaking until the fd
/// happens to become ready.
fn install_select_abort(registration: &SelectRegistration, abort: AbortHandle) {
    let state = registration
        .state
        .lock()
        .expect("select registration poisoned");
    if matches!(&*state, SelectRegistrationState::Cancelled) {
        abort.abort();
    } else {
        *registration
            .abort
            .lock()
            .expect("select abort handle poisoned") = Some(abort);
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn new_select_registration(handle: &Term, owner: Pid, active: bool) -> Arc<SelectRegistration> {
    let handle = match handle.view() {
        ReprView::Ref(reference) => reference.clone(),
        _ => panic!("select registration handle must be a reference"),
    };
    new_select_registration_ref(handle, owner, active)
}

fn new_select_registration_ref(
    handle: dreamvm_term::Ref,
    owner: Pid,
    active: bool,
) -> Arc<SelectRegistration> {
    Arc::new(SelectRegistration {
        handle,
        owner,
        inbox: native_message_inbox::current_or_fallback(),
        state: Mutex::new(if active {
            SelectRegistrationState::Armed
        } else {
            SelectRegistrationState::Waiting
        }),
        abort: Mutex::new(None),
    })
}

fn select_notification_message(
    registration: &SelectRegistration,
    socket: dreamvm_term::Ref,
    notification: SelectNotification,
) -> SelectQueuedMessage {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let socket = Term::reference(socket);
        let handle = Term::reference(registration.handle.clone());
        let (tag, info) = match notification {
            SelectNotification::Select => ("select", handle),
            SelectNotification::Abort(reason) => {
                ("abort", Term::tuple(vec![handle, Term::atom(reason)]))
            }
        };
        OffHeapTerm::detach(&socket_async_msg(&socket, tag, info))
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let event = match notification {
            SelectNotification::Select => SocketSelectEvent::Select {
                handle: registration.handle.clone(),
            },
            SelectNotification::Abort(reason) => SocketSelectEvent::Abort {
                handle: registration.handle.clone(),
                reason,
            },
        };
        OwnedMessageEnvelope::from_recipe(
            OwnedMessageBuildRecipe::SocketSelect { socket, event },
            StagedToken::Preserve,
            false,
            // erl_check_io.c sends enif_select readiness from am_system.
            dreamvm_resources::SelectedMessageFrom::Atom(Atom::known("system")),
        )
    }
}

fn publish_select_notification(
    registration: &SelectRegistration,
    socket: dreamvm_term::Ref,
    notification: SelectNotification,
) {
    let message = select_notification_message(registration, socket, notification);
    registration.inbox.push(registration.owner.clone(), message);
    socket_delivery::waker().wake();
}

fn queue_select_notification(
    registration: &SelectRegistration,
    socket: dreamvm_term::Ref,
    notification: SelectNotification,
) {
    let detached = select_notification_message(registration, socket, notification);
    let mut state = registration
        .state
        .lock()
        .expect("select registration poisoned");
    match &*state {
        SelectRegistrationState::Armed => {
            registration
                .inbox
                .push(registration.owner.clone(), detached.clone());
            *state = SelectRegistrationState::NotificationQueued(detached);
            socket_delivery::waker().wake();
        }
        SelectRegistrationState::Waiting => {
            *state = SelectRegistrationState::WaitingReady(detached);
        }
        _ => {}
    }
}

const MAX_OPERATION_WAITERS: usize = 65_536;

enum QueueAdmission {
    Active(Arc<SelectRegistration>),
    Waiting(Arc<SelectRegistration>),
    SystemLimit,
}

fn activate_select_registration(registration: &SelectRegistration) {
    let mut state = registration
        .state
        .lock()
        .expect("select registration poisoned");
    match std::mem::replace(&mut *state, SelectRegistrationState::Armed) {
        SelectRegistrationState::Waiting => {}
        SelectRegistrationState::WaitingReady(message) => {
            registration
                .inbox
                .push(registration.owner.clone(), message.clone());
            *state = SelectRegistrationState::NotificationQueued(message);
            socket_delivery::waker().wake();
        }
        other => *state = other,
    }
}

fn promote_operation(
    queue: &mut OperationQueue,
    pending: &HashMap<RefKey, Arc<SelectRegistration>>,
) {
    queue.current = queue.waiting.pop_front();
    if let Some(key) = queue.current
        && let Some(registration) = pending.get(&key)
    {
        activate_select_registration(registration);
    }
}

/// Reserve the operation class before touching the descriptor. A retry by the
/// current process replaces its consumed select handle; another process joins
/// the bounded FIFO and returns select without performing I/O.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn admit_operation(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    handle: &Term,
    owner: Pid,
) -> QueueAdmission {
    let Some(key) = ref_key(handle) else {
        return QueueAdmission::SystemLimit;
    };
    let Some(handle) = socket_ref_identity(handle) else {
        return QueueAdmission::SystemLimit;
    };
    admit_operation_ref(queue, pending, key, handle, owner)
}

fn admit_operation_ref(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
) -> QueueAdmission {
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    if let Some(current) = queue.current {
        if pending
            .get(&current)
            .is_some_and(|registration| registration.owner == owner)
        {
            if let Some(previous) = pending.remove(&current) {
                cancel_select_registration(&previous);
            }
            let registration = new_select_registration_ref(handle, owner, true);
            pending.insert(key, Arc::clone(&registration));
            queue.current = Some(key);
            QueueAdmission::Active(registration)
        } else {
            // A process owns at most one request in a class. An early retry
            // replaces its queued handle just as a current-owner retry does.
            let replaced: Vec<RefKey> = queue
                .waiting
                .iter()
                .filter_map(|key| {
                    pending
                        .get(key)
                        .is_some_and(|registration| registration.owner == owner)
                        .then_some(*key)
                })
                .collect();
            queue.waiting.retain(|key| !replaced.contains(key));
            for key in replaced {
                if let Some(previous) = pending.remove(&key) {
                    cancel_select_registration(&previous);
                }
            }
            if queue.waiting.len() >= MAX_OPERATION_WAITERS {
                return QueueAdmission::SystemLimit;
            }
            let registration = new_select_registration_ref(handle, owner, false);
            pending.insert(key, Arc::clone(&registration));
            queue.waiting.push_back(key);
            QueueAdmission::Waiting(registration)
        }
    } else {
        let registration = new_select_registration_ref(handle, owner, true);
        pending.insert(key, Arc::clone(&registration));
        queue.current = Some(key);
        QueueAdmission::Active(registration)
    }
}

fn complete_operation(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: Option<&Pid>,
) {
    let Some(owner) = owner else { return };
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    let Some(current) = queue.current else { return };
    if pending
        .get(&current)
        .is_none_or(|registration| &registration.owner != owner)
    {
        return;
    }
    if let Some(registration) = pending.remove(&current) {
        cancel_select_registration(&registration);
    }
    promote_operation(&mut queue, &pending);
}

/// Repeating an operation from the same process replaces its previous select
/// registration. The public wrapper has consumed the prior select message on
/// an ordinary retry; removing native-ingress copies also closes the
/// early-retry race.
fn retire_owner_select(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: Option<&Pid>,
) {
    let Some(owner) = owner else { return };
    let registrations: Vec<Arc<SelectRegistration>> = {
        let mut pending = pending.lock().expect("pending select poisoned");
        let keys: Vec<RefKey> = pending
            .iter()
            .filter_map(|(key, registration)| (&registration.owner == owner).then_some(*key))
            .collect();
        keys.into_iter()
            .filter_map(|key| pending.remove(&key))
            .collect()
    };
    for registration in registrations {
        cancel_select_registration(&registration);
    }
}

fn take_owned_select(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: &RefKey,
    owner: Option<&Pid>,
) -> Option<Arc<SelectRegistration>> {
    let mut pending = pending.lock().expect("pending select poisoned");
    match pending.get(key) {
        Some(registration) if owner.is_some_and(|owner| owner == &registration.owner) => {
            pending.remove(key)
        }
        _ => None,
    }
}

fn take_owned_queued_select(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: &RefKey,
    owner: Option<&Pid>,
) -> Option<Arc<SelectRegistration>> {
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    if pending
        .get(key)
        .is_none_or(|registration| owner != Some(&registration.owner))
    {
        return None;
    }
    let registration = pending.remove(key)?;
    if queue.current == Some(*key) {
        promote_operation(&mut queue, &pending);
    } else {
        queue.waiting.retain(|waiting| waiting != key);
    }
    Some(registration)
}

fn reset_operation_queue(queue: &Mutex<OperationQueue>) {
    *queue.lock().expect("operation queue poisoned") = OperationQueue::default();
}

/// OTP's controller-down path silently retires the already-selected current
/// operation while aborting queued followers with `closed`. An explicit
/// `socket:close/1`, by contrast, aborts both current and queued registrations.
fn stop_queue_on_controller_exit(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    socket_ref: &dreamvm_term::Ref,
) {
    let current = queue.lock().expect("operation queue poisoned").current;
    let registrations: Vec<(RefKey, Arc<SelectRegistration>)> = pending
        .lock()
        .expect("pending select poisoned")
        .drain()
        .collect();
    reset_operation_queue(queue);
    for (key, registration) in registrations {
        let result = cancel_select_registration(&registration);
        if Some(key) != current && result != CancelSelectResult::NotFound {
            publish_select_notification(
                &registration,
                socket_ref.clone(),
                SelectNotification::Abort(Atom::from_utf8(b"closed").expect("valid closed atom")),
            );
        }
    }
}

/// Finish one descriptor already removed from the VM registry by controller
/// exit. This also serves a transfer to a PID observed dead while the
/// registry lock is held: no closed-info snapshot is retained for that PID.
fn close_slot_after_controller_exit(slot: &Slot) {
    stop_queue_on_controller_exit(
        &slot.accept_queue,
        &slot.pending_accept,
        &slot.registry.socket_ref,
    );
    stop_all_select(&slot.pending_connect, &slot.registry.socket_ref, true);
    stop_queue_on_controller_exit(
        &slot.read_queue,
        &slot.pending_recv,
        &slot.registry.socket_ref,
    );
    stop_all_select(&slot.pending_recvfrom, &slot.registry.socket_ref, true);
    stop_all_select(&slot.pending_recvmsg, &slot.registry.socket_ref, true);
    stop_queue_on_controller_exit(
        &slot.write_queue,
        &slot.pending_send,
        &slot.registry.socket_ref,
    );
    slot.active_sendfile
        .lock()
        .expect("active sendfile poisoned")
        .take();
    close_slot_state(slot);
    if slot.registry.use_registry.swap(false, Ordering::AcqRel) {
        notify_socket_registry(
            &slot.registry.registry_inbox,
            "del",
            &slot.registry.socket_ref,
        );
    }
}

fn retire_owner_operation(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: &Pid,
) {
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    let keys: Vec<RefKey> = pending
        .iter()
        .filter_map(|(key, registration)| (registration.owner == *owner).then_some(*key))
        .collect();
    let removed_current = queue.current.is_some_and(|current| keys.contains(&current));
    queue.waiting.retain(|key| !keys.contains(key));
    let registrations: Vec<_> = keys
        .into_iter()
        .filter_map(|key| pending.remove(&key))
        .collect();
    if removed_current {
        promote_operation(&mut queue, &pending);
    }
    drop(pending);
    drop(queue);
    for registration in registrations {
        cancel_select_registration(&registration);
    }
}

fn stop_all_select(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    socket_ref: &dreamvm_term::Ref,
    notify_abort: bool,
) {
    let registrations: Vec<Arc<SelectRegistration>> = pending
        .lock()
        .expect("pending select poisoned")
        .drain()
        .map(|(_, registration)| registration)
        .collect();
    for registration in registrations {
        let result = cancel_select_registration(&registration);
        if notify_abort && result != CancelSelectResult::NotFound {
            publish_select_notification(
                &registration,
                socket_ref.clone(),
                SelectNotification::Abort(Atom::from_utf8(b"closed").expect("valid closed atom")),
            );
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn insert_select_registration(
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    handle: &Term,
    owner: Pid,
) -> Option<Arc<SelectRegistration>> {
    let key = ref_key(handle)?;
    let registration = new_select_registration(handle, owner, true);
    if let Some(previous) = pending
        .lock()
        .expect("pending select poisoned")
        .insert(key, Arc::clone(&registration))
    {
        cancel_select_registration(&previous);
    }
    Some(registration)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_queued_accept_ready(
    socket_ref: &Term,
    _handle: &Term,
    registration: Arc<SelectRegistration>,
    listener: Arc<ModernListener>,
) {
    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    arm_queued_accept_ready_ref(socket_ref, registration, listener);
}

fn arm_queued_accept_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    listener: Arc<ModernListener>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    // Tokio's listener API combines readiness and `accept(2)`. A duplicated
    // descriptor registered with `AsyncFd` gives us OTP's non-consuming read
    // select instead: cancelling this task leaves the connection backlog
    // untouched, and the public retry remains the only place that accepts.
    let readiness_socket = match socket2::SockRef::from(listener.as_ref()).try_clone() {
        Ok(socket) => socket,
        Err(error) => {
            queue_select_notification(
                &registration,
                socket_ref.clone(),
                select_abort_reason(&error),
            );
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(
                &registration,
                socket_ref.clone(),
                select_abort_reason(&error),
            );
            return;
        }
    };

    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.readable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_connect_ready(
    slot: &Arc<Slot>,
    socket_ref: &Term,
    handle: &Term,
    owner: Pid,
    readiness_socket: io::Result<socket2::Socket>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(registration) = insert_select_registration(&slot.pending_connect, handle, owner)
    else {
        return;
    };
    let readiness_socket = match readiness_socket {
        Ok(socket) => socket,
        Err(error) => {
            reset_cancelled_connect(slot);
            queue_select_notification(
                &registration,
                socket_ref_identity(socket_ref).expect("socket handle must be a ref"),
                select_abort_reason(&error),
            );
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            reset_cancelled_connect(slot);
            queue_select_notification(
                &registration,
                socket_ref_identity(socket_ref).expect("socket handle must be a ref"),
                select_abort_reason(&error),
            );
            return;
        }
    };

    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    let slot_task = Arc::clone(slot);
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.writable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => {
                reset_cancelled_connect(&slot_task);
                select_abort_reason(&error)
            }
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[cfg(feature = "term-heap-kernel-migration")]
fn arm_selected_connect_ready(
    slot: Arc<Slot>,
    registration: Arc<SelectRegistration>,
    readiness_socket: io::Result<socket2::Socket>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let socket_ref = slot.registry.socket_ref.clone();
    let readiness_socket = match readiness_socket {
        Ok(socket) => socket,
        Err(error) => {
            reset_cancelled_connect(&slot);
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            reset_cancelled_connect(&slot);
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.writable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => {
                reset_cancelled_connect(&slot);
                select_abort_reason(&error)
            }
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_queued_recv_ready(
    socket_ref: &Term,
    registration: Arc<SelectRegistration>,
    rd: Arc<tokio::sync::Mutex<ModernReadHalf>>,
) {
    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    arm_queued_recv_ready_ref(socket_ref, registration, rd);
}

fn arm_queued_recv_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    rd: Arc<tokio::sync::Mutex<ModernReadHalf>>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let readiness = {
            let read = rd.lock().await;
            read.readable().await
        };
        let notification = match readiness {
            Ok(()) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

/// A selected reader waits on a duplicate descriptor rather than holding the
/// stream read-half mutex. A FIFO successor can therefore observe readiness
/// early without preventing the active reader's retry from calling `recv(2)`.
#[cfg(feature = "term-heap-kernel-migration")]
fn arm_selected_recv_ready(slot: &Arc<Slot>, registration: Arc<SelectRegistration>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let socket_ref = slot.registry.socket_ref.clone();
    let readiness_fd = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => {
                if let Some(control) = &stream.control {
                    control.as_fd().try_clone_to_owned().map(Some)
                } else {
                    let write = stream
                        .wr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(write) = write.as_ref() {
                        write.as_fd().try_clone_to_owned().map(Some)
                    } else {
                        match stream.rd.try_lock() {
                            Ok(read) => read.as_fd().try_clone_to_owned().map(Some),
                            Err(_) => Err(io::ErrorKind::WouldBlock.into()),
                        }
                    }
                }
            }
            SockState::Closed => Ok(None),
            _ => Err(io::ErrorKind::NotConnected.into()),
        }
    };
    let readiness_fd = match readiness_fd {
        Ok(Some(fd)) => fd,
        Ok(None) => {
            queue_select_notification(&registration, socket_ref, select_closed());
            return;
        }
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_fd) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.readable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_queued_send_ready(
    socket_ref: &Term,
    registration: Arc<SelectRegistration>,
    wr: Arc<Mutex<Option<ModernWriteHalf>>>,
) {
    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    arm_queued_send_ready_ref(socket_ref, registration, wr);
}

fn arm_queued_send_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    wr: Arc<Mutex<Option<ModernWriteHalf>>>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let readiness_socket = {
        let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match write.as_ref().map(|half| half.as_fd().try_clone_to_owned()) {
            Some(Ok(socket)) => socket,
            Some(Err(error)) => {
                queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
                return;
            }
            None => {
                queue_select_notification(&registration, socket_ref, select_closed());
                return;
            }
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(readiness_socket) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.writable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

/// Unqueued writability registration retained for sendfile continuations,
/// which have their own single-owner state and are intentionally outside the
/// ordinary writer FIFO.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_send_ready(
    slot: &Arc<Slot>,
    socket_ref: &Term,
    handle: &Term,
    owner: Pid,
    wr: Arc<Mutex<Option<ModernWriteHalf>>>,
) {
    let Some(registration) = insert_select_registration(&slot.pending_send, handle, owner) else {
        return;
    };
    arm_queued_send_ready(socket_ref, registration, wr);
}

/// Resolve a message-oriented descriptor, promoting a still-`Raw` one into the
/// reactor first.
///
/// `sendto`, `connect`, `send`, and `recv` all reach a datagram descriptor that
/// may not have been promoted yet: nothing before the first use requires it.
/// Promotion is done under the state mutex so two concurrent first users cannot
/// each build a registration.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn datagram_descriptor(slot: &Arc<Slot>) -> Result<Arc<ModernDatagram>, Term> {
    let mut state = slot.state.lock().expect("slot lock");
    match &mut *state {
        SockState::Udp(socket) => Ok(Arc::clone(socket)),
        SockState::Raw(socket) if slot.typ.is_message_oriented() => {
            if let Err(error) = socket.set_nonblocking(true) {
                return Err(io_err(&error));
            }
            let raw = std::mem::replace(&mut *state, SockState::Closed);
            let SockState::Raw(raw) = raw else {
                unreachable!("checked Raw above")
            };
            match ModernDatagram::from_socket(slot.domain, raw) {
                Ok(socket) => {
                    let socket = Arc::new(socket);
                    *state = SockState::Udp(Arc::clone(&socket));
                    Ok(socket)
                }
                Err(error) => Err(io_err(&error)),
            }
        }
        SockState::Closed => Err(err_atom("closed")),
        _ => Err(err_atom("einval")),
    }
}

/// Arm a readability watcher for a `recv` on a connected datagram descriptor.
///
/// The datagram sibling of `arm_queued_recv_ready`: it registers in
/// `pending_recv` so `socket:cancel/2` and close route a `{recv, Ref}` the same
/// way they do for a stream, but the readiness edge is the descriptor's, not a
/// buffered read half's.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_datagram_recv_ready(
    slot: &Arc<Slot>,
    socket_ref: &Term,
    handle: &Term,
    owner: Pid,
    udp: Arc<ModernDatagram>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(registration) = insert_select_registration(&slot.pending_recv, handle, owner) else {
        return;
    };

    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match udp.readable().await {
            Ok(()) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_sendto_ready(
    slot: &Arc<Slot>,
    socket_ref: &Term,
    handle: &Term,
    owner: Pid,
    udp: Arc<ModernDatagram>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(registration) = insert_select_registration(&slot.pending_send, handle, owner) else {
        return;
    };

    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match udp.writable().await {
            Ok(()) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_recvfrom_ready(
    slot: &Arc<Slot>,
    socket_ref: &Term,
    handle: &Term,
    owner: Pid,
    udp: Arc<ModernDatagram>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(registration) = insert_select_registration(&slot.pending_recvfrom, handle, owner)
    else {
        return;
    };

    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match udp.readable().await {
            Ok(()) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

/// Arm a readability watcher for a pending `recvmsg`, mirroring
/// [`arm_recvfrom_ready`]. Datagram readability is the same edge for
/// `recvfrom` and `recvmsg`; only the registration map differs so that
/// `cancel/3` and close route to the correct waiter.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn arm_recvmsg_ready(
    slot: &Arc<Slot>,
    socket_ref: &Term,
    handle: &Term,
    owner: Pid,
    udp: Arc<ModernDatagram>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(registration) = insert_select_registration(&slot.pending_recvmsg, handle, owner)
    else {
        return;
    };

    let socket_ref = socket_ref_identity(socket_ref).expect("socket handle must be a ref");
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match udp.readable().await {
            Ok(()) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

// ---------------------------------------------------------------------------
// Map / sockaddr parsing
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_name(t: &Term) -> Option<&str> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

/// Look up an atom-keyed entry in a term map (handles both the small sorted-Vec
/// and the HAMT representation).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn map_get(m: &Term, key: &str) -> Option<Term> {
    match m.view() {
        ReprView::Map(sm) => sm.iter().find_map(|(k, v)| {
            if atom_name(k) == Some(key) {
                Some(v.clone())
            } else {
                None
            }
        }),
        ReprView::HamtMap(hm) => hm.iter().find_map(|(k, v)| {
            if atom_name(k) == Some(key) {
                Some(v.clone())
            } else {
                None
            }
        }),
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn term_u16(t: &Term) -> Option<u16> {
    match t.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => Some(n as u16),
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn octet(t: &Term) -> Option<u8> {
    match t.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => Some(n as u8),
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn seg16(t: &Term) -> Option<u16> {
    match t.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => Some(n as u16),
        _ => None,
    }
}

/// Parse the `addr` field of an inet sockaddr map into an `Ipv4Addr`.
///
/// Accepts a 4-tuple, the atoms `any` / `loopback` / `broadcast`, and a missing
/// field (defaulting to `any` = 0.0.0.0, per `prim_socket`'s IN defaults).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_v4(addr: Option<&Term>) -> Option<Ipv4Addr> {
    match addr {
        None => Some(Ipv4Addr::UNSPECIFIED),
        Some(t) => match t.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "any" => Some(Ipv4Addr::UNSPECIFIED),
                "loopback" => Some(Ipv4Addr::LOCALHOST),
                "broadcast" => Some(Ipv4Addr::BROADCAST),
                _ => None,
            },
            ReprView::Tuple(elems) if elems.len() == 4 => Some(Ipv4Addr::new(
                octet(&elems[0])?,
                octet(&elems[1])?,
                octet(&elems[2])?,
                octet(&elems[3])?,
            )),
            _ => None,
        },
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_v6(addr: Option<&Term>) -> Option<Ipv6Addr> {
    match addr {
        None => Some(Ipv6Addr::UNSPECIFIED),
        Some(t) => match t.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "any" => Some(Ipv6Addr::UNSPECIFIED),
                "loopback" => Some(Ipv6Addr::LOCALHOST),
                _ => None,
            },
            ReprView::Tuple(e) if e.len() == 8 => Some(Ipv6Addr::new(
                seg16(&e[0])?,
                seg16(&e[1])?,
                seg16(&e[2])?,
                seg16(&e[3])?,
                seg16(&e[4])?,
                seg16(&e[5])?,
                seg16(&e[6])?,
                seg16(&e[7])?,
            )),
            _ => None,
        },
    }
}

#[derive(Clone, Debug)]
pub(crate) enum SocketEndpoint {
    Inet(SocketAddr),
    /// Public path bytes. A leading NUL is Linux's abstract namespace; an
    /// empty binary is the unnamed endpoint.
    Local(Vec<u8>),
}

/// Why a `socket:sockaddr()` could not be turned into a host endpoint, split
/// the way OTP splits it.
///
/// `prim_socket.erl` encodes the address in Erlang and then hands it to the
/// NIF, so a rejection comes from one of two places and the two are reported
/// differently. `enc_sockaddr/1`'s throws are caught by whichever `prim_socket`
/// function was called and answered verbatim; the NIF's `{invalid, _}` is
/// rendered by that function in its own shape, which for `sendmsg` is
/// `{msg, addr, _}` rather than `{sockaddr, _}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum SockaddrParseError {
    /// `enc_sockaddr/1` threw. Every caller answers with this term unchanged.
    Encode(Term),
    /// The address encoded, but the host cannot use it. Carries the shape
    /// `bind`, `connect`, and `sendto` report; `sendmsg` substitutes its own.
    Host(Term),
    /// `enc_sockaddr/1`'s `erlang:error` clause, which no caller catches.
    Raise(Exception),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn invalid_sockaddr(address: Term) -> Term {
    err_invalid(Term::tuple(vec![atom("sockaddr"), address]))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn invalid_local_path(address: Term) -> Term {
    err_invalid(Term::tuple(vec![atom("sockaddr"), atom("path"), address]))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn map_pairs(m: &Term) -> Option<Vec<(Term, Term)>> {
    match m.view() {
        ReprView::Map(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        ReprView::HamtMap(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn map_with_path(m: &Term, path: Vec<u8>) -> Term {
    let mut pairs = map_pairs(m).expect("sockaddr is a map");
    let value = Term::binary(path);
    for (key, current) in &mut pairs {
        if atom_name(key) == Some("path") {
            *current = value;
            return Term::map_from_pairs(pairs);
        }
    }
    unreachable!("local sockaddr path was present")
}

/// The key set `merge_sockaddr/2` folds a `sockaddr()` map against, from
/// `prim_socket.erl`'s `?ESOCK_SOCKADDR_*_DEFAULTS`.
///
/// `None` means the family is one `enc_sockaddr/1` passes through untouched
/// (its last `#{family := _}` clause), so it is not key-checked either. An
/// *integer* family takes the native defaults, which is why
/// `#{family => 2, addr => <<>>, port => 1}` reports a key error rather than
/// reaching the host.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_default_keys(m: &Term) -> Option<&'static [&'static str]> {
    let family = map_get(m, "family")?;
    match atom_name(&family) {
        Some("inet") => Some(&["addr", "family", "port"]),
        Some("inet6") => Some(&["addr", "family", "flowinfo", "port", "scope_id"]),
        Some("local") => Some(&["family", "path"]),
        Some("unspec") => Some(&["addr", "family"]),
        Some(_) => None,
        None => matches!(family.view(), ReprView::Int(_) | ReprView::BigInt(_))
            .then_some(&["addr", "family"] as &[&str]),
    }
}

/// `{sockaddr, {keys, _}, Map}` when the map carries a key its family does not
/// define, which is the reason `merge_sockaddr/2` throws before the address
/// can reach the host.
///
/// The rejected keys come back in the order OTP reports them: `maps:fold`
/// prepends, and flat-map iteration is ascending term order, so the visible
/// list is its reverse.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_key_error(m: &Term) -> Option<Term> {
    let allowed = sockaddr_default_keys(m)?;
    let mut extra: Vec<Term> = map_pairs(m)?
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| !atom_name(key).is_some_and(|name| allowed.contains(&name)))
        .collect();
    if extra.is_empty() {
        return None;
    }
    extra.sort();
    extra.reverse();
    Some(Term::tuple(vec![
        atom("sockaddr"),
        Term::tuple(vec![atom("keys"), term_list(extra)]),
        m.clone(),
    ]))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn proper_list_len_at_most(path: &Term, limit: usize) -> bool {
    let mut length = 0usize;
    let mut current = path;
    loop {
        match current.view() {
            ReprView::Nil => return true,
            ReprView::Cons(_, tail) if length < limit => {
                length += 1;
                current = tail;
            }
            _ => return false,
        }
    }
}

#[derive(Clone, Copy)]
enum LocalPathEncodingError {
    Unicode,
    Badarg,
}

fn native_name_encoding() -> dreamvm_resources::vm_settings::NativeNameEncoding {
    use dreamvm_resources::vm_settings::NativeNameEncoding;

    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.native_name_encoding()
    })
    .unwrap_or_else(|| {
        for variable in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(value) = std::env::var(variable)
                && !value.is_empty()
            {
                return if value.contains("UTF-8") {
                    NativeNameEncoding::Utf8
                } else {
                    NativeNameEncoding::Latin1
                };
            }
        }
        NativeNameEncoding::Utf8
    })
}

/// Iteratively encode Erlang chardata like
/// `unicode:characters_to_binary(Path, file:native_name_encoding())`.
///
/// The explicit stack is intentional: local socket paths can contain deeply
/// nested character-data lists, and validation must not consume the Rust call
/// stack even though the public wrapper accepts that shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn encode_local_list_path(path: &Term) -> Result<Vec<u8>, LocalPathEncodingError> {
    use dreamvm_resources::vm_settings::NativeNameEncoding;

    let encoding = native_name_encoding();
    let mut output = Vec::new();
    let mut stack = vec![path];
    while let Some(term) = stack.pop() {
        match term.view() {
            ReprView::Nil => {}
            ReprView::Cons(head, tail) => {
                stack.push(tail);
                stack.push(head);
            }
            ReprView::Binary(bytes) => match encoding {
                NativeNameEncoding::Utf8 => output.extend_from_slice(bytes),
                NativeNameEncoding::Latin1 => {
                    for byte in bytes {
                        let mut encoded = [0u8; 4];
                        output.extend_from_slice(
                            char::from(*byte).encode_utf8(&mut encoded).as_bytes(),
                        );
                    }
                }
            },
            ReprView::Int(value) => {
                let character = match encoding {
                    NativeNameEncoding::Utf8 => u32::try_from(value).ok().and_then(char::from_u32),
                    NativeNameEncoding::Latin1 if (0..=255).contains(&value) => {
                        char::from_u32(value as u32)
                    }
                    NativeNameEncoding::Latin1 => None,
                }
                .ok_or(LocalPathEncodingError::Unicode)?;
                let mut encoded = [0u8; 4];
                output.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
            }
            // `unicode:characters_to_binary/2` classifies integers outside
            // the Unicode-codepoint range as conversion errors, including
            // values represented as BEAM bignums. `enc_path/1` turns that
            // result into `{invalid,{path,Path}}`, not `badarg`.
            ReprView::BigInt(_) => return Err(LocalPathEncodingError::Unicode),
            _ => return Err(LocalPathEncodingError::Badarg),
        }
    }
    if matches!(encoding, NativeNameEncoding::Utf8) && std::str::from_utf8(&output).is_err() {
        return Err(LocalPathEncodingError::Unicode);
    }
    Ok(output)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_local_endpoint(m: &Term, path: &Term) -> Result<SocketEndpoint, SockaddrParseError> {
    let (bytes, encoded_map) = match path.view() {
        ReprView::Binary(bytes) if bytes.len() <= 255 => (bytes.to_vec(), m.clone()),
        ReprView::Binary(_) => {
            return Err(SockaddrParseError::Encode(invalid_local_path(m.clone())));
        }
        ReprView::Nil | ReprView::Cons(_, _) if proper_list_len_at_most(path, 255) => {
            let bytes = match encode_local_list_path(path) {
                Ok(bytes) => bytes,
                Err(LocalPathEncodingError::Unicode) => {
                    return Err(SockaddrParseError::Encode(err_invalid(Term::tuple(vec![
                        atom("path"),
                        path.clone(),
                    ]))));
                }
                Err(LocalPathEncodingError::Badarg) => {
                    return Err(SockaddrParseError::Raise(Exception::badarg_no_interner()));
                }
            };
            let encoded_map = map_with_path(m, bytes.clone());
            if bytes.len() > 255 {
                return Err(SockaddrParseError::Encode(invalid_local_path(encoded_map)));
            }
            (bytes, encoded_map)
        }
        _ => return Err(SockaddrParseError::Encode(invalid_local_path(m.clone()))),
    };

    // The key check runs on the *encoded* map, as it does on OTP: a list path
    // is turned into a binary and `enc_sockaddr/1` recurses, so the map named
    // in the error carries the binary.
    if let Some(reason) = sockaddr_key_error(&encoded_map) {
        return Err(SockaddrParseError::Encode(err_invalid(reason)));
    }
    Ok(SocketEndpoint::Local(bytes))
}

/// Parse a public `socket:sockaddr()` map without losing Unix path bytes.
///
/// This reproduces `prim_socket.erl`'s `enc_sockaddr/1` before the address
/// reaches the host, in its order: a non-map raises, a map with no `family`
/// key is refused, and a map whose family defines a key set may carry only
/// those keys. The key check comes *before* the address is read, which is why
/// a map that is wrong in both ways reports the key error.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_socket_endpoint(m: &Term) -> Result<SocketEndpoint, SockaddrParseError> {
    // `enc_sockaddr/1`'s last clause is `erlang:error({invalid, {sockaddr,
    // _}})`, an error rather than the throw `prim_socket.erl` catches, so a
    // non-map address propagates to the caller instead of becoming `{error, _}`.
    if !matches!(m.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return Err(SockaddrParseError::Raise(Exception::error(Term::tuple(
            vec![
                atom("invalid"),
                Term::tuple(vec![atom("sockaddr"), m.clone()]),
            ],
        ))));
    }
    let Some(family) = map_get(m, "family") else {
        return Err(SockaddrParseError::Encode(err_invalid(Term::tuple(vec![
            atom("sockaddr"),
            atom("family"),
            m.clone(),
        ]))));
    };
    // `local` validates its keys after the path is encoded, so it owns that
    // step; every other family is checked here, ahead of the address.
    if atom_name(&family) == Some("local") {
        return match map_get(m, "path") {
            Some(path) => parse_local_endpoint(m, &path),
            None => Err(SockaddrParseError::Encode(invalid_local_path(m.clone()))),
        };
    }
    if let Some(reason) = sockaddr_key_error(m) {
        return Err(SockaddrParseError::Encode(err_invalid(reason)));
    }
    let port = map_get(m, "port").as_ref().and_then(term_u16).unwrap_or(0);
    let addr = map_get(m, "addr");
    match atom_name(&family) {
        Some("inet6") => {
            let ip = parse_v6(addr.as_ref())
                .ok_or_else(|| SockaddrParseError::Host(invalid_sockaddr(m.clone())))?;
            Ok(SocketEndpoint::Inet(SocketAddr::V6(SocketAddrV6::new(
                ip, port, 0, 0,
            ))))
        }
        Some("inet") => {
            let ip = parse_v4(addr.as_ref())
                .ok_or_else(|| SockaddrParseError::Host(invalid_sockaddr(m.clone())))?;
            Ok(SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
                ip, port,
            ))))
        }
        // `unspec` and a native integer family reach the host as a raw
        // `struct sockaddr` on OTP; this host models neither, so they stay a
        // structured `invalid` rather than the host's `einval`.
        _ => Err(SockaddrParseError::Host(invalid_sockaddr(m.clone()))),
    }
}

/// Parse an inet-only `socket:sockaddr()` map. Test-only: the production paths
/// go through `parse_socket_endpoint`, which also carries the local family.
#[cfg(test)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_sockaddr(m: &Term) -> Option<SocketAddr> {
    match parse_socket_endpoint(m).ok()? {
        SocketEndpoint::Inet(address) => Some(address),
        SocketEndpoint::Local(_) => None,
    }
}

/// A destination address for the message-oriented send syscalls.
///
/// `nix` types the two families separately -- `SockaddrStorage` has no
/// `From<UnixAddr>` -- and its `sendto` / `sendmsg` are generic over one
/// `SockaddrLike`, so the family is resolved once here and dispatched at the
/// syscall.
enum SendAddr {
    Inet(nix::sys::socket::SockaddrStorage),
    Unix(nix::sys::socket::UnixAddr),
}

impl SendAddr {
    /// Resolve a parsed endpoint to its kernel address.
    ///
    /// The `AF_UNIX` split is the kernel's own `sun_path` split, the same one
    /// `resource::unix_sockaddr` applies for the classic entry points: an empty
    /// address is unnamed, a leading NUL is a Linux abstract name, anything
    /// else is a filesystem pathname.
    fn resolve(endpoint: &SocketEndpoint) -> io::Result<Self> {
        use nix::sys::socket::{SockaddrStorage, UnixAddr};
        Ok(match endpoint {
            SocketEndpoint::Inet(address) => Self::Inet(SockaddrStorage::from(*address)),
            SocketEndpoint::Local(path) if path.is_empty() => Self::Unix(UnixAddr::new_unnamed()),
            SocketEndpoint::Local(path) if path[0] == 0 => {
                Self::Unix(UnixAddr::new_abstract(&path[1..]).map_err(nix_io_error)?)
            }
            SocketEndpoint::Local(path) => {
                use std::os::unix::ffi::OsStrExt;
                Self::Unix(UnixAddr::new(std::ffi::OsStr::from_bytes(path)).map_err(nix_io_error)?)
            }
        })
    }

    /// `sendto(2)` to this address.
    fn sendto(
        &self,
        fd: std::os::fd::RawFd,
        data: &[u8],
        flags: nix::sys::socket::MsgFlags,
    ) -> io::Result<usize> {
        match self {
            Self::Inet(address) => nix::sys::socket::sendto(fd, data, address, flags),
            Self::Unix(address) => nix::sys::socket::sendto(fd, data, address, flags),
        }
        .map_err(nix_io_error)
    }
}

/// `sendmsg(2)` to `dest` (or to the connected peer when it is `None`).
fn sendmsg_to(
    fd: std::os::fd::RawFd,
    iov: &[std::io::IoSlice<'_>],
    cmsgs: &[nix::sys::socket::ControlMessage<'_>],
    flags: nix::sys::socket::MsgFlags,
    dest: Option<&SendAddr>,
) -> io::Result<usize> {
    match dest {
        None => nix::sys::socket::sendmsg::<nix::sys::socket::SockaddrStorage>(
            fd, iov, cmsgs, flags, None,
        ),
        Some(SendAddr::Inet(address)) => {
            nix::sys::socket::sendmsg(fd, iov, cmsgs, flags, Some(address))
        }
        Some(SendAddr::Unix(address)) => {
            nix::sys::socket::sendmsg(fd, iov, cmsgs, flags, Some(address))
        }
    }
    .map_err(nix_io_error)
}

/// Build a public `socket:sockaddr()` map from a cached host endpoint.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn endpoint_term(endpoint: &SocketEndpoint) -> Term {
    match endpoint {
        SocketEndpoint::Inet(SocketAddr::V4(a)) => {
            let o = a.ip().octets();
            Term::map_from_pairs(vec![
                (atom("family"), atom("inet")),
                (atom("port"), Term::from(a.port() as i64)),
                (
                    atom("addr"),
                    Term::tuple(o.iter().map(|b| Term::from(*b as i64)).collect()),
                ),
            ])
        }
        SocketEndpoint::Inet(SocketAddr::V6(a)) => {
            let s = a.ip().segments();
            Term::map_from_pairs(vec![
                (atom("family"), atom("inet6")),
                (atom("port"), Term::from(a.port() as i64)),
                (
                    atom("addr"),
                    Term::tuple(s.iter().map(|w| Term::from(*w as i64)).collect()),
                ),
                (atom("flowinfo"), Term::from(a.flowinfo() as i64)),
                (atom("scope_id"), Term::from(a.scope_id() as i64)),
            ])
        }
        SocketEndpoint::Local(path) => Term::map_from_pairs(vec![
            (atom("family"), atom("local")),
            (atom("path"), Term::binary(path.clone())),
        ]),
    }
}

#[cfg(test)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_term(address: &SocketAddr) -> Term {
    endpoint_term(&SocketEndpoint::Inet(*address))
}

/// Flatten iodata (a binary or an iolist of binaries / byte integers) into a
/// byte vector. `socket:send` data is `binary()` per spec; the iolist arm is
/// defensive.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn iodata_bytes(t: &Term) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    fn walk(t: &Term, out: &mut Vec<u8>) -> Option<()> {
        match t.view() {
            ReprView::Binary(b) => {
                out.extend_from_slice(b);
                Some(())
            }
            ReprView::Nil => Some(()),
            ReprView::Int(n) if (0..=255).contains(&n) => {
                out.push(n as u8);
                Some(())
            }
            ReprView::Cons(h, tl) => {
                walk(h, out)?;
                walk(tl, out)
            }
            _ => None,
        }
    }
    walk(t, &mut out).map(|()| out)
}

// ---------------------------------------------------------------------------
// socket2 helpers
// ---------------------------------------------------------------------------

fn s2_domain(d: SockDomain) -> socket2::Domain {
    match d {
        SockDomain::Inet => socket2::Domain::IPV4,
        SockDomain::Inet6 => socket2::Domain::IPV6,
        SockDomain::Local => socket2::Domain::UNIX,
    }
}

/// The modern host's `sockaddr_un` builder.
///
/// Shared with the classic entry points, minus the classic driver's own
/// length rule: `prim_socket` validates a local address in Erlang and reports
/// `{error, {invalid, {sockaddr, _}}}` rather than the driver's `einval`, so
/// the two do not share a length policy.
fn local_rustix_addr(path: &[u8]) -> io::Result<rustix::net::SocketAddrUnix> {
    crate::resource::unix_sockaddr(path)
}

fn bind_endpoint(socket: &socket2::Socket, endpoint: &SocketEndpoint) -> io::Result<()> {
    match endpoint {
        SocketEndpoint::Inet(address) => socket.bind(&(*address).into()),
        SocketEndpoint::Local(path) if path.first() == Some(&0) || path.is_empty() => {
            let address = local_rustix_addr(path)?;
            rustix::net::bind(socket, &address).map_err(Into::into)
        }
        SocketEndpoint::Local(path) => {
            use std::os::unix::ffi::OsStrExt;
            socket.bind(&socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(path))?)
        }
    }
}

fn connect_endpoint(socket: &socket2::Socket, endpoint: &SocketEndpoint) -> io::Result<()> {
    match endpoint {
        SocketEndpoint::Inet(address) => socket.connect(&(*address).into()),
        SocketEndpoint::Local(path) if path.first() == Some(&0) || path.is_empty() => {
            let address = local_rustix_addr(path)?;
            rustix::net::connect(socket, &address).map_err(Into::into)
        }
        SocketEndpoint::Local(path) => {
            use std::os::unix::ffi::OsStrExt;
            socket.connect(&socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(path))?)
        }
    }
}

fn endpoint_from_sockaddr(address: &socket2::SockAddr) -> Option<SocketEndpoint> {
    if let Some(address) = address.as_socket() {
        return Some(SocketEndpoint::Inet(address));
    }
    if address.family() as i32 != libc::AF_UNIX {
        return None;
    }
    if let Some(name) = address.as_abstract_namespace() {
        let mut path = Vec::with_capacity(name.len() + 1);
        path.push(0);
        path.extend_from_slice(name);
        return Some(SocketEndpoint::Local(path));
    }
    if let Some(path) = address.as_pathname() {
        use std::os::unix::ffi::OsStrExt;
        return Some(SocketEndpoint::Local(path.as_os_str().as_bytes().to_vec()));
    }
    Some(SocketEndpoint::Local(Vec::new()))
}

fn connect_in_progress(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock
        || matches!(
            e.raw_os_error(),
            Some(libc::EINPROGRESS) | Some(libc::EALREADY)
        )
}

fn stream_addrs(stream: &ModernStream) -> (SocketEndpoint, SocketEndpoint) {
    let unspec = SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)));
    let socket = socket2::SockRef::from(stream);
    let local = socket
        .local_addr()
        .ok()
        .as_ref()
        .and_then(endpoint_from_sockaddr)
        .unwrap_or_else(|| unspec.clone());
    let peer = socket
        .peer_addr()
        .ok()
        .as_ref()
        .and_then(endpoint_from_sockaddr)
        .unwrap_or(unspec);
    (local, peer)
}

fn make_stream_state(stream: impl Into<ModernStream>) -> SockState {
    let stream = stream.into();
    let (local, peer) = stream_addrs(&stream);
    let control = socket2::SockRef::from(&stream).try_clone().ok();
    let (rd, wr) = match stream {
        ModernStream::Tcp(stream) => {
            let (read, write) = stream.into_split();
            (ModernReadHalf::Tcp(read), ModernWriteHalf::Tcp(write))
        }
        ModernStream::Unix(stream) => {
            let (read, write) = stream.into_split();
            (ModernReadHalf::Unix(read), ModernWriteHalf::Unix(write))
        }
    };
    SockState::Stream(StreamState {
        rd: Arc::new(tokio::sync::Mutex::new(rd)),
        wr: Arc::new(Mutex::new(Some(wr))),
        control,
        local,
        peer,
    })
}

/// Drop a socket state while preserving abortive-linger semantics.
///
/// Tokio's owned TCP write half normally calls `shutdown(SHUT_WR)` on drop,
/// which turns every close into a graceful FIN even when the descriptor has
/// `SO_LINGER {true, 0}`. `forget` disables only that implicit half-close; the
/// read half and duplicated control descriptor still close normally, and the
/// kernel applies the live linger setting when the last descriptor closes.
fn drop_socket_state(state: SockState) {
    if let SockState::Stream(stream) = state {
        let mut write = stream
            .wr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let abortive = stream
            .control
            .as_ref()
            .and_then(|socket| socket.linger().ok())
            .flatten()
            .is_some_and(|duration| duration.is_zero())
            || write
                .as_ref()
                .and_then(|half| socket2::SockRef::from(half).linger().ok())
                .flatten()
                .is_some_and(|duration| duration.is_zero());
        if abortive && let Some(write) = write.take() {
            write.forget();
        }
    }
}

fn close_slot_state(slot: &Slot) {
    let state = {
        let mut state = slot.state.lock().expect("slot");
        std::mem::replace(&mut *state, SockState::Closed)
    };
    drop_socket_state(state);
}

/// Return a canceled asynchronous connect to an ordinary open descriptor.
///
/// POSIX cancellation stops the select registration, not the kernel's connect;
/// OTP therefore documents the socket's connection state as uncertain. Moving
/// the descriptor back to `Raw` clears DREAM's logical `connecting` state while
/// retaining the same host socket for close or a same-address retry.
fn reset_cancelled_connect(slot: &Slot) {
    let mut state = slot.state.lock().expect("slot");
    match std::mem::replace(&mut *state, SockState::Closed) {
        SockState::Connecting(stream) => match stream.into_socket() {
            Ok(stream) => *state = SockState::Raw(stream),
            Err(_) => *state = SockState::Closed,
        },
        other => *state = other,
    }
}

/// Borrow the descriptor represented by any stable socket state.
///
/// Connected streams normally use their duplicated control descriptor so an
/// outstanding receive cannot block a synchronous control operation.
/// Descriptor duplication can fail under host resource pressure; only that
/// fallback may surface `eagain` when the read half is busy.
fn with_host_socket<T>(
    state: &SockState,
    operation: impl FnOnce(&socket2::SockRef<'_>) -> io::Result<T>,
) -> io::Result<T> {
    match state {
        SockState::Raw(socket) => operation(&socket2::SockRef::from(socket)),
        SockState::Listener(listener) => operation(&socket2::SockRef::from(listener.as_ref())),
        SockState::Stream(stream) => {
            if let Some(control) = &stream.control {
                return operation(&socket2::SockRef::from(control));
            }
            let read = stream
                .rd
                .try_lock()
                .map_err(|_| io::ErrorKind::WouldBlock)?;
            operation(&socket2::SockRef::from(&*read))
        }
        SockState::Udp(socket) => operation(&socket2::SockRef::from(socket.as_ref())),
        SockState::Connecting(_) => Err(io::ErrorKind::WouldBlock.into()),
        SockState::Closed => Err(io::ErrorKind::NotConnected.into()),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:open/4
// ---------------------------------------------------------------------------

/// IANA protocol number for SCTP.
///
/// Named here rather than taken from `libc` because the constant is absent from
/// several of the targets this crate builds for, while the wire number is fixed
/// by IANA and identical everywhere.
const IPPROTO_SCTP: i32 = 132;

/// Whether this host can actually create an SCTP socket.
///
/// OTP answers `socket:supports(sctp)` from a *build-time* `HAVE_SCTP`; DREAM
/// has no build step to record, so it asks the kernel once and caches the
/// answer. That is strictly more accurate: an OTP built with libsctp still
/// fails every SCTP open on a kernel without the module loaded, whereas this
/// probe reports the capability DREAM can really deliver. The probe runs once
/// per VM and closes its descriptor immediately.
fn host_supports_sctp() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::SEQPACKET,
            Some(socket2::Protocol::from(IPPROTO_SCTP)),
        )
        .is_ok()
    })
}

/// Protocol names exposed by OTP's `prim_socket` support table.
///
/// OTP builds this table from `getprotoent(3)` and supplies the common IP
/// names as fallbacks. Reading `/etc/protocols` gives the same names and aliases
/// without adding another FFI seam. The explicit entries preserve the ordinary
/// socket protocols on hosts without that file.
fn protocol_table() -> &'static HashMap<String, i32> {
    static TABLE: OnceLock<HashMap<String, i32>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = HashMap::from([
            ("ip".to_owned(), libc::IPPROTO_IP),
            ("ipv6".to_owned(), libc::IPPROTO_IPV6),
            ("tcp".to_owned(), libc::IPPROTO_TCP),
            ("udp".to_owned(), libc::IPPROTO_UDP),
        ]);
        if let Ok(contents) = std::fs::read_to_string("/etc/protocols") {
            for line in contents.lines() {
                let fields: Vec<_> = line
                    .split('#')
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect();
                let Some(number) = fields.get(1).and_then(|s| s.parse::<i32>().ok()) else {
                    continue;
                };
                for name in fields.iter().take(1).chain(fields.iter().skip(2)) {
                    table.insert((*name).to_owned(), number);
                }
            }
        }
        table
    })
}

/// Encode the public `prim_socket` protocol argument as OTP does before its
/// `nif_open/4` call.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn protocol_number(protocol: &Term) -> Result<i32, Term> {
    match protocol.view() {
        ReprView::Atom(a) if a.atom().as_str() == "default" => Ok(0),
        ReprView::Atom(a) => protocol_table()
            .get(a.atom().as_str())
            .copied()
            .ok_or_else(|| err_invalid(Term::tuple(vec![atom("protocol"), protocol.clone()]))),
        ReprView::Int(number) if i32::try_from(number).is_ok() => Ok(number as i32),
        ReprView::Tuple(parts) if parts.len() == 2 && atom_name(&parts[0]) == Some("raw") => {
            match parts[1].view() {
                ReprView::Int(number) if i32::try_from(number).is_ok() => Ok(number as i32),
                _ => Err(err_invalid(Term::tuple(vec![
                    atom("protocol"),
                    protocol.clone(),
                ]))),
            }
        }
        _ => Err(err_invalid(Term::tuple(vec![
            atom("protocol"),
            protocol.clone(),
        ]))),
    }
}

/// `prim_socket:open(Domain, Type, Protocol, Opts) -> {ok, SockRef} | {error, _}`
///
/// `socket.erl` calls this cross-module with the raw protocol term because the
/// native intercept bypasses `prim_socket.erl`'s encoder. DREAM performs that
/// encoding here and passes the requested protocol to `socket(2)`, which owns
/// domain/type/protocol compatibility and its POSIX error result.
///
/// OTP: `erts/preloaded/src/prim_socket.erl` `open/4` -> `nif_open/4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_open_4(
    domain: Term,
    typ: Term,
    protocol: Term,
    opts: Term,
) -> Result<(Term, bool), Exception> {
    let returned = |term| Ok((term, false));
    // A contextless call has no VM authority to own either the handle or the
    // descriptor. Fail before performing `socket(2)` instead of creating an
    // ownerless process-global capability.
    let registry =
        current_prim_socket_registry().ok_or_else(Exception::system_limit_no_interner)?;
    if !matches!(opts.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return Err(Exception::function_clause_no_interner());
    }
    let domain = match atom_name(&domain) {
        Some("inet") => SockDomain::Inet,
        Some("inet6") => SockDomain::Inet6,
        Some("local") => SockDomain::Local,
        _ => return returned(err_invalid(Term::tuple(vec![atom("domain"), domain]))),
    };
    // Naming a type is not the same as promising it works: `socket(2)` owns the
    // domain/type/protocol matrix and reports its own POSIX error. An
    // unprivileged `raw` open gets the host's `EPERM` here, exactly as it does
    // under OTP, rather than a fabricated DREAM-side rejection.
    let typ = match atom_name(&typ) {
        Some("stream") => SockType::Stream,
        Some("dgram") => SockType::Dgram,
        Some("seqpacket") => SockType::SeqPacket,
        Some("raw") => SockType::Raw,
        _ => return returned(err_invalid(Term::tuple(vec![atom("type"), typ]))),
    };
    let protocol = match protocol_number(&protocol) {
        Ok(protocol) => protocol,
        Err(error) => return returned(error),
    };

    let s2_type = match typ {
        SockType::Stream => socket2::Type::STREAM,
        SockType::Dgram => socket2::Type::DGRAM,
        SockType::SeqPacket => socket2::Type::SEQPACKET,
        SockType::Raw => socket2::Type::RAW,
    };
    let s2_protocol = (protocol != 0).then(|| socket2::Protocol::from(protocol));

    #[cfg(test)]
    HOST_SOCKET_OPEN_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
    let sock = match socket2::Socket::new(s2_domain(domain), s2_type, s2_protocol) {
        Ok(s) => s,
        Err(e) => return returned(io_err(&e)),
    };

    let (ref_term, key) = mint_ref_in(&registry);
    let owner = async_bif::owning_pid_attribution()
        .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let effective_protocol = if protocol == 0 {
        match (domain, typ) {
            (SockDomain::Local, _) => libc::IPPROTO_IP,
            (_, SockType::Stream) => libc::IPPROTO_TCP,
            (_, SockType::Dgram) => libc::IPPROTO_UDP,
            // A protocol-0 inet seqpacket socket is an SCTP socket: that is
            // the protocol the kernel picks for the type, and it is what OTP
            // reports back -- esock does not derive the name at all, it reads
            // `getsockopt(SOL_SOCKET, SO_PROTOCOL)` off the new descriptor
            // (`esock_open_which_protocol` in `prim_socket_nif.c`). The option
            // is missing on several targets this crate builds for, so the
            // conventional protocol per type is named here instead.
            (_, SockType::SeqPacket) => IPPROTO_SCTP,
            // Raw sockets have no conventional protocol, and protocol 0 does
            // not open one on an inet domain.
            (_, SockType::Raw) => libc::IPPROTO_IP,
        }
    } else {
        protocol
    };
    let registry_inbox = native_message_inbox::current_or_fallback();
    let use_registry = match map_get(&opts, "use_registry").as_ref().and_then(atom_name) {
        Some("true") => true,
        Some("false") => false,
        // OTP's open helper falls back to the global value when this optional
        // map entry is absent or is not a boolean.
        _ => registry.default_use_registry.load(Ordering::Acquire),
    };
    let slot = Arc::new(Slot::new(
        SocketRegistryEntry::new(
            socket_ref_identity(&ref_term).expect("new socket handle is a reference"),
            Arc::clone(&registry_inbox),
            use_registry,
        ),
        domain,
        typ,
        effective_protocol,
        owner,
        SockState::Raw(sock),
    ));
    registry.insert(key, slot);
    if use_registry {
        notify_socket_registry(
            &registry_inbox,
            "add",
            &socket_ref_identity(&ref_term).expect("new socket handle is a reference"),
        );
    }
    Ok((ok_tuple(ref_term), use_registry))
}

/// Read one `int`-valued `SOL_SOCKET` option off an adopted descriptor.
fn adopted_socket_int(fd: &OwnedFd, optname: i32) -> Option<i32> {
    read_int_sockopt(fd, libc::SOL_SOCKET, optname).ok()
}

/// Classify an adopted descriptor's live state so the ordinary operations work
/// on it.
///
/// OTP records only "connected or not" because its descriptor is one C struct.
/// DREAM's states are distinct types, so the same three facts the kernel
/// reports -- listening, connected, message-oriented -- have to pick the state
/// before the first `recv` or `accept` arrives.
fn adopted_socket_state(
    socket: socket2::Socket,
    domain: SockDomain,
    typ: SockType,
    listening: bool,
) -> io::Result<SockState> {
    if typ.is_message_oriented() {
        // A message-oriented descriptor stays `Raw` until its first use, which
        // is where DREAM already promotes it to the reactor.
        return Ok(SockState::Raw(socket));
    }
    if listening {
        socket.set_nonblocking(true)?;
        let listener = match domain {
            SockDomain::Inet | SockDomain::Inet6 => {
                ModernListener::Tcp(TcpListener::from_std(socket.into())?)
            }
            SockDomain::Local => ModernListener::Unix(UnixListener::from_std(socket.into())?),
        };
        return Ok(SockState::Listener(Arc::new(listener)));
    }
    if socket.peer_addr().is_err() {
        return Ok(SockState::Raw(socket));
    }
    socket.set_nonblocking(true)?;
    Ok(match domain {
        SockDomain::Inet | SockDomain::Inet6 => {
            make_stream_state(TcpStream::from_std(socket.into())?)
        }
        SockDomain::Local => make_stream_state(UnixStream::from_std(socket.into())?),
    })
}

/// `prim_socket:open(FD, Opts) -> {ok, SockRef} | {error, Reason}`
///
/// Adopt a descriptor the caller already owns. The domain, type, and protocol
/// come from the descriptor itself (`SO_DOMAIN` / `SO_TYPE` / `SO_PROTOCOL`),
/// falling back to the `Opts` map for a host that cannot report one, exactly as
/// `essio_open_with_fd` does; a domain or type neither source supplies is
/// `{error, {invalid, {options, domain | type, Opts}}}`.
///
/// The descriptor is duplicated, so DREAM controls the lifetime of the handle
/// it closes while sharing the caller's open file description. `#{dup => false}`
/// keeps OTP's contract that the socket reports the caller's own fd number and
/// that closing it leaves the original open.
///
/// OTP: `prim_socket.erl` `open/2` -> `nif_open/2` -> `essio_open_with_fd`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_open_2(fd: Term, opts: Term) -> Result<(Term, bool), Exception> {
    let returned = |term| Ok((term, false));
    let registry =
        current_prim_socket_registry().ok_or_else(Exception::system_limit_no_interner)?;
    if !matches!(opts.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return Err(Exception::function_clause_no_interner());
    }
    let ReprView::Int(raw_fd) = fd.view() else {
        return Err(Exception::function_clause_no_interner());
    };
    let Ok(raw_fd) = i32::try_from(raw_fd) else {
        return returned(err_atom("ebadf"));
    };
    // `enc_protocol` runs before the NIF, so an unknown protocol name is
    // rejected without touching the descriptor.
    let opt_protocol = match map_get(&opts, "protocol") {
        Some(protocol) => match protocol_number(&protocol) {
            Ok(protocol) => Some(protocol),
            Err(error) => return returned(error),
        },
        None => None,
    };
    let invalid_option =
        |what: &str| err_invalid(Term::tuple(vec![atom("options"), atom(what), opts.clone()]));

    // OTP resolves domain and type before it touches the descriptor, so a bad
    // fd whose options name neither reports the missing option rather than
    // `ebadf`. Keep the `dup` failure and report it only once both resolve.
    let duplicate = crate::socket_fd::dup_descriptor(raw_fd);
    let live = duplicate.as_ref().ok();

    // The descriptor is the more reliable source, so it is asked first and the
    // options map is the fallback -- including for a family DREAM's modern host
    // does not model, which is no more usable than a family the host could not
    // report at all.
    let domain = match live.and_then(|fd| adopted_socket_int(fd, libc::SO_DOMAIN)) {
        Some(family) if family == libc::AF_INET => Some(SockDomain::Inet),
        Some(family) if family == libc::AF_INET6 => Some(SockDomain::Inet6),
        Some(family) if family == libc::AF_UNIX => Some(SockDomain::Local),
        _ => None,
    };
    let domain =
        match domain.or_else(
            || match map_get(&opts, "domain").as_ref().and_then(atom_name) {
                Some("inet") => Some(SockDomain::Inet),
                Some("inet6") => Some(SockDomain::Inet6),
                Some("local") => Some(SockDomain::Local),
                _ => None,
            },
        ) {
            Some(domain) => domain,
            None => return returned(invalid_option("domain")),
        };
    let typ = match live.and_then(|fd| adopted_socket_int(fd, libc::SO_TYPE)) {
        Some(kind) if kind == libc::SOCK_STREAM => Some(SockType::Stream),
        Some(kind) if kind == libc::SOCK_DGRAM => Some(SockType::Dgram),
        Some(kind) if kind == libc::SOCK_SEQPACKET => Some(SockType::SeqPacket),
        Some(kind) if kind == libc::SOCK_RAW => Some(SockType::Raw),
        _ => None,
    };
    let typ = match typ.or_else(
        || match map_get(&opts, "type").as_ref().and_then(atom_name) {
            Some("stream") => Some(SockType::Stream),
            Some("dgram") => Some(SockType::Dgram),
            Some("seqpacket") => Some(SockType::SeqPacket),
            Some("raw") => Some(SockType::Raw),
            _ => None,
        },
    ) {
        Some(typ) => typ,
        None => return returned(invalid_option("type")),
    };
    let duplicate = match duplicate {
        Ok(duplicate) => duplicate,
        Err(error) => return returned(io_err(&error)),
    };
    // OTP falls back to protocol 0 rather than failing when neither the
    // descriptor nor the options name one.
    let protocol = adopted_socket_int(&duplicate, libc::SO_PROTOCOL)
        .or(opt_protocol)
        .unwrap_or(0);
    let listening =
        adopted_socket_int(&duplicate, libc::SO_ACCEPTCONN).is_some_and(|value| value != 0);

    let socket = socket2::Socket::from(duplicate);
    let bound = socket
        .local_addr()
        .ok()
        .and_then(|address| endpoint_from_sockaddr(&address))
        .is_some();
    let state = match adopted_socket_state(socket, domain, typ, listening) {
        Ok(state) => state,
        Err(error) => return returned(io_err(&error)),
    };

    let (ref_term, key) = mint_ref_in(&registry);
    let owner = async_bif::owning_pid_attribution()
        .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let registry_inbox = native_message_inbox::current_or_fallback();
    let use_registry = match map_get(&opts, "use_registry").as_ref().and_then(atom_name) {
        Some("true") => true,
        Some("false") => false,
        _ => registry.default_use_registry.load(Ordering::Acquire),
    };
    let mut slot = Slot::new(
        SocketRegistryEntry::new(
            socket_ref_identity(&ref_term).expect("new socket handle is a reference"),
            Arc::clone(&registry_inbox),
            use_registry,
        ),
        domain,
        typ,
        protocol,
        owner,
        state,
    );
    slot.origin = if map_get(&opts, "dup").as_ref().and_then(atom_name) == Some("false") {
        SocketOrigin::Adopted(raw_fd)
    } else {
        SocketOrigin::Duplicated(raw_fd)
    };
    slot.bound.store(bound, Ordering::Release);
    slot.listening.store(listening, Ordering::Release);
    registry.insert(key, Arc::new(slot));
    if use_registry {
        notify_socket_registry(
            &registry_inbox,
            "add",
            &socket_ref_identity(&ref_term).expect("new socket handle is a reference"),
        );
    }
    Ok((ok_tuple(ref_term), use_registry))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "open", arity = 2, cost = 30)]
pub fn bif_ps_open_2(fd: Term, opts: Term) -> Result<NativeOutcome, Exception> {
    let (result, registered) = ps_open_2(fd, opts)?;
    if registered && async_bif::owning_pid_attribution().is_some() {
        let reference = ok_reference(&result).expect("open success carries a reference");
        trap_io(
            async move { SocketTrapReply::Ref(reference) },
            #[cfg(feature = "term-heap-kernel-migration")]
            socket_trap_reply_to_term,
            #[cfg(feature = "term-heap-kernel-migration")]
            build_socket_trap_reply,
        )
    } else {
        Ok(NativeOutcome::Return(result))
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "open", arity = 4, cost = 30)]
pub fn bif_ps_open_4(
    domain: Term,
    typ: Term,
    protocol: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    let (result, registered) = ps_open_4(domain, typ, protocol, opts)?;
    if registered && async_bif::owning_pid_attribution().is_some() {
        // Preserve the NIF's message-order guarantee: a following
        // `socket:which_sockets/0,1` request must enter the registry mailbox
        // after this add notification.
        let reference = ok_reference(&result).expect("open success carries a reference");
        trap_io(
            async move { SocketTrapReply::Ref(reference) },
            #[cfg(feature = "term-heap-kernel-migration")]
            socket_trap_reply_to_term,
            #[cfg(feature = "term-heap-kernel-migration")]
            build_socket_trap_reply,
        )
    } else {
        Ok(NativeOutcome::Return(result))
    }
}

// ---------------------------------------------------------------------------
// prim_socket:bind/2
// ---------------------------------------------------------------------------

/// `prim_socket:bind(SockRef, SockAddr) -> ok | {error, _}`
///
/// For a UDP (`dgram`) socket we also convert to a `tokio::net::UdpSocket` here
/// so later `sendto`/`recvfrom` readiness waits can use the reactor.
///
/// OTP: `prim_socket.erl` `bind/2` -> `nif_bind/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "bind", arity = 2, cost = 15)]
pub fn bif_ps_bind_2(sref: Term, addr: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let sa = match parse_socket_endpoint(&addr) {
        Ok(sa) => sa,
        Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
            return Ok(error);
        }
        Err(SockaddrParseError::Raise(exception)) => return Err(exception),
    };
    if !matches!(
        (&sa, slot.domain),
        (SocketEndpoint::Inet(SocketAddr::V4(_)), SockDomain::Inet)
            | (SocketEndpoint::Inet(SocketAddr::V6(_)), SockDomain::Inet6)
            | (SocketEndpoint::Local(_), SockDomain::Local)
    ) {
        return Ok(err_atom("eafnosupport"));
    }

    let mut st = slot.state.lock().expect("slot lock");
    match &mut *st {
        SockState::Raw(sock) => {
            if let Err(e) = bind_endpoint(sock, &sa) {
                return Ok(io_err(&e));
            }
            // A message-oriented socket is usable immediately after bind;
            // promote it to a reactor-registered Tokio socket for
            // sendto/recvfrom readiness.
            if slot.typ.is_message_oriented() {
                if let Err(e) = sock.set_nonblocking(true) {
                    return Ok(io_err(&e));
                }
                let owned = std::mem::replace(&mut *st, SockState::Closed);
                let SockState::Raw(sock) = owned else {
                    unreachable!("checked Raw above")
                };
                match ModernDatagram::from_socket(slot.domain, sock) {
                    Ok(u) => *st = SockState::Udp(Arc::new(u)),
                    Err(e) => return Ok(io_err(&e)),
                }
            }
            slot.bound.store(true, Ordering::Release);
            Ok(ok())
        }
        SockState::Udp(socket) if !slot.bound.load(Ordering::Acquire) => {
            // A prior `sendto` can promote a datagram descriptor into Tokio's
            // reactor before the host has assigned it a local address. Let the
            // host decide whether that descriptor is still bindable. After a
            // successful implicit bind, bind(2) returns `EINVAL` as it does for
            // OTP's descriptor.
            match bind_endpoint(&socket2::SockRef::from(socket.as_ref()), &sa) {
                Ok(()) => {
                    slot.bound.store(true, Ordering::Release);
                    Ok(ok())
                }
                Err(error) => Ok(io_err(&error)),
            }
        }
        SockState::Closed => Ok(err_atom("closed")),
        _ => Ok(err_atom("einval")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:listen/2
// ---------------------------------------------------------------------------

/// `prim_socket:listen(SockRef, Backlog) -> ok | {error, _}`
///
/// OTP: `prim_socket.erl` `listen/2` -> `nif_listen/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "listen", arity = 2, cost = 15)]
pub fn bif_ps_listen_2(sref: Term, backlog: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let backlog = match backlog.view() {
        ReprView::Int(n) if n >= 0 => n as i32,
        _ => 5,
    };

    // A message-oriented descriptor has nothing to accept, so `listen` must not
    // turn it into a stream listener. On SCTP one-to-many sockets the call is
    // meaningful -- it opens the descriptor to inbound associations -- and
    // implicitly binds it. On UDP and raw sockets the host answers `ENOTSUP`,
    // which is also what OTP reports.
    if slot.typ.is_message_oriented() {
        let mut st = slot.state.lock().expect("slot lock");
        let result = match &mut *st {
            SockState::Closed => return Ok(err_atom("closed")),
            SockState::Udp(socket) => socket2::SockRef::from(socket.as_ref()).listen(backlog),
            SockState::Raw(socket) => {
                // Only promote to the reactor once the host has accepted the
                // call; a rejected `listen` must leave the descriptor exactly
                // as the caller left it.
                match socket
                    .listen(backlog)
                    .and_then(|()| socket.set_nonblocking(true))
                {
                    Err(error) => Err(error),
                    Ok(()) => {
                        let owned = std::mem::replace(&mut *st, SockState::Closed);
                        let SockState::Raw(owned) = owned else {
                            unreachable!("checked Raw above")
                        };
                        match ModernDatagram::from_socket(slot.domain, owned) {
                            Ok(udp) => {
                                *st = SockState::Udp(Arc::new(udp));
                                Ok(())
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
            }
            _ => return Ok(err_atom("einval")),
        };
        return match result {
            // `listen(2)` assigns a local address of its own when the caller
            // did not bind, but OTP still reports only the states the caller
            // actually reached, so `bound` stays where `bind` left it.
            Ok(()) => {
                slot.listening.store(true, Ordering::Release);
                Ok(ok())
            }
            Err(error) => Ok(io_err(&error)),
        };
    }

    let mut st = slot.state.lock().expect("slot lock");
    match &mut *st {
        // Ask the host first and only then take the descriptor out of its slot.
        // Taking it up front and leaving `Closed` on every failure path killed
        // a descriptor OTP leaves retryable: a `listen(2)` the host refuses --
        // `EADDRINUSE`, `EOPNOTSUPP` on an unbound raw socket -- must leave the
        // caller with exactly the descriptor it had, which is what the
        // message-oriented branch above already does.
        SockState::Raw(sock) => {
            if let Err(e) = sock
                .listen(backlog)
                .and_then(|()| sock.set_nonblocking(true))
            {
                return Ok(io_err(&e));
            }
            let owned = std::mem::replace(&mut *st, SockState::Closed);
            let SockState::Raw(sock) = owned else {
                unreachable!("checked Raw above")
            };
            // `from_std` registers with the reactor; we are on the scheduler
            // thread which already runs inside the daemon's tokio runtime.
            let listener = match slot.domain {
                SockDomain::Inet | SockDomain::Inet6 => {
                    let std_listener: std::net::TcpListener = sock.into();
                    TcpListener::from_std(std_listener).map(ModernListener::Tcp)
                }
                SockDomain::Local => {
                    let std_listener: std::os::unix::net::UnixListener = sock.into();
                    UnixListener::from_std(std_listener).map(ModernListener::Unix)
                }
            };
            match listener {
                Ok(l) => {
                    *st = SockState::Listener(Arc::new(l));
                    Ok(ok())
                }
                Err(e) => {
                    *st = SockState::Closed;
                    Ok(io_err(&e))
                }
            }
        }
        SockState::Closed => Ok(err_atom("closed")),
        _ => Ok(err_atom("einval")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:accept/2  (select protocol)
// ---------------------------------------------------------------------------

/// `prim_socket:accept(LSockRef, AccRef) -> {ok, SockRef} | select | {error, _}`
///
/// Non-blocking accept. When a connection is queued, registers the accepted
/// socket and returns `{ok, SockRef}` directly (`socket.erl`'s `accept_result`
/// clause). When it would block, arms an fd-readiness future that delivers
/// `{'$socket', {'$socket', LSockRef}, select, AccRef}` when the listen socket
/// becomes readable, and returns the bare `select` atom -- which `socket.erl`'s
/// `accept_nowait` wraps as `{select, {select_info, accept, AccRef}}` and
/// `accept_deadline` waits on in its `receive` loop.
///
/// OTP: `prim_socket.erl` `accept/2` -> `nif_accept/2`; `socket.erl`
/// `accept_nowait`/`accept_deadline`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "accept", arity = 2, cost = 50)]
pub fn bif_ps_accept_2(lref: Term, accref: Term) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&lref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let listener = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Listener(l) => l.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            // A message-oriented descriptor never produces one: SCTP
            // one-to-many associations arrive as messages on the same socket,
            // and datagram and raw sockets have no association at all.
            _ if slot.typ.is_message_oriented() => {
                return Ok(NativeOutcome::Return(err_atom("enotsup")));
            }
            _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
        }
    };
    let use_registry = slot.registry.use_registry.load(Ordering::Acquire);
    let registry_inbox = Arc::clone(&slot.registry.registry_inbox);
    let owner = async_bif::owning_pid_attribution();
    let admission = match (owner.clone(), select_handle(&accref)) {
        (Some(owner), Some(handle)) => {
            match admit_operation(&slot.accept_queue, &slot.pending_accept, &handle, owner) {
                QueueAdmission::Waiting(registration) => {
                    arm_queued_accept_ready(&lref, &handle, registration, listener);
                    return Ok(NativeOutcome::Return(atom("select")));
                }
                QueueAdmission::SystemLimit => {
                    return Ok(NativeOutcome::Return(err_atom("system_limit")));
                }
                QueueAdmission::Active(registration) => Some((handle, registration)),
            }
        }
        _ => None,
    };
    let registry =
        current_prim_socket_registry().ok_or_else(Exception::system_limit_no_interner)?;
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .acc_tries += 1;
    // The operation itself always happens here. A readiness task only wakes
    // the caller so cancellation cannot dequeue or orphan a connection.
    match try_accept_now(&listener) {
        AcceptNow::Ready(stream) => {
            complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_success += 1;
            let accepted = register_accepted(
                &registry,
                &registry_inbox,
                stream,
                SockIdentity::of(&slot),
                owner.clone(),
                use_registry,
            );
            let result = ok_tuple(accepted);
            if use_registry && async_bif::owning_pid_attribution().is_some() {
                let reference = ok_reference(&result).expect("accept success carries a reference");
                trap_io(
                    async move { SocketTrapReply::Ref(reference) },
                    #[cfg(feature = "term-heap-kernel-migration")]
                    socket_trap_reply_to_term,
                    #[cfg(feature = "term-heap-kernel-migration")]
                    build_socket_trap_reply,
                )
            } else {
                Ok(NativeOutcome::Return(result))
            }
        }
        AcceptNow::Error(e) => {
            complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_fails += 1;
            Ok(NativeOutcome::Return(io_err(&e)))
        }
        AcceptNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_waits += 1;
            if let Some((handle, registration)) = admission {
                arm_queued_accept_ready(&lref, &handle, registration, listener);
            }
            Ok(NativeOutcome::Return(atom("select")))
        }
    }
}

/// What a descriptor answers when asked what it is.
#[derive(Clone, Copy)]
struct SockIdentity {
    domain: SockDomain,
    typ: SockType,
    protocol: i32,
}

impl SockIdentity {
    fn of(slot: &Slot) -> Self {
        Self {
            domain: slot.domain,
            typ: slot.typ,
            protocol: slot.protocol,
        }
    }
}

/// Register a freshly-accepted stream in the socket table, returning its socket
/// reference term.
///
/// The identity is the listen socket's, not one derived from the accepted
/// stream: an accepted SCTP association reports `sctp`, not the `tcp` that a
/// stream listener would otherwise imply.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn register_accepted(
    registry: &PrimSocketRegistry,
    registry_inbox: &Arc<NativeMessageInbox>,
    stream: impl Into<ModernStream>,
    identity: SockIdentity,
    owner: Option<Pid>,
    use_registry: bool,
) -> Term {
    let (ref_term, key) = mint_ref_in(registry);
    let owner = owner.filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let new_slot = Arc::new(Slot::new(
        SocketRegistryEntry::new(
            socket_ref_identity(&ref_term).expect("new socket handle is a reference"),
            Arc::clone(registry_inbox),
            use_registry,
        ),
        identity.domain,
        identity.typ,
        identity.protocol,
        owner,
        make_stream_state(stream),
    ));
    registry.insert(key, new_slot);
    if use_registry {
        notify_socket_registry(
            registry_inbox,
            "add",
            &socket_ref_identity(&ref_term).expect("new socket handle is a reference"),
        );
    }
    ref_term
}

/// Result of a single non-blocking `accept(2)` attempt.
enum AcceptNow {
    /// A connection was dequeued.
    Ready(ModernStream),
    /// The listen socket had no queued connection (would block).
    WouldBlock,
    /// A real accept error.
    Error(io::Error),
}

/// Attempt one non-blocking accept on a reactor-registered `TcpListener`.
///
/// A single `poll_accept` with a no-op waker is the non-blocking equivalent of
/// OTP's `accept(2)` attempt. DREAM arms the actual readiness wait separately,
/// on a duplicated descriptor, so discarding this waker is safe.
fn try_accept_now(listener: &ModernListener) -> AcceptNow {
    let mut context = Context::from_waker(Waker::noop());
    match listener.poll_accept(&mut context) {
        Poll::Ready(Ok(stream)) => AcceptNow::Ready(stream),
        Poll::Ready(Err(error)) => AcceptNow::Error(error),
        Poll::Pending => AcceptNow::WouldBlock,
    }
}

// ---------------------------------------------------------------------------
// prim_socket:connect/3  (select protocol) and connect/1 (finalize)
// ---------------------------------------------------------------------------

/// `prim_socket:connect(SockRef, ConnectRef, SockAddr) -> ok | select | {error, _}`
///
/// Sets the raw socket non-blocking and issues `connect(2)`. When the connect
/// completes immediately (rare on TCP), finalizes the stream and returns `ok`.
/// On the usual `EINPROGRESS`, converts to a `TcpStream`, arms a writability
/// future, and returns the bare `select` atom -- which `socket.erl`'s
/// `connect_nowait` wraps as `{select, {select_info, connect, Handle}}` and
/// `connect_deadline` waits on. When writable, the armed future finalizes the
/// stream and delivers `{'$socket', {'$socket', SockRef}, select, ConnectRef}`;
/// on a connect error it delivers `{'$socket', {'$socket', SockRef}, abort,
/// {ConnectRef, Reason}}` (`socket.erl`'s `abort` clause). The `select`-path
/// finalize is `connect/1` below.
///
/// OTP: `prim_socket.erl` `connect/3` -> `nif_connect/3`; `socket.erl`
/// `connect_nowait`/`connect_deadline`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "connect", arity = 3, cost = 30)]
pub fn bif_ps_connect_3(sref: Term, cref: Term, addr: Term) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let sa = match parse_socket_endpoint(&addr) {
        Ok(sa) => sa,
        Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
            return Ok(NativeOutcome::Return(error));
        }
        Err(SockaddrParseError::Raise(exception)) => return Err(exception),
    };
    if !matches!(
        (&sa, slot.domain),
        (SocketEndpoint::Inet(SocketAddr::V4(_)), SockDomain::Inet)
            | (SocketEndpoint::Inet(SocketAddr::V6(_)), SockDomain::Inet6)
            | (SocketEndpoint::Local(_), SockDomain::Local)
    ) {
        return Ok(NativeOutcome::Return(err_atom("eafnosupport")));
    }
    // A message-oriented descriptor stays a datagram descriptor: `connect(2)`
    // only records the default peer, there is no handshake to wait for, and
    // `sendto`/`recvfrom` keep working alongside `send`/`recv`. OTP answers
    // `ok` straight from the NIF for this case.
    if slot.typ.is_message_oriented() {
        let udp = match datagram_descriptor(&slot) {
            Ok(udp) => udp,
            Err(error) => return Ok(NativeOutcome::Return(error)),
        };
        return Ok(NativeOutcome::Return(
            match connect_endpoint(&socket2::SockRef::from(udp.as_ref()), &sa) {
                Ok(()) => ok(),
                Err(error) => io_err(&error),
            },
        ));
    }

    let owner = async_bif::owning_pid_attribution();
    // Take the raw socket out; leave a closed marker until the converted stream
    // is installed so a concurrent operation never observes a missing fd.
    let raw = {
        let mut st = slot.state.lock().expect("slot lock");
        match std::mem::replace(&mut *st, SockState::Closed) {
            SockState::Raw(s) => s,
            other => {
                *st = other;
                return Ok(NativeOutcome::Return(err_atom("einval")));
            }
        }
    };
    if let Err(e) = raw.set_nonblocking(true) {
        *slot.state.lock().expect("slot") = SockState::Closed;
        return Ok(NativeOutcome::Return(io_err(&e)));
    }
    let in_progress = match connect_endpoint(&raw, &sa) {
        Ok(()) => false,
        Err(ref error) if error.raw_os_error() == Some(libc::EISCONN) => false,
        Err(ref e) if connect_in_progress(e) => true,
        Err(e) => {
            *slot.state.lock().expect("slot") = SockState::Closed;
            return Ok(NativeOutcome::Return(io_err(&e)));
        }
    };
    // `from_std` registers with the reactor; done here on-slot (which runs in
    // the daemon's tokio context) before any move into the readiness task.
    let stream = match slot.domain {
        SockDomain::Inet | SockDomain::Inet6 => {
            let std_stream: std::net::TcpStream = raw.into();
            TcpStream::from_std(std_stream).map(ModernStream::Tcp)
        }
        SockDomain::Local => {
            let std_stream: std::os::unix::net::UnixStream = raw.into();
            UnixStream::from_std(std_stream).map(ModernStream::Unix)
        }
    };
    let stream = match stream {
        Ok(s) => s,
        Err(e) => {
            *slot.state.lock().expect("slot") = SockState::Closed;
            return Ok(NativeOutcome::Return(io_err(&e)));
        }
    };
    if !in_progress {
        // Connect completed synchronously: finalize now, return `ok`.
        *slot.state.lock().expect("slot") = make_stream_state(stream);
        return Ok(NativeOutcome::Return(ok()));
    }
    // EINPROGRESS: keep the stream in the slot and arm only a non-consuming
    // writability notification. `connect/1` verifies the result after wakeup,
    // matching OTP's Unix select state machine.
    let readiness_socket = socket2::SockRef::from(&stream).try_clone();
    *slot.state.lock().expect("slot") = SockState::Connecting(stream);
    if let Some(owner) = owner
        && let Some(handle) = select_handle(&cref)
    {
        arm_connect_ready(&slot, &sref, &handle, owner, readiness_socket);
    }
    Ok(NativeOutcome::Return(atom("select")))
}

/// `prim_socket:connect(SockRef) -> ok | {error, _}`
///
/// The `select`-path finalize, called by `socket.erl` after the `connect`
/// select message arrives (both the `nowait` and the blocking `connect_deadline`
/// paths funnel through here). By the time the caller receives that message the
/// caller receives that message, this function verifies the pending connect's
/// socket error and only then transitions the descriptor to a connected stream.
///
/// OTP: `prim_socket.erl` `connect/1` -> `nif_connect/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "connect", arity = 1, cost = 10)]
pub fn bif_ps_connect_1(sref: Term) -> Result<Term, Exception> {
    let Some(slot) = get_slot(&sref) else {
        return Ok(err_atom("closed"));
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_connect, owner.as_ref());
    let mut state = slot.state.lock().expect("slot");
    match std::mem::replace(&mut *state, SockState::Closed) {
        SockState::Connecting(stream) => match stream.take_error() {
            Ok(Some(error)) => Ok(io_err(&error)),
            Ok(None) => {
                *state = make_stream_state(stream);
                Ok(ok())
            }
            Err(error) => Ok(io_err(&error)),
        },
        SockState::Stream(stream) => {
            *state = SockState::Stream(stream);
            Ok(ok())
        }
        other => {
            *state = other;
            Ok(err_atom("einval"))
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:send/4  (select protocol)
// ---------------------------------------------------------------------------

/// `prim_socket:send(SockRef, Bin, FlagsOrCont, SendRef) ->
///     ok | {select, Cont} | {select, RestBin, Cont} | {error, _}`
///
/// Performs one nonblocking write. A complete write returns `ok`; a blocked or
/// partial write arms a non-consuming writability notification and returns the
/// continuation shape consumed by `socket.erl`. The unsent binary stays in the
/// Erlang wrapper, so canceling readiness cannot write abandoned data.
///
/// OTP: `prim_socket.erl` `send/4` -> `nif_send/4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "send", arity = 4, cost = 15)]
pub fn bif_ps_send_4(
    sref: Term,
    bin: Term,
    flags_or_cont: Term,
    sendref: Term,
) -> Result<NativeOutcome, Exception> {
    let flags = match decode_msg_flags(&flags_or_cont) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let wr = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Stream(s) => s.wr.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            // A connected datagram descriptor sends with `send(2)`; there is no
            // write half to buffer through, and its readiness edge is the
            // descriptor's own.
            SockState::Udp(_) | SockState::Raw(_) if slot.typ.is_message_oriented() => {
                drop(st);
                return ps_send_datagram(&slot, &sref, &bin, flags, &sendref);
            }
            _ => return Ok(NativeOutcome::Return(err_atom("enotconn"))),
        }
    };
    let data = match iodata_bytes(&bin) {
        Some(d) => d,
        None => {
            return Ok(NativeOutcome::Return(err_invalid(Term::tuple(vec![atom(
                "data",
            )]))));
        }
    };
    let Some(handle) = select_handle(&sendref) else {
        return Err(Exception::badarg());
    };
    let owner = async_bif::owning_pid_attribution();
    // `prim_socket.erl` uses the encoded flag integer as opaque continuation
    // data. DREAM hosts that encoder, so preserve the actual syscall mask.
    let continuation = Term::from(flags as i64);
    let admission = match owner.clone() {
        Some(owner) => match admit_operation(&slot.write_queue, &slot.pending_send, &handle, owner)
        {
            QueueAdmission::Waiting(registration) => {
                arm_queued_send_ready(&sref, registration, wr);
                return Ok(NativeOutcome::Return(Term::tuple(vec![
                    atom("select"),
                    continuation,
                ])));
            }
            QueueAdmission::SystemLimit => {
                return Ok(NativeOutcome::Return(err_atom("system_limit")));
            }
            QueueAdmission::Active(registration) => Some(registration),
        },
        None => None,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    match try_write_now(&wr, &data, flags) {
        WriteNow::Complete(written) => {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            Ok(NativeOutcome::Return(ok()))
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            if let Some(registration) = admission {
                arm_queued_send_ready(&sref, registration, Arc::clone(&wr));
            }
            Ok(NativeOutcome::Return(Term::tuple(vec![
                atom("select"),
                Term::binary(data[written..].to_vec()),
                continuation,
            ])))
        }
        WriteNow::WouldBlock => {
            if let Some(registration) = admission {
                arm_queued_send_ready(&sref, registration, wr);
            }
            Ok(NativeOutcome::Return(Term::tuple(vec![
                atom("select"),
                continuation,
            ])))
        }
        WriteNow::Error(error) => {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            Ok(NativeOutcome::Return(io_err(&error)))
        }
    }
}

enum WriteNow {
    Complete(usize),
    Partial(usize),
    WouldBlock,
    Error(io::Error),
}

fn try_write_now(wr: &Arc<Mutex<Option<ModernWriteHalf>>>, data: &[u8], flags: i32) -> WriteNow {
    use std::os::fd::AsRawFd;

    let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(write) = write.as_ref() else {
        return WriteNow::Error(io::ErrorKind::NotConnected.into());
    };
    match nix::sys::socket::send(
        write.as_fd().as_raw_fd(),
        data,
        nix::sys::socket::MsgFlags::from_bits_retain(flags),
    )
    .map_err(nix_io_error)
    {
        Ok(written) if written == data.len() => WriteNow::Complete(written),
        Ok(written) => WriteNow::Partial(written),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            WriteNow::WouldBlock
        }
        Err(error) => WriteNow::Error(error),
    }
}

/// `prim_socket:send/4` on a connected message-oriented descriptor.
///
/// `send(2)` with no destination: a datagram either goes whole or not at all,
/// so there is no partial-write continuation, and a full socket buffer arms the
/// same writability watcher `sendto` uses.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_send_datagram(
    slot: &Arc<Slot>,
    sref: &Term,
    bin: &Term,
    flags: i32,
    sendref: &Term,
) -> Result<NativeOutcome, Exception> {
    use std::os::fd::{AsFd, AsRawFd};

    let udp = match datagram_descriptor(slot) {
        Ok(udp) => udp,
        Err(error) => return Ok(NativeOutcome::Return(error)),
    };
    let data = match iodata_bytes(bin) {
        Some(data) => data,
        None => {
            return Ok(NativeOutcome::Return(err_invalid(Term::tuple(vec![atom(
                "data",
            )]))));
        }
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_send, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    // `prim_socket.erl` uses the encoded flag integer as opaque continuation
    // data, exactly as the stream path does.
    let continuation = Term::from(flags as i64);
    match nix::sys::socket::send(
        udp.as_fd().as_raw_fd(),
        &data,
        nix::sys::socket::MsgFlags::from_bits_retain(flags),
    )
    .map_err(nix_io_error)
    {
        Ok(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            Ok(NativeOutcome::Return(ok()))
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            // Consume any stale writable readiness so the next wait needs a
            // fresh host edge, the same guard `sendto` applies.
            let _ = udp.try_write_io(|| Err::<(), _>(io::ErrorKind::WouldBlock.into()));
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            match (owner, select_handle(sendref)) {
                (Some(owner), Some(handle)) => {
                    arm_sendto_ready(slot, sref, &handle, owner, udp);
                    Ok(NativeOutcome::Return(Term::tuple(vec![
                        atom("select"),
                        continuation,
                    ])))
                }
                _ => Ok(NativeOutcome::Return(err_atom("eagain"))),
            }
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            Ok(NativeOutcome::Return(io_err(&error)))
        }
    }
}

/// `prim_socket:recv/4` on a connected message-oriented descriptor.
///
/// One `recvmsg(2)` returns one whole datagram, so `Length` only sizes the
/// buffer and there is no `{select, PartialBin}` case the stream path has. The
/// direct syscall (rather than a tokio receive) is the same choice `recvfrom`
/// documents: tokio's cached readiness can report `WouldBlock` while a datagram
/// is already queued.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_recv_datagram(
    slot: &Arc<Slot>,
    sref: &Term,
    length: &Term,
    flags: i32,
    recvref: &Term,
) -> Result<NativeOutcome, Exception> {
    use std::os::fd::AsFd;

    let udp = match datagram_descriptor(slot) {
        Ok(udp) => udp,
        Err(error) => return Ok(NativeOutcome::Return(error)),
    };
    let want = match length.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => slot.recv_buffer_size(),
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_recv, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    match udp_recvmsg_once(slot.domain, udp.as_fd(), want.max(1), 1, flags) {
        Ok((_source, _ctrl, data, _flags)) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(data.len());
            Ok(NativeOutcome::Return(ok_tuple(Term::binary(data))))
        }
        Err(ref error) if error.kind() == io::ErrorKind::WouldBlock => {
            match (owner, select_handle(recvref)) {
                (Some(owner), Some(handle)) => {
                    slot.counters
                        .lock()
                        .expect("socket counters poisoned")
                        .read_waits += 1;
                    arm_datagram_recv_ready(slot, sref, &handle, owner, udp);
                    Ok(NativeOutcome::Return(atom("select")))
                }
                (_, Some(handle)) => {
                    let _ = handle;
                    Ok(NativeOutcome::Return(atom("select")))
                }
                _ => Ok(NativeOutcome::Return(atom("timeout"))),
            }
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            Ok(NativeOutcome::Return(io_err(&error)))
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:recv/4  (select protocol)
// ---------------------------------------------------------------------------

/// `prim_socket:recv(SockRef, Length, Flags, RecvRef) ->`
///     `{ok, Bin} | select | {select, Bin} | timeout | {timeout, Bin} | {error, _}`
///
/// `Length == 0` means "return whatever is available" (a single read);
/// `Length > 0` reads exactly that many bytes. Non-blocking: a `RecvRef`
/// reference selects async mode -- on would-block it arms an fd-readiness future
/// that delivers `{'$socket', {'$socket', SockRef}, select, RecvRef}` when the
/// socket becomes readable and returns `select` (or `{select, PartialBin}` when
/// a `Length > 0` read got some but not all bytes). The poll-only `zero` handle
/// (Timeout == 0) instead returns `timeout` / `{timeout, PartialBin}` and arms
/// nothing. `socket.erl`'s `recv_nowait` / `recv_deadline` / `recv_zero` drive
/// the rest.
///
/// OTP: `prim_socket.erl` `recv/4` -> `nif_recv/4`; `socket.erl` `recv_nowait`
/// / `recv_deadline` / `recv_zero`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "recv", arity = 4, cost = 20)]
pub fn bif_ps_recv_4(
    sref: Term,
    length: Term,
    flags: Term,
    recvref: Term,
) -> Result<NativeOutcome, Exception> {
    let flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let rd = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Stream(s) => s.rd.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            // A datagram is received whole by one `recv(2)`; there is no
            // partial-read continuation and no buffered read half.
            SockState::Udp(_) | SockState::Raw(_) if slot.typ.is_message_oriented() => {
                drop(st);
                return ps_recv_datagram(&slot, &sref, &length, flags, &recvref);
            }
            _ => return Ok(NativeOutcome::Return(err_atom("enotconn"))),
        }
    };
    let want = match length.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => 0,
    };
    let zero_plan = slot.zero_length_read_plan();
    let buffers = match prepare_stream_read(want, zero_plan) {
        Ok(buffers) => buffers,
        Err(()) => return Ok(NativeOutcome::Return(err_atom("system_limit"))),
    };
    let owner = async_bif::owning_pid_attribution();
    let admission = match (owner.clone(), select_handle(&recvref)) {
        (Some(owner), Some(handle)) => {
            match admit_operation(&slot.read_queue, &slot.pending_recv, &handle, owner) {
                QueueAdmission::Waiting(registration) => {
                    arm_queued_recv_ready(&sref, registration, rd);
                    return Ok(NativeOutcome::Return(atom("select")));
                }
                QueueAdmission::SystemLimit => {
                    return Ok(NativeOutcome::Return(err_atom("system_limit")));
                }
                QueueAdmission::Active(registration) => Some(registration),
            }
        }
        _ => None,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    match try_read_now(&rd, want, zero_plan, flags, buffers) {
        ReadNow::Data(bytes) => {
            complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(bytes.len());
            Ok(NativeOutcome::Return(ok_tuple(Term::binary(bytes))))
        }
        ReadNow::Eof(partial) => {
            complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            Ok(NativeOutcome::Return(recv_terminal("closed", partial)))
        }
        ReadNow::Error(reason, partial) => {
            complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            Ok(NativeOutcome::Return(recv_terminal(reason, partial)))
        }
        ReadNow::WouldBlock(partial) => match select_handle(&recvref) {
            // Async/select mode: arm readiness, return `select` / `{select, Bin}`.
            Some(_handle) => {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                if let Some(registration) = admission {
                    arm_queued_recv_ready(&sref, registration, rd);
                }
                Ok(NativeOutcome::Return(select_or_partial("select", partial)))
            }
            // Poll-only (`zero` handle, Timeout == 0): no select machinery.
            None => Ok(NativeOutcome::Return(select_or_partial("timeout", partial))),
        },
    }
}

/// Result of a single non-blocking stream read attempt.
enum ReadNow {
    /// The requested data (all of `Length`, or whatever was available for
    /// `Length == 0`).
    Data(Vec<u8>),
    /// Orderly peer shutdown: `recv(2)` returned 0. OTP maps a stream EOF to
    /// `{error, closed}` (`recv_check_result` in `unix_socket_syncio.c`). The
    /// vector carries any bytes read before the FIN on a `Length > 0` receive,
    /// for OTP's `{error, {closed, Data}}` partial-data shape.
    Eof(Vec<u8>),
    /// A read error: `recv(2)` returned -1 with a mapped errno atom (e.g.
    /// `econnreset`, `etimedout`). The vector carries any partial bytes read
    /// before the error, for OTP's `{error, {Reason, Data}}` shape
    /// (`recv_check_fail` / `socket.erl` `recv_error/2`).
    Error(&'static str, Vec<u8>),
    /// Would block; carries any partial bytes already read (only non-empty for
    /// a `Length > 0` short read).
    WouldBlock(Vec<u8>),
}

/// Reserve all memory the stream receive can fill before admitting a reader
/// or consuming socket bytes. The syscall scratch is bounded independently of
/// the requested result size; the latter is retained as a fallible capacity
/// reservation so the read loop performs no further allocation.
struct PreparedStreamRead {
    output: Vec<u8>,
    scratch: Vec<u8>,
}

const STREAM_RECV_SYSCALL_BYTES: usize = 64 * 1024;

fn prepare_stream_read(want: usize, zero_plan: (u32, usize)) -> Result<PreparedStreamRead, ()> {
    let output_limit = if want == 0 {
        (zero_plan.0 as usize).checked_mul(zero_plan.1).ok_or(())?
    } else {
        want
    };
    if output_limit > isize::MAX as usize {
        return Err(());
    }
    let mut output = Vec::new();
    output.try_reserve_exact(output_limit).map_err(|_| ())?;
    let scratch_len = if want == 0 { zero_plan.1 } else { want }.min(STREAM_RECV_SYSCALL_BYTES);
    let mut scratch = Vec::new();
    scratch.try_reserve_exact(scratch_len).map_err(|_| ())?;
    scratch.resize(scratch_len, 0);
    Ok(PreparedStreamRead { output, scratch })
}

/// Build a terminal receive error the way `socket.erl` does: the bare
/// `{error, Reason}` when nothing arrived, and the partial-data shape
/// `{error, {Reason, Data}}` when some bytes were received before the terminal
/// condition on a `Length > 0` receive (`socket.erl` `recv_error/2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_terminal(reason: &str, partial: Vec<u8>) -> Term {
    if partial.is_empty() {
        err_atom(reason)
    } else {
        Term::tuple(vec![
            atom("error"),
            Term::tuple(vec![atom(reason), Term::binary(partial)]),
        ])
    }
}

/// Build a `select` / `timeout` return, degrading to the 2-tuple `{Tag, Bin}`
/// form when a `Length > 0` read produced partial data (OTP's `{select, Bin}` /
/// `{timeout, Bin}` shapes).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn select_or_partial(tag: &str, partial: Vec<u8>) -> Term {
    if partial.is_empty() {
        atom(tag)
    } else {
        Term::tuple(vec![atom(tag), Term::binary(partial)])
    }
}

/// Attempt one non-blocking read on the stream's read half.
///
/// `Length == 0` returns whatever is available, sized by the descriptor's
/// `{otp, rcvbuf}` plan: up to `reads` buffers of `size` bytes, stopping as
/// soon as one comes back short. That is OTP's `recv_check_full_maybe_done`
/// loop, which is why `{4, 4}` on a stream yields sixteen bytes and a bare `4`
/// yields four. `Length > 0` loops instead until `want` bytes are collected or
/// the socket would block. A failed `try_lock` (a concurrent reader, e.g. an
/// in-flight readiness wait) is treated as would-block.
///
/// Reads issue a raw recv(2) on the stream's fd instead of tokio's
/// `try_read`: `try_read` consults tokio's cached readiness and can report
/// `WouldBlock` without issuing the syscall while data (or the EOF from a
/// peer `shutdown`) is already queued in the kernel — observed as a spurious
/// `{error,timeout}` where OTP reports `{error,closed}` in the shutdown
/// differential. The descriptor is non-blocking, so an empty buffer still
/// returns `WouldBlock` immediately.
fn try_read_now(
    rd: &Arc<tokio::sync::Mutex<ModernReadHalf>>,
    want: usize,
    zero_plan: (u32, usize),
    flags: i32,
    mut buffers: PreparedStreamRead,
) -> ReadNow {
    use std::os::fd::AsRawFd;

    let Ok(g) = rd.try_lock() else {
        return ReadNow::WouldBlock(Vec::new());
    };
    let msg_flags = nix::sys::socket::MsgFlags::from_bits_retain(flags);
    if want == 0 {
        let (reads, size) = zero_plan;
        'reads: for _ in 0..reads {
            let mut remaining = size;
            loop {
                let take = remaining.min(buffers.scratch.len());
                match nix::sys::socket::recv(
                    g.as_fd().as_raw_fd(),
                    &mut buffers.scratch[..take],
                    msg_flags,
                )
                .map_err(nix_io_error)
                {
                    Ok(0) => return ReadNow::Eof(buffers.output),
                    Ok(n) => {
                        buffers.output.extend_from_slice(&buffers.scratch[..n]);
                        remaining -= n;
                        // A short read ends this zero-length receive just as
                        // a short OTP `rbufsz` read does.
                        if n < take {
                            break 'reads;
                        }
                        if remaining == 0 {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if buffers.output.is_empty() {
                            return ReadNow::WouldBlock(buffers.output);
                        }
                        break 'reads;
                    }
                    Err(ref e) => return ReadNow::Error(io_reason(e), buffers.output),
                }
            }
        }
        return ReadNow::Data(buffers.output);
    }
    loop {
        let remaining = want - buffers.output.len();
        let take = remaining.min(buffers.scratch.len());
        match nix::sys::socket::recv(
            g.as_fd().as_raw_fd(),
            &mut buffers.scratch[..take],
            msg_flags,
        )
        .map_err(nix_io_error)
        {
            Ok(0) => return ReadNow::Eof(buffers.output),
            Ok(n) => {
                buffers.output.extend_from_slice(&buffers.scratch[..n]);
                if buffers.output.len() >= want {
                    return ReadNow::Data(buffers.output);
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                return ReadNow::WouldBlock(buffers.output);
            }
            Err(ref e) => return ReadNow::Error(io_reason(e), buffers.output),
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:sendto/4,5  (UDP, select protocol)
// ---------------------------------------------------------------------------

/// `prim_socket:sendto(SockRef, Bin, To, Flags, SendRef) ->`
///     `ok | {ok, Rest} | {select, Cont} | {error, _}`
///
/// Performs one nonblocking datagram send. `sendto(2)` is packet-oriented, so
/// a complete send returns `ok` and the unusual host partial-success case
/// returns `{ok, Rest}` without retrying the remainder as another datagram. A
/// blocked send arms writability and returns the opaque continuation consumed
/// by `prim_socket:sendto/4` after the select notification.
///
/// OTP: `prim_socket.erl` `sendto/4,5` -> `nif_sendto/5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendto", arity = 5, cost = 15)]
pub fn bif_ps_sendto_5(
    sref: Term,
    bin: Term,
    to: Term,
    flags: Term,
    sendref: Term,
) -> Result<NativeOutcome, Exception> {
    if !matches!(flags.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(Exception::function_clause_no_interner());
    }
    let encoded_flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => Term::from(flags as i64),
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let continuation = Term::tuple(vec![to.clone(), to.clone(), encoded_flags]);
    ps_sendto(&sref, &bin, &to, &sendref, continuation)
}

/// Continue a `sendto` after its select message. The three-element continuation
/// mirrors `prim_socket.erl`'s `{OriginalTo, EncodedTo, EncodedFlags}` shape;
/// DREAM retains the original address because it hosts the encoder itself.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendto", arity = 4, cost = 15)]
pub fn bif_ps_sendto_4(
    sref: Term,
    bin: Term,
    continuation: Term,
    sendref: Term,
) -> Result<NativeOutcome, Exception> {
    let to = match continuation.view() {
        ReprView::Tuple(parts) if parts.len() == 3 => parts[0].clone(),
        _ => return Err(Exception::function_clause_no_interner()),
    };
    ps_sendto(&sref, &bin, &to, &sendref, continuation)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_sendto(
    sref: &Term,
    bin: &Term,
    to: &Term,
    sendref: &Term,
    continuation: Term,
) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let dest = match parse_socket_endpoint(to) {
        Ok(sa) => sa,
        Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
            return Ok(NativeOutcome::Return(error));
        }
        Err(SockaddrParseError::Raise(exception)) => return Err(exception),
    };
    let data = match iodata_bytes(bin) {
        Some(d) => d,
        None => {
            return Ok(NativeOutcome::Return(err_invalid(Term::tuple(vec![atom(
                "data",
            )]))));
        }
    };
    let flags_term = match continuation.view() {
        ReprView::Tuple(parts) if parts.len() == 3 => &parts[2],
        _ => return Err(Exception::function_clause_no_interner()),
    };
    let flags = match decode_msg_flags(flags_term) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let Some(handle) = select_handle(sendref) else {
        return Err(Exception::badarg());
    };
    let udp = {
        let mut state = slot.state.lock().expect("slot lock");
        match &mut *state {
            SockState::Udp(socket) => Arc::clone(socket),
            SockState::Raw(socket) if slot.typ.is_message_oriented() => {
                // POSIX sendto(2) implicitly binds a fresh datagram socket.
                // Promote it to the reactor first so the initial syscall is
                // nonblocking and a WouldBlock result can use the ordinary
                // select lifecycle. The state mutex makes promotion atomic
                // with respect to another first sender.
                if let Err(error) = socket.set_nonblocking(true) {
                    return Ok(NativeOutcome::Return(io_err(&error)));
                }
                let raw = std::mem::replace(&mut *state, SockState::Closed);
                let SockState::Raw(raw) = raw else {
                    unreachable!("checked Raw above")
                };
                let udp = match ModernDatagram::from_socket(slot.domain, raw) {
                    Ok(socket) => Arc::new(socket),
                    Err(error) => return Ok(NativeOutcome::Return(io_err(&error))),
                };
                *state = SockState::Udp(Arc::clone(&udp));
                udp
            }
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
        }
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_send, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    use std::os::fd::{AsFd, AsRawFd};
    let destination = match SendAddr::resolve(&dest) {
        Ok(destination) => destination,
        Err(error) => return Ok(NativeOutcome::Return(io_err(&error))),
    };
    match destination.sendto(
        udp.as_fd().as_raw_fd(),
        &data,
        nix::sys::socket::MsgFlags::from_bits_retain(flags),
    ) {
        Ok(written) if written == data.len() => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            Ok(NativeOutcome::Return(ok()))
        }
        Ok(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            Ok(NativeOutcome::Return(ok_tuple(Term::binary(
                data[written..].to_vec(),
            ))))
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            // The syscall runs through `socket2` so the first attempt can be
            // immediate, like OTP's sendto(2). If Tokio retained an earlier
            // writable readiness bit, explicitly consume it before arming the
            // next wait; otherwise a still-full socket could spin through
            // select messages without another host readiness edge.
            let _ = udp.try_write_io(|| Err::<(), _>(io::ErrorKind::WouldBlock.into()));
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            if let Some(owner) = owner {
                arm_sendto_ready(&slot, sref, &handle, owner, udp);
            }
            Ok(NativeOutcome::Return(Term::tuple(vec![
                atom("select"),
                continuation,
            ])))
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            Ok(NativeOutcome::Return(io_err(&error)))
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:sendmsg/4,5  (UDP, select protocol + ancillary control messages)
// ---------------------------------------------------------------------------

/// An outbound control-message value, owned so the borrowed `nix`
/// `ControlMessage` can reference it across the `sendmsg(2)` call.
enum SendCmsg {
    TClass(libc::c_int),
    HopLimit(libc::c_int),
    PktInfo(libc::in6_pktinfo),
    Tos(u8),
    Ttl(libc::c_int),
    Ipv4PktInfo(libc::in_pktinfo),
}

/// Why a `sendmsg` control list could not be encoded, mapped to OTP's two
/// distinct error shapes.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum CtrlError {
    /// Unknown atom protocol level -> `{invalid, {protocol, Level}}`
    /// (OTP `prim_socket.erl` `enc_cmsgs` throw).
    Protocol(Term),
    /// A control message DREAM cannot encode (unsupported level/type or an
    /// undecodable value) -> `{invalid, {msg, ctrl, #{ctrl => Ctrl}}}`
    /// (OTP `nif_sendmsg` -> `sendmsg_invalid` with cause `ctrl`).
    Ctrl,
}

/// Collect a proper Erlang list into a vector of element terms; `None` for an
/// improper list.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn list_elements(t: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

/// Decode a control message's integer payload from its `value` (an integer)
/// or `data` (native-endian bytes) field, mirroring OTP's acceptance of both
/// forms for an integer cmsg.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_cmsg_int(entry: &Term) -> Option<libc::c_int> {
    if let Some(value) = map_get(entry, "value") {
        return socket_option_int(&value);
    }
    if let Some(data) = map_get(entry, "data")
        && let ReprView::Binary(bytes) = data.view()
    {
        return read_c_int(bytes);
    }
    None
}

/// Build an `in6_pktinfo` from an IPv6 address and interface index.
fn make_in6_pktinfo(addr: Ipv6Addr, ifindex: u32) -> libc::in6_pktinfo {
    libc::in6_pktinfo {
        ipi6_addr: libc::in6_addr {
            s6_addr: addr.octets(),
        },
        ipi6_ifindex: ifindex,
    }
}

/// Decode an IPv6 `pktinfo` control message from its `value`
/// (`#{addr, ifindex}`) or `data` (a 20-byte `in6_pktinfo`) field.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_cmsg_pktinfo(entry: &Term) -> Option<libc::in6_pktinfo> {
    if let Some(value) = map_get(entry, "value")
        && matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_))
    {
        let addr_term = map_get(&value, "addr")?;
        let addr = parse_v6(Some(&addr_term))?;
        let ifindex = map_get(&value, "ifindex")
            .as_ref()
            .and_then(socket_option_uint)?;
        return Some(make_in6_pktinfo(addr, ifindex));
    }
    if let Some(data) = map_get(entry, "data")
        && let ReprView::Binary(bytes) = data.view()
        && bytes.len() >= size_of::<libc::in6_pktinfo>()
    {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&bytes[..16]);
        let mut idx = [0u8; 4];
        idx.copy_from_slice(&bytes[16..20]);
        return Some(make_in6_pktinfo(
            Ipv6Addr::from(octets),
            u32::from_ne_bytes(idx),
        ));
    }
    None
}

/// Decode an IPv4 `pktinfo` control message from its `value`
/// (`#{addr, ifindex, spec_dst}`) or `data` (a 12-byte `in_pktinfo`) field.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_cmsg_ipv4_pktinfo(entry: &Term) -> Option<libc::in_pktinfo> {
    let make = |ifindex: i32, spec_dst: Ipv4Addr, addr: Ipv4Addr| libc::in_pktinfo {
        ipi_ifindex: ifindex,
        ipi_spec_dst: libc::in_addr {
            s_addr: u32::from(spec_dst).to_be(),
        },
        ipi_addr: libc::in_addr {
            s_addr: u32::from(addr).to_be(),
        },
    };
    if let Some(value) = map_get(entry, "value")
        && matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_))
    {
        let addr = parse_v4(map_get(&value, "addr").as_ref())?;
        let ifindex = map_get(&value, "ifindex")
            .as_ref()
            .and_then(socket_option_int)?;
        let spec_dst = parse_v4(map_get(&value, "spec_dst").as_ref())?;
        return Some(make(ifindex, spec_dst, addr));
    }
    if let Some(data) = map_get(entry, "data")
        && let ReprView::Binary(bytes) = data.view()
        && bytes.len() >= size_of::<libc::in_pktinfo>()
    {
        let word = |at: usize| {
            let mut buf = [0u8; 4];
            buf.copy_from_slice(&bytes[at..at + 4]);
            buf
        };
        return Some(libc::in_pktinfo {
            ipi_ifindex: i32::from_ne_bytes(word(0)),
            ipi_spec_dst: libc::in_addr {
                s_addr: u32::from_ne_bytes(word(4)),
            },
            ipi_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(word(8)),
            },
        });
    }
    None
}

/// Parse a `sendmsg` `ctrl` list into owned cmsg values. Mirrors the IPv6 half
/// of OTP's send-side cmsg decoding: an unknown atom protocol level is a
/// `{protocol, Level}` error; a known level whose type/value DREAM cannot
/// encode is a `ctrl` error. IP-level ancillary is a separate lane.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_send_ctrl(ctrl: &Term) -> Result<Vec<SendCmsg>, CtrlError> {
    let entries = list_elements(ctrl).ok_or(CtrlError::Ctrl)?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in &entries {
        if !matches!(entry.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
            return Err(CtrlError::Ctrl);
        }
        let level = map_get(entry, "level");
        let level = match level.as_ref().and_then(atom_name) {
            Some(level @ ("ipv6" | "ip")) => level,
            // Known protocol levels with no send-side ancillary DREAM encodes.
            Some("tcp" | "udp" | "socket") => return Err(CtrlError::Ctrl),
            // Unknown atom level: OTP's `enc_cmsgs` throws `{protocol, Level}`.
            Some(_) => return Err(CtrlError::Protocol(level.expect("atom_name matched"))),
            None => return Err(CtrlError::Ctrl),
        };
        let typ = map_get(entry, "type");
        match (level, typ.as_ref().and_then(atom_name)) {
            ("ipv6", Some("tclass")) => out.push(SendCmsg::TClass(
                send_cmsg_int(entry).ok_or(CtrlError::Ctrl)?,
            )),
            ("ipv6", Some("hoplimit")) => out.push(SendCmsg::HopLimit(
                send_cmsg_int(entry).ok_or(CtrlError::Ctrl)?,
            )),
            ("ipv6", Some("pktinfo")) => out.push(SendCmsg::PktInfo(
                send_cmsg_pktinfo(entry).ok_or(CtrlError::Ctrl)?,
            )),
            // `IP_TOS` carries a single byte outbound, unlike its `int`-valued
            // socket option, and accepts the same DSCP and service-class atoms.
            ("ip", Some("tos")) => {
                let value = map_get(entry, "value")
                    .as_ref()
                    .and_then(socket_option_ip_tos)
                    .or_else(|| {
                        map_get(entry, "data").and_then(|data| match data.view() {
                            ReprView::Binary(bytes) => bytes.first().map(|b| i32::from(*b)),
                            _ => None,
                        })
                    })
                    .ok_or(CtrlError::Ctrl)?;
                out.push(SendCmsg::Tos(
                    u8::try_from(value).map_err(|_| CtrlError::Ctrl)?,
                ));
            }
            ("ip", Some("ttl")) => {
                out.push(SendCmsg::Ttl(send_cmsg_int(entry).ok_or(CtrlError::Ctrl)?))
            }
            ("ip", Some("pktinfo")) => out.push(SendCmsg::Ipv4PktInfo(
                send_cmsg_ipv4_pktinfo(entry).ok_or(CtrlError::Ctrl)?,
            )),
            _ => return Err(CtrlError::Ctrl),
        }
    }
    Ok(out)
}

/// Borrow an owned outbound control value as the `nix` control message the
/// `sendmsg(2)` call takes.
fn send_cmsg(value: &SendCmsg) -> nix::sys::socket::ControlMessage<'_> {
    match value {
        SendCmsg::TClass(tc) => nix::sys::socket::ControlMessage::Ipv6TClass(tc),
        SendCmsg::HopLimit(hops) => nix::sys::socket::ControlMessage::Ipv6HopLimit(hops),
        SendCmsg::PktInfo(info) => nix::sys::socket::ControlMessage::Ipv6PacketInfo(info),
        SendCmsg::Tos(tos) => nix::sys::socket::ControlMessage::Ipv4Tos(tos),
        SendCmsg::Ttl(ttl) => nix::sys::socket::ControlMessage::Ipv4Ttl(ttl),
        SendCmsg::Ipv4PktInfo(info) => nix::sys::socket::ControlMessage::Ipv4PacketInfo(info),
    }
}

/// `{error, {invalid, {msg, Cause, #{Cause => Value}}}}` -- OTP's
/// `sendmsg_invalid` shape for an `addr` or `ctrl` message field.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sendmsg_field_invalid(cause: &str, value: Term) -> Term {
    err_invalid(Term::tuple(vec![
        atom("msg"),
        atom(cause),
        Term::map_from_pairs(vec![(atom(cause), value)]),
    ]))
}

/// One nonblocking `sendmsg(2)` on a connected stream's write half.
///
/// The stream path differs from the datagram one in the two ways the byte
/// stream forces: a short write is a partial send whose tail the caller
/// resends, and readiness is the shared stream write queue rather than the
/// descriptor's own writability, so a queued `send` and a queued `sendmsg`
/// cannot interleave on the same descriptor.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_sendmsg_stream(
    slot: &Arc<Slot>,
    sref: &Term,
    cmsg_values: &[SendCmsg],
    data: Vec<u8>,
    sendref: &Term,
    wr: Arc<Mutex<Option<ModernWriteHalf>>>,
    flags: i32,
) -> Result<NativeOutcome, Exception> {
    let returned = |term| Ok(NativeOutcome::Return(term));
    let Some(handle) = select_handle(sendref) else {
        return Err(Exception::badarg());
    };
    let owner = async_bif::owning_pid_attribution();
    let admission = match owner.clone() {
        Some(owner) => match admit_operation(&slot.write_queue, &slot.pending_send, &handle, owner)
        {
            QueueAdmission::Waiting(registration) => {
                arm_queued_send_ready(sref, registration, wr);
                return returned(Term::tuple(vec![atom("select"), atom("undefined")]));
            }
            QueueAdmission::SystemLimit => return returned(err_atom("system_limit")),
            QueueAdmission::Active(registration) => Some(registration),
        },
        None => None,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let cmsgs: Vec<nix::sys::socket::ControlMessage<'_>> =
        cmsg_values.iter().map(send_cmsg).collect();
    let written = {
        use std::io::IoSlice;
        use std::os::fd::AsFd;
        use std::os::unix::io::AsRawFd;
        let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(write) = write.as_ref() else {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            return returned(err_atom("enotconn"));
        };
        let iov = [IoSlice::new(&data)];
        sendmsg_to(
            write.as_fd().as_raw_fd(),
            &iov,
            &cmsgs,
            nix::sys::socket::MsgFlags::from_bits_retain(flags),
            None,
        )
    };
    match written {
        Ok(written) if written == data.len() => {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            returned(ok())
        }
        Ok(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            if let Some(registration) = admission {
                arm_queued_send_ready(sref, registration, Arc::clone(&wr));
            }
            returned(ok_tuple(Term::binary(data[written..].to_vec())))
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            if let Some(registration) = admission {
                arm_queued_send_ready(sref, registration, wr);
            }
            returned(Term::tuple(vec![atom("select"), atom("undefined")]))
        }
        Err(error) => {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            returned(io_err(&error))
        }
    }
}

/// One nonblocking datagram `sendmsg(2)` carrying the flattened payload, its
/// destination, and its encoded control messages. `sendmsg` is packet-
/// oriented, so a complete send returns `ok`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_sendmsg(
    sref: &Term,
    msg: &Term,
    flags: &Term,
    data: Vec<u8>,
    sendref: &Term,
    continuation: Term,
) -> Result<NativeOutcome, Exception> {
    let returned = |term| Ok(NativeOutcome::Return(term));
    let slot = match get_slot(sref) {
        Some(s) => s,
        None => return returned(err_atom("closed")),
    };
    let flags = match decode_msg_flags(flags) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return returned(error),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    if !matches!(msg.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return returned(err_invalid(Term::tuple(vec![atom("msg"), msg.clone()])));
    }
    // OTP's `addr` is optional; a connected socket may omit it.
    let dest = match map_get(msg, "addr") {
        Some(addr_term) => match parse_socket_endpoint(&addr_term) {
            // `sendmsg/5` runs `enc_msg` inside its `try` expression, so an
            // `enc_sockaddr/1` throw is caught and answered as the sockaddr
            // reason itself, before the message map is ever built. Only the
            // host's own refusal becomes `{invalid, {msg, addr, _}}`.
            Ok(endpoint) => match SendAddr::resolve(&endpoint) {
                Ok(address) => Some(address),
                Err(_) => return returned(sendmsg_field_invalid("addr", addr_term)),
            },
            Err(SockaddrParseError::Encode(error)) => return returned(error),
            Err(SockaddrParseError::Host(_)) => {
                return returned(sendmsg_field_invalid("addr", addr_term));
            }
            Err(SockaddrParseError::Raise(exception)) => return Err(exception),
        },
        None => None,
    };
    let ctrl_term = map_get(msg, "ctrl");
    let cmsg_values = match &ctrl_term {
        Some(ctrl) => match parse_send_ctrl(ctrl) {
            Ok(values) => values,
            Err(CtrlError::Protocol(level)) => {
                return returned(err_invalid(Term::tuple(vec![atom("protocol"), level])));
            }
            Err(CtrlError::Ctrl) => {
                return returned(sendmsg_field_invalid("ctrl", ctrl.clone()));
            }
        },
        None => Vec::new(),
    };
    let Some(_handle) = select_handle(sendref) else {
        return Err(Exception::badarg());
    };
    // A connected stream sends through its write half. `sendmsg(2)` on a stream
    // is a gather write that also carries ancillary data, so a short write is a
    // partial send with a byte tail, exactly as `send/4` reports.
    if let Some(wr) = {
        let state = slot.state.lock().expect("slot lock");
        match &*state {
            SockState::Stream(stream) => Some(stream.wr.clone()),
            _ => None,
        }
    } {
        return ps_sendmsg_stream(&slot, sref, &cmsg_values, data, sendref, wr, flags);
    }
    let udp = {
        let mut state = slot.state.lock().expect("slot lock");
        match &mut *state {
            SockState::Udp(socket) => Arc::clone(socket),
            SockState::Raw(socket) if slot.typ.is_message_oriented() => {
                // Promote a fresh datagram socket to the reactor, like
                // `ps_sendto`, so the first syscall is nonblocking.
                if let Err(error) = socket.set_nonblocking(true) {
                    return returned(io_err(&error));
                }
                let raw = std::mem::replace(&mut *state, SockState::Closed);
                let SockState::Raw(raw) = raw else {
                    unreachable!("checked Raw above")
                };
                let udp = match ModernDatagram::from_socket(slot.domain, raw) {
                    Ok(socket) => Arc::new(socket),
                    Err(error) => return returned(io_err(&error)),
                };
                *state = SockState::Udp(Arc::clone(&udp));
                udp
            }
            SockState::Closed => return returned(err_atom("closed")),
            _ => return returned(err_atom("einval")),
        }
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_send, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;

    let cmsgs: Vec<nix::sys::socket::ControlMessage<'_>> =
        cmsg_values.iter().map(send_cmsg).collect();
    let dest_storage = dest;
    let send_result = {
        use std::io::IoSlice;
        use std::os::fd::AsFd;
        use std::os::unix::io::AsRawFd;
        let iov = [IoSlice::new(&data)];
        sendmsg_to(
            udp.as_fd().as_raw_fd(),
            &iov,
            &cmsgs,
            nix::sys::socket::MsgFlags::from_bits_retain(flags),
            dest_storage.as_ref(),
        )
    };
    match send_result {
        Ok(written) if written == data.len() => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            returned(ok())
        }
        Ok(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            returned(ok_tuple(Term::binary(data[written..].to_vec())))
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            let _ = udp.try_write_io(|| Err::<(), _>(io::ErrorKind::WouldBlock.into()));
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            if let Some(owner) = owner
                && let Some(handle) = select_handle(sendref)
            {
                arm_sendto_ready(&slot, sref, &handle, owner, udp);
            }
            returned(Term::tuple(vec![atom("select"), continuation]))
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            returned(io_err(&error))
        }
    }
}

/// `prim_socket:sendmsg(SockRef, Msg, Flags, SendRef, IOV) ->`
///     `ok | {ok, Rest} | {select, Cont} | {error, _}`
///
/// The send-side counterpart to `recvmsg/5`. `Msg` is `#{addr => _, ctrl =>
/// _}` (the payload arrives separately as `IOV`); the `ctrl` list is encoded
/// into cmsg on the `sendmsg(2)` call so a datagram carries its IPv6 traffic
/// class, hop limit, or packet info outbound. DREAM intercepts the public
/// `prim_socket:sendmsg/5`, so it produces the fully validated result rather
/// than the raw NIF form that `prim_socket.erl` would post-process.
///
/// OTP: `prim_socket.erl` `sendmsg/5` -> `enc_msg` + `nif_sendmsg/5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendmsg", arity = 5, cost = 15)]
pub fn bif_ps_sendmsg_5(
    sref: Term,
    msg: Term,
    flags: Term,
    sendref: Term,
    iov: Term,
) -> Result<NativeOutcome, Exception> {
    if !matches!(flags.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(Exception::function_clause_no_interner());
    }
    let Some(data) = iodata_bytes(&iov) else {
        return Ok(NativeOutcome::Return(sendmsg_field_invalid("iov", iov)));
    };
    let encoded_flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => Term::from(flags as i64),
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    // DREAM hosts the encoder, so it retains the original `Msg` (to re-parse
    // addr/ctrl) and encoded flags in the continuation consumed by `/4`.
    let continuation = Term::tuple(vec![msg.clone(), msg.clone(), encoded_flags.clone()]);
    ps_sendmsg(&sref, &msg, &encoded_flags, data, &sendref, continuation)
}

/// Continue a `sendmsg` after its writability select message. The three-element
/// continuation mirrors `prim_socket.erl`'s `{Msg, EMsg, EFlags}`; DREAM stores
/// the original `Msg` because it hosts the encoder itself.
///
/// OTP: `prim_socket.erl` `sendmsg/4` -> `nif_sendmsg/5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendmsg", arity = 4, cost = 15)]
pub fn bif_ps_sendmsg_4(
    sref: Term,
    rest_data: Term,
    continuation: Term,
    sendref: Term,
) -> Result<NativeOutcome, Exception> {
    let (msg, flags) = match continuation.view() {
        ReprView::Tuple(parts) if parts.len() == 3 => (parts[0].clone(), parts[2].clone()),
        _ => return Err(Exception::function_clause_no_interner()),
    };
    let Some(data) = iodata_bytes(&rest_data) else {
        return Ok(NativeOutcome::Return(sendmsg_field_invalid(
            "iov", rest_data,
        )));
    };
    ps_sendmsg(&sref, &msg, &flags, data, &sendref, continuation)
}

// ---------------------------------------------------------------------------
// prim_socket:sendv/3 and sendmmsg/4  (vectored and multi-message sends)
// ---------------------------------------------------------------------------

/// A validated `erlang:iovec()`: the flattened payload plus the per-element
/// sizes needed to rebuild the unsent tail.
struct SendIov {
    data: Vec<u8>,
    sizes: Vec<usize>,
}

/// `error:{case_clause, {invalid, iov}}` -- what `socket:sendv/2,3` raises on
/// a malformed I/O vector.
///
/// `nif_sendv` answers the bare tuple `{invalid, iov}` and
/// `prim_socket:sendv_result/5` has no clause for it. Raising the same
/// exception is the compatible behaviour: returning `{invalid, iov}` as a
/// value instead would hand callers a term that appears in no spec, which
/// they would silently mishandle.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn invalid_iov() -> Exception {
    Exception::error(Term::tuple(vec![
        atom("case_clause"),
        Term::tuple(vec![atom("invalid"), atom("iov")]),
    ]))
}

/// Flatten an `erlang:iovec()` (a proper list of binaries).
///
/// The elements are gathered into one buffer rather than handed to `writev(2)`
/// as an iovec. On a stream socket the two are indistinguishable -- the kernel
/// keeps no element boundaries -- and on a message-oriented socket both produce
/// exactly one datagram from the concatenation. Flattening also sidesteps
/// `IOV_MAX`, which OTP has to paper over by re-sending the tail.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn send_iov(iov: &Term) -> Option<SendIov> {
    let elements = list_elements(iov)?;
    let mut data = Vec::new();
    let mut sizes = Vec::with_capacity(elements.len());
    for element in &elements {
        let ReprView::Binary(bytes) = element.view() else {
            return None;
        };
        sizes.push(bytes.len());
        data.extend_from_slice(bytes);
    }
    Some(SendIov { data, sizes })
}

/// Rebuild the unsent tail of an I/O vector, mirroring `prim_socket:rest_iov/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn rest_iov(written: usize, iov: &SendIov) -> Term {
    let mut remaining = written;
    let mut offset = 0usize;
    let mut tail = Vec::new();
    for size in &iov.sizes {
        if remaining >= *size {
            remaining -= *size;
            offset += *size;
            continue;
        }
        tail.push(Term::binary(
            iov.data[offset + remaining..offset + size].to_vec(),
        ));
        offset += size;
        remaining = 0;
    }
    term_list(tail)
}

/// `prim_socket:sendv(SockRef, IOV, SendRef) ->`
///     `ok | {select, undefined} | {select, RestIOV, undefined} | {error, _}`
///
/// The vectored counterpart to `send/4`. DREAM intercepts the public
/// `prim_socket:sendv/3`, so it returns the shape `sendv_result/5` would have
/// produced rather than the raw NIF form: the unsent tail is already an
/// I/O vector, and the continuation slot is `undefined` because `sendv` does
/// not use one.
///
/// OTP: `prim_socket.erl` `sendv/3` -> `nif_sendv/3` + `sendv_result/5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendv", arity = 3, cost = 15)]
pub fn bif_ps_sendv_3(sref: Term, iov: Term, sendref: Term) -> Result<NativeOutcome, Exception> {
    let returned = |term| Ok(NativeOutcome::Return(term));
    let slot = match get_slot(&sref) {
        Some(slot) => slot,
        None => return returned(err_atom("closed")),
    };
    let Some(vector) = send_iov(&iov) else {
        return Err(invalid_iov());
    };
    let wr = {
        let state = slot.state.lock().expect("slot lock");
        match &*state {
            SockState::Stream(stream) => stream.wr.clone(),
            SockState::Closed => return returned(err_atom("closed")),
            SockState::Udp(_) | SockState::Raw(_) if slot.typ.is_message_oriented() => {
                drop(state);
                let payload = Term::binary(vector.data);
                return ps_send_datagram(&slot, &sref, &payload, 0, &sendref);
            }
            _ => return returned(err_atom("enotconn")),
        }
    };
    let Some(handle) = select_handle(&sendref) else {
        return Err(Exception::badarg());
    };
    let owner = async_bif::owning_pid_attribution();
    let admission = match owner.clone() {
        Some(owner) => match admit_operation(&slot.write_queue, &slot.pending_send, &handle, owner)
        {
            QueueAdmission::Waiting(registration) => {
                arm_queued_send_ready(&sref, registration, wr);
                return returned(Term::tuple(vec![atom("select"), atom("undefined")]));
            }
            QueueAdmission::SystemLimit => return returned(err_atom("system_limit")),
            QueueAdmission::Active(registration) => Some(registration),
        },
        None => None,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    match try_write_now(&wr, &vector.data, 0) {
        WriteNow::Complete(written) => {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            returned(ok())
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            if let Some(registration) = admission {
                arm_queued_send_ready(&sref, registration, Arc::clone(&wr));
            }
            returned(Term::tuple(vec![
                atom("select"),
                rest_iov(written, &vector),
                atom("undefined"),
            ]))
        }
        WriteNow::WouldBlock => {
            if let Some(registration) = admission {
                arm_queued_send_ready(&sref, registration, wr);
            }
            returned(Term::tuple(vec![atom("select"), atom("undefined")]))
        }
        WriteNow::Error(error) => {
            complete_operation(&slot.write_queue, &slot.pending_send, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            returned(io_err(&error))
        }
    }
}

/// Encode one `sendmmsg` destination, reproducing the three distinct failures
/// `prim_socket:enc_sockaddr/1` and `nif_sendmmsg` raise between them.
///
/// A non-map address is `error:{invalid, {sockaddr, Addr}}` and a map with no
/// `family` key is `throw:{invalid, {sockaddr, family, Map}}`, both from
/// `enc_sockaddr`; a map that survives encoding but the host cannot use is
/// `error:{case_clause, {invalid, addr}}`, because `nif_sendmmsg` answers
/// `{invalid, addr}` and no caller has a clause for it. Matching an exception
/// OTP raises on malformed input is the compatible behaviour: the shadowed
/// Erlang code is what raises it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn encode_sendmmsg_addr(addr: &Term) -> Result<SendAddr, Exception> {
    if !matches!(addr.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return Err(Exception::error(Term::tuple(vec![
            atom("invalid"),
            Term::tuple(vec![atom("sockaddr"), addr.clone()]),
        ])));
    }
    if map_get(addr, "family").is_none() {
        return Err(Exception::throw(Term::tuple(vec![
            atom("invalid"),
            Term::tuple(vec![atom("sockaddr"), atom("family"), addr.clone()]),
        ])));
    }
    // `merge_sockaddr/2` throws too, and `sendmmsg/4`'s `catch` guards only the
    // flag encoding in its `try` expression, not the `of` body that encodes the
    // messages, so this reaches the caller as a throw as well.
    if let Some(reason) = sockaddr_key_error(addr) {
        return Err(Exception::throw(Term::tuple(vec![atom("invalid"), reason])));
    }
    match parse_socket_endpoint(addr)
        .ok()
        .as_ref()
        .map(SendAddr::resolve)
    {
        Some(Ok(address)) => Ok(address),
        _ => Err(Exception::error(Term::tuple(vec![
            atom("case_clause"),
            Term::tuple(vec![atom("invalid"), atom("addr")]),
        ]))),
    }
}

/// `prim_socket:sendmmsg(SockRef, Msgs, Flags, SendRef) ->`
///     `ok | select | {select_write, SentCount} | {error, _}`
///
/// One `sendmsg(2)` per message until the host stops accepting them, which is
/// what `sendmmsg(2)` reports: the count of *whole messages* it took. A run
/// that stops on `EAGAIN` or an error after `N` messages reports `N` and lets
/// `socket.erl` resend the tail; a run that stops on the very first message
/// reports `select` or that message's error.
///
/// OTP: `prim_socket.erl` `sendmmsg/4` -> `enc_msg` + `nif_sendmmsg/4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendmmsg", arity = 4, cost = 25)]
pub fn bif_ps_sendmmsg_4(
    sref: Term,
    msgs: Term,
    flags: Term,
    sendref: Term,
) -> Result<NativeOutcome, Exception> {
    let returned = |term| Ok(NativeOutcome::Return(term));
    let flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return returned(error),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let Some(messages) = list_elements(&msgs) else {
        return Err(Exception::badarg());
    };
    let slot = match get_slot(&sref) {
        Some(slot) => slot,
        None => return returned(err_atom("closed")),
    };
    // Every message is encoded before any is sent, exactly as `enc_msg` is
    // mapped over the whole list ahead of the NIF call: a malformed message
    // must not leave earlier ones already on the wire.
    let mut encoded = Vec::with_capacity(messages.len());
    for message in &messages {
        if !matches!(message.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
            return Err(Exception::error(Term::tuple(vec![
                atom("invalid"),
                Term::tuple(vec![atom("msg"), message.clone()]),
            ])));
        }
        let dest = match map_get(message, "addr") {
            Some(addr) => Some(encode_sendmmsg_addr(&addr)?),
            None => None,
        };
        let iov = map_get(message, "iov").unwrap_or_else(Term::nil);
        let Some(payload) = send_iov(&iov) else {
            return returned(sendmsg_field_invalid("iov", iov));
        };
        let ctrl = map_get(message, "ctrl");
        let cmsgs = match &ctrl {
            Some(ctrl) => match parse_send_ctrl(ctrl) {
                Ok(values) => values,
                Err(CtrlError::Protocol(level)) => {
                    return returned(err_invalid(Term::tuple(vec![atom("protocol"), level])));
                }
                Err(CtrlError::Ctrl) => {
                    return returned(sendmsg_field_invalid("ctrl", ctrl.clone()));
                }
            },
            None => Vec::new(),
        };
        encoded.push((dest, payload.data, cmsgs));
    }
    let udp = match datagram_descriptor(&slot) {
        Ok(udp) => udp,
        Err(error) => return returned(error),
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_send, owner.as_ref());

    let mut sent = 0usize;
    let mut blocked = false;
    let mut failure = None;
    for (dest, data, cmsg_values) in &encoded {
        let cmsgs: Vec<nix::sys::socket::ControlMessage<'_>> =
            cmsg_values.iter().map(send_cmsg).collect();
        let result = {
            use std::io::IoSlice;
            use std::os::fd::AsFd;
            use std::os::unix::io::AsRawFd;
            let iov = [IoSlice::new(data)];
            sendmsg_to(
                udp.as_fd().as_raw_fd(),
                &iov,
                &cmsgs,
                nix::sys::socket::MsgFlags::from_bits_retain(flags),
                dest.as_ref(),
            )
        };
        slot.counters
            .lock()
            .expect("socket counters poisoned")
            .write_tries += 1;
        match result {
            Ok(written) => {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .write_success(written);
                sent += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                blocked = true;
                break;
            }
            Err(error) => {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .write_fails += 1;
                failure = Some(error);
                break;
            }
        }
    }
    if sent == encoded.len() {
        return returned(ok());
    }
    if sent > 0 {
        // `sendmmsg(2)` reports only how many whole messages it took; why it
        // stopped surfaces on the caller's next attempt with the tail.
        if blocked {
            let _ = udp.try_write_io(|| Err::<(), _>(io::ErrorKind::WouldBlock.into()));
            if let Some(owner) = owner
                && let Some(handle) = select_handle(&sendref)
            {
                arm_sendto_ready(&slot, &sref, &handle, owner, udp);
            }
        }
        return returned(Term::tuple(vec![
            atom("select_write"),
            Term::from(sent as i64),
        ]));
    }
    if let Some(error) = failure {
        return returned(io_err(&error));
    }
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_waits += 1;
    let _ = udp.try_write_io(|| Err::<(), _>(io::ErrorKind::WouldBlock.into()));
    if let Some(owner) = owner
        && let Some(handle) = select_handle(&sendref)
    {
        arm_sendto_ready(&slot, &sref, &handle, owner, udp);
    }
    returned(atom("select"))
}

// ---------------------------------------------------------------------------
// prim_socket:recvfrom/4  (UDP, select protocol)
// ---------------------------------------------------------------------------

/// `prim_socket:recvfrom(SockRef, Length, Flags, RecvRef) ->
///      {ok, {Source, Bin}} | timeout | select | {error, _}`
///
/// This follows the Unix `esock` protocol: perform one non-blocking receive;
/// a `zero` handle reports `timeout`, while a reference handle arms a
/// non-consuming readability watcher and reports `select`. `socket.erl` owns
/// the deadline receive loop and converts those primitive results into the
/// public blocking, timeout, and nowait contracts.
///
/// OTP: `prim_socket.erl` `recvfrom/4` -> `nif_recvfrom/4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "recvfrom", arity = 4, cost = 20)]
pub fn bif_ps_recvfrom_4(
    sref: Term,
    length: Term,
    flags: Term,
    recvref: Term,
) -> Result<NativeOutcome, Exception> {
    let flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let udp = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Udp(u) => u.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
        }
    };
    let want = match length.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => slot.recv_buffer_size(),
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_recvfrom, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    // The first attempt is a raw recvmsg(2), like OTP's direct syscall path:
    // tokio's
    // `try_recv_from` consults its cached readiness and can report
    // `WouldBlock` without issuing the syscall while the datagram already
    // sits in the kernel buffer (the readiness edge races the reactor;
    // observed as a spurious {error,timeout} in the zero-deadline
    // differential, with strace showing no receive syscall issued at all). The
    // send side already makes its first attempt a direct syscall for the
    // same reason. The descriptor is non-blocking, so an empty buffer still
    // returns `WouldBlock` immediately; nix's receive API also keeps this path
    // in safe Rust, unlike socket2's uninitialized-buffer receive API.
    let direct = {
        use std::os::fd::AsFd;
        udp_recvmsg_once(slot.domain, udp.as_fd(), want.max(1), 1, flags).and_then(
            |(source, _ctrl, data, _returned_flags)| {
                source
                    .map(|source| (data, source))
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
            },
        )
    };
    match direct {
        Ok((data, src)) => {
            let n = data.len();
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(n);
            Ok(NativeOutcome::Return(ok_tuple(Term::tuple(vec![
                endpoint_term(&src),
                Term::binary(data),
            ]))))
        }
        Err(ref error) if error.kind() == io::ErrorKind::WouldBlock => {
            if let Some(handle) = select_handle(&recvref) {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                if let Some(owner) = owner {
                    arm_recvfrom_ready(&slot, &sref, &handle, owner, udp);
                }
                Ok(NativeOutcome::Return(atom("select")))
            } else {
                Ok(NativeOutcome::Return(atom("timeout")))
            }
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            Ok(NativeOutcome::Return(io_err(&error)))
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:recvmsg/5  (UDP, select protocol + ancillary control messages)
// ---------------------------------------------------------------------------

/// Convert a `nix` errno into a `std::io::Error` (companion to `udp.rs`'s
/// helper of the same purpose; kept local to avoid a cross-module export).
fn nix_io_error(error: nix::errno::Errno) -> io::Error {
    io::Error::from_raw_os_error(error as i32)
}

/// Map a numeric protocol level to OTP's `esock_encode_level` atom, falling
/// back to the integer for levels DREAM does not name.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn encode_cmsg_level(level: i32) -> Term {
    match level {
        libc::IPPROTO_IP => atom("ip"),
        libc::IPPROTO_IPV6 => atom("ipv6"),
        libc::IPPROTO_TCP => atom("tcp"),
        libc::IPPROTO_UDP => atom("udp"),
        libc::SOL_SOCKET => atom("socket"),
        other => Term::from(other as i64),
    }
}

/// One received control message in OTP's decoded `#{level, type, data,
/// value}` shape. `data` is the raw native-endian cmsg payload (always
/// present); `value` is the decoded form OTP produces for the types it knows
/// how to encode (`esock_encode_cmsg`), omitted otherwise.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct CtrlEntry {
    level: Term,
    typ: Term,
    data: Vec<u8>,
    value: Option<Term>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CtrlEntry {
    fn into_map(self) -> Term {
        let mut pairs = vec![
            (atom("level"), self.level),
            (atom("type"), self.typ),
            (atom("data"), Term::binary(self.data)),
        ];
        if let Some(value) = self.value {
            pairs.push((atom("value"), value));
        }
        Term::map_from_pairs(pairs)
    }
}

/// Read a native `c_int` from the front of a cmsg payload, mirroring OTP's
/// `esock_cmsg_encode_int` (`value = *(int *) data`).
fn read_c_int(data: &[u8]) -> Option<i32> {
    let width = size_of::<libc::c_int>();
    (data.len() >= width).then(|| {
        let mut buf = [0u8; 4];
        buf.copy_from_slice(&data[..width]);
        i32::from_ne_bytes(buf)
    })
}

/// Decode one `nix` control message into OTP's ctrl entry. Mirrors the IPv6
/// half of `esock_encode_cmsg`: integer-valued controls (tclass, hoplimit,
/// flowinfo) carry a signed-int `value`; `pktinfo` carries the `in6_pktinfo`
/// map. Types without an OTP encoder keep `data` only. IP-level ancillary is
/// out of scope for the modern host's supported receive options.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn cmsg_entry(control: nix::sys::socket::ControlMessageOwned) -> Option<CtrlEntry> {
    use nix::sys::socket::ControlMessageOwned as C;
    match control {
        C::Ipv6TClass(tc) => Some(CtrlEntry {
            level: atom("ipv6"),
            typ: atom("tclass"),
            data: (tc as libc::c_int).to_ne_bytes().to_vec(),
            value: Some(Term::from(tc as i64)),
        }),
        C::Ipv6HopLimit(hops) => Some(CtrlEntry {
            level: atom("ipv6"),
            typ: atom("hoplimit"),
            data: (hops as libc::c_int).to_ne_bytes().to_vec(),
            value: Some(Term::from(hops as i64)),
        }),
        C::Ipv6PacketInfo(info) => {
            let mut data = Vec::with_capacity(size_of::<libc::in6_pktinfo>());
            data.extend_from_slice(&info.ipi6_addr.s6_addr);
            data.extend_from_slice(&info.ipi6_ifindex.to_ne_bytes());
            let addr = Ipv6Addr::from(info.ipi6_addr.s6_addr);
            let value = Term::map_from_pairs(vec![
                (
                    atom("addr"),
                    Term::tuple(
                        addr.segments()
                            .iter()
                            .map(|w| Term::from(*w as i64))
                            .collect(),
                    ),
                ),
                (atom("ifindex"), Term::from(info.ipi6_ifindex as i64)),
            ]);
            Some(CtrlEntry {
                level: atom("ipv6"),
                typ: atom("pktinfo"),
                data,
                value: Some(value),
            })
        }
        // `flowinfo` is an integer control OTP decodes but `nix` surfaces as an
        // unknown cmsg; decode it here to keep the enabled option observable.
        C::Unknown(unknown)
            if unknown.cmsg_header.cmsg_level == libc::IPPROTO_IPV6
                && unknown.cmsg_header.cmsg_type == libc::IPV6_FLOWINFO =>
        {
            Some(CtrlEntry {
                level: atom("ipv6"),
                typ: atom("flowinfo"),
                value: read_c_int(&unknown.data_bytes).map(|v| Term::from(v as i64)),
                data: unknown.data_bytes,
            })
        }
        C::Unknown(unknown) => Some(CtrlEntry {
            level: encode_cmsg_level(unknown.cmsg_header.cmsg_level),
            typ: Term::from(unknown.cmsg_header.cmsg_type as i64),
            data: unknown.data_bytes,
            value: None,
        }),
        // IPv4 ancillary. `data` is the raw payload OTP reports, which is one
        // byte for `tos` and a native `int` for `ttl`; the decoded `value`
        // follows `esock_encode_cmsg`.
        C::Ipv4Tos(tos) => Some(CtrlEntry {
            level: atom("ip"),
            typ: atom("tos"),
            data: vec![tos],
            value: Some(socket_option_ip_tos_term(i32::from(tos))),
        }),
        C::Ipv4Ttl(ttl) => Some(CtrlEntry {
            level: atom("ip"),
            typ: atom("ttl"),
            data: (ttl as libc::c_int).to_ne_bytes().to_vec(),
            value: Some(Term::from(i64::from(ttl))),
        }),
        C::Ipv4PacketInfo(info) => {
            let mut data = Vec::with_capacity(size_of::<libc::in_pktinfo>());
            data.extend_from_slice(&info.ipi_ifindex.to_ne_bytes());
            data.extend_from_slice(&info.ipi_spec_dst.s_addr.to_ne_bytes());
            data.extend_from_slice(&info.ipi_addr.s_addr.to_ne_bytes());
            let value = Term::map_from_pairs(vec![
                (
                    atom("addr"),
                    ipv4_octets_term(Ipv4Addr::from(u32::from_be(info.ipi_addr.s_addr))),
                ),
                (atom("ifindex"), Term::from(i64::from(info.ipi_ifindex))),
                (
                    atom("spec_dst"),
                    ipv4_octets_term(Ipv4Addr::from(u32::from_be(info.ipi_spec_dst.s_addr))),
                ),
            ]);
            Some(CtrlEntry {
                level: atom("ip"),
                typ: atom("pktinfo"),
                data,
                value: Some(value),
            })
        }
        C::Ipv4OrigDstAddr(address) => {
            let mut data = Vec::with_capacity(size_of::<libc::sockaddr_in>());
            data.extend_from_slice(&address.sin_family.to_ne_bytes());
            data.extend_from_slice(&address.sin_port.to_ne_bytes());
            data.extend_from_slice(&address.sin_addr.s_addr.to_ne_bytes());
            data.extend_from_slice(&address.sin_zero);
            let endpoint = SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)),
                u16::from_be(address.sin_port),
            )));
            Some(CtrlEntry {
                level: atom("ip"),
                typ: atom("origdstaddr"),
                data,
                value: Some(endpoint_term(&endpoint)),
            })
        }
        // Other typed controls (the error queue) are not reachable through the
        // modern host's supported receive options.
        _ => None,
    }
}

/// An IPv4 address as OTP's `{A, B, C, D}` tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ipv4_octets_term(address: Ipv4Addr) -> Term {
    Term::tuple(
        address
            .octets()
            .iter()
            .map(|octet| Term::from(i64::from(*octet)))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// {ip, pktoptions}: ancillary data read back through getsockopt(2)
// ---------------------------------------------------------------------------

/// `CMSG_ALIGN`: round a control-message length up to the platform's
/// `size_t` alignment.
const fn cmsg_align(len: usize) -> usize {
    let step = size_of::<usize>();
    (len + step - 1) & !(step - 1)
}

/// Where a control message's data starts, relative to its header.
///
/// `CMSG_DATA` skips `CMSG_ALIGN(sizeof(struct cmsghdr))` bytes. Linux lays
/// the header out as `{ size_t cmsg_len; int cmsg_level; int cmsg_type; }`
/// (`include/linux/socket.h`), which is what the field offsets below read.
const CMSG_DATA_OFFSET: usize = cmsg_align(size_of::<libc::cmsghdr>());
const CMSG_LEVEL_OFFSET: usize = size_of::<usize>();
const CMSG_TYPE_OFFSET: usize = size_of::<usize>() + size_of::<libc::c_int>();

/// A protocol level as `getopt({ip, pktoptions})` reports it.
///
/// OTP: `esock_encode_level` names *only* `SOL_SOCKET` and returns the raw
/// number for every other level, so an IP-level control message here reports
/// `level => 0` rather than `level => ip`. `recvmsg/1,2,3,4,5` reports the
/// atom for the same message, because `prim_socket:decode_control_messages/1`
/// runs `dec_cmsgs/2` over that result and this one is returned unmapped.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn getopt_cmsg_level_term(level: libc::c_int) -> Term {
    if level == libc::SOL_SOCKET {
        atom("socket")
    } else {
        Term::from(i64::from(level))
    }
}

/// Decode `struct in_pktinfo` into OTP's `esock_cmsg_encode_in_pktinfo` map.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn in_pktinfo_term(data: &[u8]) -> Option<Term> {
    let ifindex = data.get(..4)?;
    let spec_dst = data.get(4..8)?;
    let addr = data.get(8..12)?;
    let octets =
        |bytes: &[u8]| -> Ipv4Addr { Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]) };
    Some(Term::map_from_pairs(vec![
        (atom("addr"), ipv4_octets_term(octets(addr))),
        // OTP reports the index through `MKUI`, so it is unsigned.
        (
            atom("ifindex"),
            Term::from(i64::from(u32::from_ne_bytes(ifindex.try_into().ok()?))),
        ),
        (atom("spec_dst"), ipv4_octets_term(octets(spec_dst))),
    ]))
}

/// Decode a `struct sockaddr_in` control payload into OTP's socket address
/// map, mirroring `esock_cmsg_encode_sockaddr`.
///
/// Only `AF_INET` is decoded: `IP_ORIGDSTADDR` is the one IP-level control
/// message carrying an address, and it always carries an IPv4 one.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_in_cmsg_term(data: &[u8]) -> Option<Term> {
    let family = u16::from_ne_bytes(data.get(..2)?.try_into().ok()?);
    if libc::c_int::from(family) != libc::AF_INET {
        return None;
    }
    let port = u16::from_be_bytes(data.get(2..4)?.try_into().ok()?);
    let address = data.get(4..8)?;
    let endpoint = SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::new(address[0], address[1], address[2], address[3]),
        port,
    )));
    Some(endpoint_term(&endpoint))
}

/// Name one control message and decode its value, mirroring OTP's
/// `esock_encode_cmsg` over the `cmsgLevelIP` table.
///
/// A type the table does not carry keeps its raw number and gets no `value`
/// key, which is `esock_encode_cmsg`'s own fallback: that is what
/// `IP_RECVOPTS`, `IP_RETOPTS`, and `IP_CHECKSUM` produce, none of which OTP
/// names either.
///
/// `IP_RECVERR` is deliberately absent. Its value is a `sock_extended_err`
/// with OTP's ICMP type and code names, and the error queue reaches a process
/// through `recvmsg(2)` with `MSG_ERRQUEUE`, never through
/// `getsockopt(IP_PKTOPTIONS)` -- measured on the pinned OTP against a socket
/// with `{ip, recverr}` set and a real ICMP port-unreachable pending, which
/// still reported only `pktinfo`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pktoptions_cmsg(level: libc::c_int, typ: libc::c_int, data: &[u8]) -> (Term, Option<Term>) {
    if level == libc::IPPROTO_IP {
        let tos = || {
            data.first()
                .map(|tos| socket_option_ip_tos_term(i32::from(*tos)))
        };
        match typ {
            libc::IP_TOS => return (atom("tos"), tos()),
            libc::IP_RECVTOS => return (atom("recvtos"), tos()),
            libc::IP_TTL => {
                return (
                    atom("ttl"),
                    read_c_int(data).map(|v| Term::from(i64::from(v))),
                );
            }
            // `esock_cmsg_encode_uchar`, not the `int` codec `ttl` uses.
            libc::IP_RECVTTL => {
                return (
                    atom("recvttl"),
                    data.first().map(|v| Term::from(i64::from(*v))),
                );
            }
            libc::IP_PKTINFO => return (atom("pktinfo"), in_pktinfo_term(data)),
            libc::IP_ORIGDSTADDR => return (atom("origdstaddr"), sockaddr_in_cmsg_term(data)),
            _ => {}
        }
    }
    (Term::from(i64::from(typ)), None)
}

/// Walk a raw ancillary-data buffer into `getopt({ip, pktoptions})`'s list of
/// control messages.
///
/// OTP reads the option into a zeroed `rcvctrlbuf`-sized binary and then walks
/// the *whole* buffer rather than the length `getsockopt(2)` reported. That
/// terminates on the zero fill past the answer: a header the kernel never
/// wrote has `cmsg_len == 0`, so OTP's data length underflows its `size_t`
/// and its own bounds check stops the walk. This reproduces that termination
/// with a checked subtraction, and additionally refuses a data range that
/// leaves the buffer -- OTP's third guard compares an offset against an
/// absolute address and so never fires, which is harmless for kernel-written
/// bytes and cannot be reproduced safely.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pktoptions_ctrl(buffer: &[u8]) -> Vec<Term> {
    let mut entries = Vec::new();
    let mut position = 0usize;
    while position + CMSG_DATA_OFFSET <= buffer.len() {
        let header = &buffer[position..position + CMSG_DATA_OFFSET];
        let length = usize::from_ne_bytes(
            header[..size_of::<usize>()]
                .try_into()
                .expect("cmsg length field"),
        );
        let level = read_c_int(&header[CMSG_LEVEL_OFFSET..]).expect("cmsg level field");
        let typ = read_c_int(&header[CMSG_TYPE_OFFSET..]).expect("cmsg type field");

        let data_start = position + CMSG_DATA_OFFSET;
        let Some(data_len) = position
            .checked_add(length)
            .and_then(|end| end.checked_sub(data_start))
        else {
            break;
        };
        let Some(data_end) = data_start.checked_add(data_len) else {
            break;
        };
        if data_end > buffer.len() {
            break;
        }

        let data = &buffer[data_start..data_end];
        let (typ, value) = pktoptions_cmsg(level, typ, data);
        entries.push(
            CtrlEntry {
                level: getopt_cmsg_level_term(level),
                typ,
                data: data.to_vec(),
                value,
            }
            .into_map(),
        );
        position = data_start + cmsg_align(data_len);
    }
    entries
}

/// Encode returned `recvmsg` message flags into OTP's `[msg_flag() |
/// integer()]` list. An empty flag set is `[]`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn encode_msg_flags(flags: nix::sys::socket::MsgFlags) -> Term {
    let mut remaining = flags.bits();
    if remaining == 0 {
        return Term::nil();
    }
    let mut out = Vec::new();
    for (bit, name) in [
        (libc::MSG_OOB, "oob"),
        (libc::MSG_EOR, "eor"),
        (libc::MSG_TRUNC, "trunc"),
        (libc::MSG_CTRUNC, "ctrunc"),
    ] {
        if bit != 0 && remaining & bit == bit {
            remaining &= !bit;
            out.push(atom(name));
        }
    }
    if remaining != 0 {
        out.push(Term::from(remaining as i64));
    }
    term_list(out)
}

/// Decode the inet `msg_name` a `recvmsg(2)` filled in.
fn recv_inet_source(address: &nix::sys::socket::SockaddrStorage) -> Option<SocketEndpoint> {
    if let Some(v4) = address.as_sockaddr_in() {
        return Some(SocketEndpoint::Inet(SocketAddr::from(v4.to_owned())));
    }
    let v6 = address.as_sockaddr_in6()?;
    Some(SocketEndpoint::Inet(SocketAddr::from(v6.to_owned())))
}

/// Decode the `AF_UNIX` `msg_name` a `recvmsg(2)` filled in.
///
/// The sender's bound address is a pathname, a Linux abstract name (reported
/// with the leading NUL that names it, as OTP does), or nothing at all for a
/// sender that never bound -- which OTP reports as the empty path.
fn recv_unix_source(address: &nix::sys::socket::UnixAddr) -> Option<SocketEndpoint> {
    if let Some(name) = address.as_abstract() {
        let mut path = Vec::with_capacity(name.len() + 1);
        path.push(0);
        path.extend_from_slice(name);
        return Some(SocketEndpoint::Local(path));
    }
    if let Some(path) = address.path() {
        use std::os::unix::ffi::OsStrExt;
        return Some(SocketEndpoint::Local(path.as_os_str().as_bytes().to_vec()));
    }
    Some(SocketEndpoint::Local(Vec::new()))
}

/// A completed `recvmsg(2)`: the optional source address (absent on a
/// connected socket), the decoded control messages, the datagram payload, and
/// the encoded message-flags list.
#[cfg(not(feature = "term-heap-kernel-migration"))]
type RecvMsgParts = (Option<SocketEndpoint>, Vec<CtrlEntry>, Vec<u8>, Term);

/// One non-blocking `recvmsg(2)` collecting the datagram, its source address,
/// its control messages, and the returned message flags.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_recvmsg_once(
    domain: SockDomain,
    fd: std::os::fd::BorrowedFd<'_>,
    bufsz: usize,
    ctrlsz: usize,
    flags: i32,
) -> io::Result<RecvMsgParts> {
    // The address type is chosen per family rather than always using `nix`'s
    // `SockaddrStorage`. `recvmsg` receives into a `MaybeUninit` address and
    // then calls `set_length`, and `SockaddrStorage::set_length` reaches the
    // `AF_UNIX` length field through `as_unix_addr_mut`, whose sanity check
    // reads the *uninitialised* length it is about to write. So an `AF_UNIX`
    // `msg_name` the kernel really did fill in decodes as absent; recovering it
    // needs the concrete `UnixAddr`. Recorded in `upstream-footguns.md`.
    match domain {
        SockDomain::Local => {
            udp_recvmsg_generic::<nix::sys::socket::UnixAddr>(fd, bufsz, ctrlsz, flags, |address| {
                recv_unix_source(address)
            })
        }
        SockDomain::Inet | SockDomain::Inet6 => udp_recvmsg_generic::<
            nix::sys::socket::SockaddrStorage,
        >(fd, bufsz, ctrlsz, flags, |address| {
            recv_inet_source(address)
        }),
    }
}

/// The family-independent body of [`udp_recvmsg_once`]: one non-blocking
/// `recvmsg(2)` whose `msg_name` is decoded by `source`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_recvmsg_generic<S: nix::sys::socket::SockaddrLike>(
    fd: std::os::fd::BorrowedFd<'_>,
    bufsz: usize,
    ctrlsz: usize,
    flags: i32,
    source: impl Fn(&S) -> Option<SocketEndpoint>,
) -> io::Result<RecvMsgParts> {
    use nix::sys::socket::{MsgFlags, recvmsg};
    use std::io::IoSliceMut;
    use std::os::fd::AsRawFd;

    let mut buffer = vec![0u8; bufsz];
    let mut cmsg_buffer = vec![0u8; ctrlsz];
    // Scope the iovec so the mutable borrow of `buffer` ends before the
    // `truncate` below; `message` borrows `iov`, so both are dropped here.
    let (peer, entries, flags, bytes) = {
        let mut iov = [IoSliceMut::new(&mut buffer)];
        let message = recvmsg::<S>(
            fd.as_raw_fd(),
            &mut iov,
            Some(&mut cmsg_buffer),
            MsgFlags::from_bits_retain(flags),
        )
        .map_err(nix_io_error)?;

        // OTP's `addr` is optional: a connected datagram socket omits the
        // source address. Present it only when the kernel filled `msg_name`.
        let peer = message.address.as_ref().and_then(&source);

        // A control buffer smaller than the ancillary data the kernel had is a
        // *truncated success* on OTP: `esock_encode_cmsgs` walks whatever
        // complete headers fit and the `ctrunc` flag reports the cut. `nix`
        // instead refuses to iterate at all once `MSG_CTRUNC` is set and
        // reports `ENOBUFS`, which would surface as `{error, enobufs}` -- an
        // error OTP never produces here.
        let mut entries = Vec::new();
        match message.cmsgs() {
            Ok(controls) => {
                for control in controls {
                    if let Some(entry) = cmsg_entry(control) {
                        entries.push(entry);
                    }
                }
            }
            Err(nix::errno::Errno::ENOBUFS) => {}
            Err(error) => return Err(nix_io_error(error)),
        }
        (
            peer,
            entries,
            encode_msg_flags(message.flags),
            message.bytes,
        )
    };
    buffer.truncate(bytes);
    Ok((peer, entries, buffer, flags))
}

/// Encode one completed `recvmsg(2)` into OTP's decoded `msg_recv()` map:
/// `#{iov, ctrl, flags}` plus `addr` when the kernel reported a source
/// (absent on a connected socket). Shared by `recvmsg/5` and `recvmmsg/6` so a
/// single received datagram encodes identically whether it arrives alone or as
/// one element of a `recvmmsg` result list.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_msg_map((peer, entries, data, flags): RecvMsgParts) -> Term {
    let ctrl = term_list(entries.into_iter().map(CtrlEntry::into_map));
    let mut pairs = vec![
        (atom("iov"), term_list([Term::binary(data)])),
        (atom("ctrl"), ctrl),
        (atom("flags"), flags),
    ];
    if let Some(peer) = peer {
        pairs.push((atom("addr"), endpoint_term(&peer)));
    }
    Term::map_from_pairs(pairs)
}

/// One nonblocking `recvmsg(2)` on a connected stream's read half.
///
/// A stream's `recvmsg` reports no source address -- the peer is fixed -- so
/// the message map carries `iov`, `ctrl`, and `flags` only, and a clean
/// end-of-stream is `{error, closed}` as it is for `recv/4`. Readiness uses the
/// shared stream read queue, so a queued `recv` and a queued `recvmsg` observe
/// the same one-current-plus-waiters discipline.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ps_recvmsg_stream(
    slot: &Arc<Slot>,
    sref: &Term,
    recvref: &Term,
    rd: Arc<tokio::sync::Mutex<ModernReadHalf>>,
    want: usize,
    ctrl_want: usize,
    flags: i32,
) -> Result<NativeOutcome, Exception> {
    let returned = |term| Ok(NativeOutcome::Return(term));
    let owner = async_bif::owning_pid_attribution();
    let handle = select_handle(recvref);
    let admission = match (owner.clone(), handle.as_ref()) {
        (Some(owner), Some(handle)) => {
            match admit_operation(&slot.read_queue, &slot.pending_recv, handle, owner) {
                QueueAdmission::Waiting(registration) => {
                    arm_queued_recv_ready(sref, registration, rd);
                    return returned(atom("select"));
                }
                QueueAdmission::SystemLimit => return returned(err_atom("system_limit")),
                QueueAdmission::Active(registration) => Some(registration),
            }
        }
        _ => None,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    let direct = {
        let Ok(read) = rd.try_lock() else {
            return returned(atom("select"));
        };
        use std::os::fd::AsFd;
        udp_recvmsg_generic::<nix::sys::socket::SockaddrStorage>(
            read.as_fd(),
            want.max(1),
            ctrl_want.max(1),
            flags,
            |_| None,
        )
    };
    match direct {
        Ok(parts) if parts.2.is_empty() => {
            // `recvmsg(2)` reporting zero bytes on a stream is the peer's FIN.
            complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            returned(err_atom("closed"))
        }
        Ok(parts) => {
            complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(parts.2.len());
            returned(ok_tuple(recv_msg_map(parts)))
        }
        Err(ref error) if error.kind() == io::ErrorKind::WouldBlock => {
            if let Some(registration) = admission {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                arm_queued_recv_ready(sref, registration, rd);
                returned(atom("select"))
            } else {
                returned(atom("timeout"))
            }
        }
        Err(error) => {
            complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            returned(io_err(&error))
        }
    }
}

/// `prim_socket:recvmsg(SockRef, BufSz, CtrlSz, Flags, RecvRef) ->
///      {ok, msg_recv()} | select | timeout | {error, _}`
///
/// DREAM intercepts the public `prim_socket:recvmsg/5`, so it returns the
/// fully decoded message map -- `#{iov, ctrl, addr, flags}` with each control
/// message already in OTP's `#{level, type, data, value}` shape -- rather than
/// the raw NIF form that `prim_socket.erl` would post-process. The select
/// protocol matches `recvfrom/4`: a zero handle reports `timeout`, a reference
/// handle arms a non-consuming readability watcher and reports `select`, and
/// `socket.erl` owns the deadline receive loop.
///
/// OTP: `prim_socket.erl` `recvmsg/5` -> `nif_recvmsg/5` +
/// `decode_control_messages/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "recvmsg", arity = 5, cost = 20)]
pub fn bif_ps_recvmsg_5(
    sref: Term,
    bufsz: Term,
    ctrlsz: Term,
    flags: Term,
    recvref: Term,
) -> Result<NativeOutcome, Exception> {
    let flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let stream_read = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Stream(stream) => Some(stream.rd.clone()),
            _ => None,
        }
    };
    let want = match bufsz.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => slot.recv_buffer_size(),
    };
    let ctrl_want = match ctrlsz.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => slot.recv_ctrl_buffer_size(),
    };
    if let Some(rd) = stream_read {
        return ps_recvmsg_stream(&slot, &sref, &recvref, rd, want, ctrl_want, flags);
    }
    let udp = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Udp(u) => u.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
        }
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_recvmsg, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;

    // Issue the recvmsg(2) directly on the socket fd, like `recvfrom/4`'s
    // direct receive: a real syscall bypasses Tokio's cached-readiness edge,
    // and the nonblocking status flag returns `WouldBlock` when empty. `nix`
    // borrows the fd for the call; it never closes it.
    let direct = {
        use std::os::fd::AsFd;
        udp_recvmsg_once(
            slot.domain,
            udp.as_fd(),
            want.max(1),
            ctrl_want.max(1),
            flags,
        )
    };
    match direct {
        Ok(parts) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(parts.2.len());
            Ok(NativeOutcome::Return(ok_tuple(recv_msg_map(parts))))
        }
        Err(ref error) if error.kind() == io::ErrorKind::WouldBlock => {
            if let Some(handle) = select_handle(&recvref) {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                if let Some(owner) = owner {
                    arm_recvmsg_ready(&slot, &sref, &handle, owner, udp);
                }
                Ok(NativeOutcome::Return(atom("select")))
            } else {
                Ok(NativeOutcome::Return(atom("timeout")))
            }
        }
        Err(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            Ok(NativeOutcome::Return(io_err(&error)))
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:recvmmsg/6  (UDP, receive multiple datagrams in one call)
// ---------------------------------------------------------------------------

/// `prim_socket:recvmmsg(SockRef, VLen, BufSz, CtrlSz, Flags, RecvRef) ->
///      {ok, [msg_recv()]} | select | timeout | {error, _}`
///
/// The multi-message completion of `recvmsg/5`: a single call collects up to
/// `VLen` datagrams and returns OTP's list of per-message maps, each already in
/// the fully decoded `#{iov, ctrl, addr, flags}` shape (DREAM intercepts the
/// public `prim_socket:recvmmsg/6`, so `prim_socket.erl`'s
/// `decode_control_messages/1` post-pass is bypassed -- the same as `recvmsg/5`).
///
/// The kernel's `recvmmsg(2)` with a NULL timeout drains whatever is ready (up
/// to `VLen`) in one atomic syscall; DREAM reproduces that observable behaviour
/// by draining the nonblocking socket with `udp_recvmsg_once` until it would
/// block or `VLen` is reached. Nothing else runs between reads (the scheduler
/// thread owns this BIF body), so no other reader can interleave -- the result
/// is identical to the single syscall. A mid-drain hard error after at least
/// one message mirrors `recvmmsg(2)`: the collected messages are returned and
/// the error surfaces on the next call.
///
/// The select protocol matches `recvmsg/5` and shares its `pending_recvmsg`
/// registration (per-message readability is the same datagram edge): with
/// nothing available a reference handle arms a non-consuming readability watcher
/// and reports `select`, a zero handle reports `timeout`, and `socket.erl` owns
/// the deadline receive loop.
///
/// OTP: `prim_socket.erl` `recvmmsg/6` -> `nif_recvmmsg/6` +
/// `decode_control_messages/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "recvmmsg", arity = 6, cost = 25)]
pub fn bif_ps_recvmmsg_6(
    sref: Term,
    vlen: Term,
    bufsz: Term,
    ctrlsz: Term,
    flags: Term,
    recvref: Term,
) -> Result<NativeOutcome, Exception> {
    let flags = match decode_msg_flags(&flags) {
        MsgFlagsDecode::Flags(flags) => flags,
        MsgFlagsDecode::Return(error) => return Ok(NativeOutcome::Return(error)),
        MsgFlagsDecode::Raise(error) => return Err(error),
    };
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let udp = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Udp(u) => u.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
        }
    };
    // `socket.erl` guards `VLen >= 1`; degrade a malformed count to one message
    // rather than raising, keeping the host resilient to unexpected callers.
    let vlen = match vlen.view() {
        ReprView::Int(n) if n >= 1 => n as usize,
        _ => 1,
    };
    let want = match bufsz.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => slot.recv_buffer_size(),
    };
    let ctrl_want = match ctrlsz.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => slot.recv_ctrl_buffer_size(),
    };
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_recvmsg, owner.as_ref());
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;

    // Drain the ready datagrams (up to `vlen`) with the same direct nonblocking
    // receive `recvmsg/5` uses; each `WouldBlock` marks the kernel buffer drained.
    let mut messages = Vec::new();
    while messages.len() < vlen {
        let direct = {
            use std::os::fd::AsFd;
            udp_recvmsg_once(
                slot.domain,
                udp.as_fd(),
                want.max(1),
                ctrl_want.max(1),
                flags,
            )
        };
        match direct {
            Ok(parts) => {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_success(parts.2.len());
                messages.push(recv_msg_map(parts));
            }
            Err(ref error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => {
                // A hard error with messages already collected defers to the next
                // call, exactly as `recvmmsg(2)` returns the received count and
                // reports the error later. Only a first-read error surfaces now.
                if messages.is_empty() {
                    slot.counters
                        .lock()
                        .expect("socket counters poisoned")
                        .read_fails += 1;
                    return Ok(NativeOutcome::Return(io_err(&error)));
                }
                break;
            }
        }
    }

    if messages.is_empty() {
        if let Some(handle) = select_handle(&recvref) {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_waits += 1;
            if let Some(owner) = owner {
                arm_recvmsg_ready(&slot, &sref, &handle, owner, udp);
            }
            return Ok(NativeOutcome::Return(atom("select")));
        }
        return Ok(NativeOutcome::Return(atom("timeout")));
    }

    Ok(NativeOutcome::Return(ok_tuple(term_list(messages))))
}

// ---------------------------------------------------------------------------
// prim_socket:close/1, finalize_close/1, shutdown/2
// ---------------------------------------------------------------------------

/// `prim_socket:close(SockRef) -> ok | {error, _}`
///
/// Drops the socket (closing the fd) and removes the table entry. Returns `ok`
/// so `socket.erl`'s `close` takes its synchronous `ok -> finalize_close` path
/// (no `socket_stop` callback wait).
///
/// OTP: `prim_socket.erl` `close/1` -> `nif_close/1`.
fn retire_socket_slot(registry: &PrimSocketRegistry, key: Option<RefKey>) -> bool {
    let mut notified = false;
    if let Some(key) = key
        && let Some(slot) = registry.remove(&key)
    {
        stop_all_select(&slot.pending_accept, &slot.registry.socket_ref, true);
        reset_operation_queue(&slot.accept_queue);
        stop_all_select(&slot.pending_connect, &slot.registry.socket_ref, true);
        stop_all_select(&slot.pending_recv, &slot.registry.socket_ref, true);
        reset_operation_queue(&slot.read_queue);
        stop_all_select(&slot.pending_recvfrom, &slot.registry.socket_ref, true);
        stop_all_select(&slot.pending_recvmsg, &slot.registry.socket_ref, true);
        stop_all_select(&slot.pending_send, &slot.registry.socket_ref, true);
        reset_operation_queue(&slot.write_queue);
        slot.active_sendfile
            .lock()
            .expect("active sendfile poisoned")
            .take();
        // Retain a closed-state snapshot so `socket:info/1` reports OTP's closed
        // map instead of `badarg`, until the owner exits (`close_owned_by`
        // reclaims it). Only retained when an owner exists, so every snapshot has
        // a reclaim path and cannot orphan-leak past its owner's death.
        if let Some(owner) = slot.owner() {
            let bound = slot.bound.load(Ordering::Acquire);
            let counters = slot
                .counters
                .lock()
                .expect("socket counters poisoned")
                .clone();
            registry.insert_closed(
                key,
                ClosedInfo {
                    domain: slot.domain,
                    typ: slot.typ,
                    protocol: slot.protocol,
                    use_registry: slot.registry.use_registry.load(Ordering::Acquire),
                    origin: slot.origin,
                    owner,
                    counters,
                    bound,
                },
            );
        }
        close_slot_state(&slot);
        if slot.registry.use_registry.swap(false, Ordering::AcqRel) {
            notify_socket_registry(
                &slot.registry.registry_inbox,
                "del",
                &slot.registry.socket_ref,
            );
            notified = true;
        }
    }
    notified
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "close", arity = 1, cost = 5)]
pub fn bif_ps_close_1(sref: Term) -> Result<NativeOutcome, Exception> {
    let registry =
        current_prim_socket_registry().ok_or_else(Exception::system_limit_no_interner)?;
    let notified = retire_socket_slot(&registry, ref_key_in(&registry, &sref));
    if notified && async_bif::owning_pid_attribution().is_some() {
        // A following cancel-monitor or enumeration request must enter the
        // registry mailbox after the delete, just as it does after OTP's NIF
        // sends the delete synchronously from `close`.
        trap_io(
            async { SocketTrapReply::Ok },
            #[cfg(feature = "term-heap-kernel-migration")]
            socket_trap_reply_to_term,
            #[cfg(feature = "term-heap-kernel-migration")]
            build_socket_trap_reply,
        )
    } else {
        Ok(NativeOutcome::Return(ok()))
    }
}

/// `prim_socket:finalize_close(SockRef) -> ok`
///
/// OTP: `prim_socket.erl` `finalize_close/1` -> `nif_finalize_close/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "finalize_close", arity = 1, cost = 2)]
pub fn bif_ps_finalize_close_1(_sref: Term) -> Result<Term, Exception> {
    Ok(ok())
}

/// `prim_socket:shutdown(SockRef, How) -> ok | {error, _}`
///
/// Applies the requested half-close directly to the live descriptor. This is
/// a non-waiting host syscall, so it returns synchronously without parking the
/// process or contending with an in-flight send or receive.
///
/// OTP: `prim_socket.erl` `shutdown/2` -> `nif_shutdown/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "shutdown", arity = 2, cost = 5)]
pub fn bif_ps_shutdown_2(sref: Term, how: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let host_how = match atom_name(&how) {
        Some("read") => std::net::Shutdown::Read,
        Some("write") => std::net::Shutdown::Write,
        Some("read_write") => std::net::Shutdown::Both,
        _ => {
            return Err(Exception::error(Term::tuple(vec![
                atom("invalid"),
                Term::tuple(vec![atom("how"), how]),
            ])));
        }
    };
    let state = slot.state.lock().expect("slot lock");
    if matches!(&*state, SockState::Closed) {
        return Ok(err_atom("closed"));
    }
    Ok(
        match with_host_socket(&state, |socket| socket.shutdown(host_how)) {
            Ok(()) => ok(),
            Err(e) => io_err(&e),
        },
    )
}

/// OTP's private shutdown leaf applies a directional half-close to the live
/// descriptor. The public `socket:shutdown/2` and TLS transport wrapper both
/// reach this NIF through the loaded `prim_socket.erl` module.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_shutdown",
    arity = 2,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_shutdown_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    // A bare reference is not an esock resource. A closed socket retains its
    // identity snapshot, so it remains valid even though no live slot exists.
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let how = match selected_socket_atom_arg(args, 1) {
        Ok(Some(atom)) if atom.as_str() == "read" => std::net::Shutdown::Read,
        Ok(Some(atom)) if atom.as_str() == "write" => std::net::Shutdown::Write,
        Ok(Some(atom)) if atom.as_str() == "read_write" => std::net::Shutdown::Both,
        Ok(_) => {
            return match args.with_term_ref(1, |value| call.raise_socket_invalid_how(value)) {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(failure)) => {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                }
                Err(BifArgAccessRejection::Projection(
                    RegionSetTermProjectionRejection::Allocation,
                )) => selected_socket_raise(call, ExceptionSpec::SystemLimit),
                Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
        }
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    let result = {
        let state = slot.state.lock().expect("slot lock");
        match &*state {
            SockState::Closed => None,
            // `shutdown(2)` on an in-progress connection reports the host's
            // actual errno; it does not wait for connect completion.
            SockState::Connecting(stream) => Some(socket2::SockRef::from(stream).shutdown(how)),
            _ => Some(with_host_socket(&state, |socket| socket.shutdown(how))),
        }
    };
    match result {
        None => selected_open_result(call, args, "error", "closed"),
        Some(Ok(())) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Some(Err(error)) => selected_open_result(call, args, "error", io_reason(&error)),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:sockname/1, peername/1
// ---------------------------------------------------------------------------

fn local_addr_of(slot: &Slot) -> Option<SocketEndpoint> {
    let st = slot.state.lock().expect("slot lock");
    match &*st {
        SockState::Listener(listener) => socket2::SockRef::from(listener.as_ref())
            .local_addr()
            .ok()
            .as_ref()
            .and_then(endpoint_from_sockaddr),
        SockState::Stream(s) => Some(s.local.clone()),
        SockState::Udp(socket) => socket.local_endpoint(),
        SockState::Raw(sock) => sock
            .local_addr()
            .ok()
            .as_ref()
            .and_then(endpoint_from_sockaddr),
        _ => None,
    }
}

/// `prim_socket:sockname(SockRef) -> {ok, SockAddr} | {error, _}`
///
/// OTP: `prim_socket.erl` `sockname/1` -> `nif_sockname/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sockname", arity = 1, cost = 3)]
pub fn bif_ps_sockname_1(sref: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    match local_addr_of(&slot) {
        Some(sa) => Ok(ok_tuple(endpoint_term(&sa))),
        None => Ok(err_atom("einval")),
    }
}

/// `prim_socket:peername(SockRef) -> {ok, SockAddr} | {error, _}`
///
/// OTP: `prim_socket.erl` `peername/1` -> `nif_peername/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "peername", arity = 1, cost = 3)]
pub fn bif_ps_peername_1(sref: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let st = slot.state.lock().expect("slot lock");
    match &*st {
        SockState::Stream(s) => Ok(ok_tuple(endpoint_term(&s.peer))),
        SockState::Closed => Ok(err_atom("closed")),
        // A datagram descriptor has a peer only once `connect(2)` recorded one,
        // and the host is the authority on whether it did: `getpeername(2)`
        // answers `ENOTCONN` until then, which is what OTP reports.
        SockState::Udp(socket) => match socket2::SockRef::from(socket.as_ref()).peer_addr() {
            Ok(address) => match endpoint_from_sockaddr(&address) {
                Some(endpoint) => Ok(ok_tuple(endpoint_term(&endpoint))),
                None => Ok(err_atom("einval")),
            },
            Err(error) => Ok(io_err(&error)),
        },
        _ => Ok(err_atom("enotconn")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket capability queries
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn term_list(terms: impl IntoIterator<Item = Term>) -> Term {
    let mut terms: Vec<Term> = terms.into_iter().collect();
    terms
        .drain(..)
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// Protocols the modern socket host can actually open a descriptor for.
fn supported_protocols() -> &'static [&'static str] {
    if host_supports_sctp() {
        &["ip", "sctp", "tcp", "udp"]
    } else {
        &["ip", "tcp", "udp"]
    }
}

/// The result category is detached scalar metadata; the builder creates every
/// capability tuple under the exact selected destination owner.
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedCapabilityQuery {
    Features { sctp: bool },
    Protocols(&'static [&'static str]),
    Options,
    OptionsLevel(Atom),
    MsgFlags,
    IoctlRequests,
    IoctlFlags,
    Empty,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedCapabilityName {
    Atom(&'static str),
    Option(&'static str, &'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_capability_cons<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    name: SelectedCapabilityName,
    supported: bool,
    tail: NativeBuilt<'build>,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let name = match name {
        SelectedCapabilityName::Atom(name) => builder.atom(Atom::known(name))?,
        SelectedCapabilityName::Option(level, option) => {
            let level = builder.atom(Atom::known(level))?;
            let option = builder.atom(Atom::known(option))?;
            builder.tuple(&[level, option])?
        }
    };
    let supported = builder.atom(Atom::known(if supported { "true" } else { "false" }))?;
    let pair = builder.tuple(&[name, supported])?;
    builder.cons(pair, tail)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_capability_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    query: SelectedCapabilityQuery,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        match query {
            SelectedCapabilityQuery::Features { sctp } => {
                for (name, supported) in [
                    ("sctp", sctp),
                    ("ipv6", true),
                    ("local", true),
                    ("netns", false),
                    ("sendfile", true),
                ]
                .into_iter()
                .rev()
                {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        supported,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::Protocols(names) => {
                for name in names.iter().rev().copied() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        true,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::Options => {
                for (level, _) in OPTION_LEVELS.iter().rev() {
                    for name in supported_option_names(level).into_iter().rev() {
                        list = selected_capability_cons(
                            builder,
                            SelectedCapabilityName::Option(level, name),
                            true,
                            list,
                        )?;
                    }
                }
            }
            SelectedCapabilityQuery::OptionsLevel(level) => {
                if let Some((level, _)) = OPTION_LEVELS
                    .iter()
                    .find(|(candidate, _)| *candidate == level.as_str())
                {
                    for name in supported_option_names(level).into_iter().rev() {
                        list = selected_capability_cons(
                            builder,
                            SelectedCapabilityName::Atom(name),
                            true,
                            list,
                        )?;
                    }
                }
            }
            SelectedCapabilityQuery::MsgFlags => {
                for (name, value) in MSG_FLAG_TABLE.iter().rev() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        *value != 0,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::IoctlRequests => {
                for (name, _, _) in socket_ioctl::IOCTL_REQUESTS.iter().rev() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        true,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::IoctlFlags => {
                for (name, bit) in socket_ioctl::IOCTL_FLAGS.iter().rev() {
                    list = selected_capability_cons(
                        builder,
                        SelectedCapabilityName::Atom(name),
                        *bit != 0,
                        list,
                    )?;
                }
            }
            SelectedCapabilityQuery::Empty => {}
        }
        builder.select(list)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// The raw `nif_supports/1` answers are consumed by `prim_socket:init/0`
/// before the boot script. Unlike public `supports/1`, these values contain
/// the host numbers that `prim_socket.erl` stores in `persistent_term`.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_nif_support_pair<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    name: &'static str,
    number: i64,
    tail: NativeBuilt<'build>,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let name = builder.atom(Atom::known(name))?;
    let number = builder.signed_integer(number)?;
    let pair = builder.tuple(&[name, number])?;
    builder.cons(pair, tail)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_nif_option_number(level: &str, name: &str) -> Option<i32> {
    if let Some(option) = find_plain_option(level, name) {
        return Some(option.sys_opt);
    }
    // These are the structured options hosted outside PLAIN_*_OPTIONS.
    // The numbers are the same kernel options used by their set/get arms.
    #[cfg(target_os = "linux")]
    {
        match (level, name) {
            ("socket", "domain") => Some(libc::SO_DOMAIN),
            ("socket", "linger") => Some(libc::SO_LINGER),
            ("socket", "protocol") => Some(libc::SO_PROTOCOL),
            ("socket", "type") => Some(libc::SO_TYPE),
            ("ip", "add_membership") => Some(libc::IP_ADD_MEMBERSHIP),
            ("ip", "add_source_membership") => Some(libc::IP_ADD_SOURCE_MEMBERSHIP),
            ("ip", "block_source") => Some(libc::IP_BLOCK_SOURCE),
            ("ip", "drop_membership") => Some(libc::IP_DROP_MEMBERSHIP),
            ("ip", "drop_source_membership") => Some(libc::IP_DROP_SOURCE_MEMBERSHIP),
            ("ip", "msfilter") => Some(libc::IP_MSFILTER),
            ("ip", "mtu_discover") => Some(libc::IP_MTU_DISCOVER),
            ("ip", "multicast_if") => Some(libc::IP_MULTICAST_IF),
            ("ip", "pktoptions") => Some(libc::IP_PKTOPTIONS),
            ("ip", "tos") => Some(libc::IP_TOS),
            ("ip", "unblock_source") => Some(libc::IP_UNBLOCK_SOURCE),
            ("ipv6", "add_membership") => Some(libc::IPV6_ADD_MEMBERSHIP),
            ("ipv6", "addrform") => Some(libc::IPV6_ADDRFORM),
            ("ipv6", "drop_membership") => Some(libc::IPV6_DROP_MEMBERSHIP),
            ("ipv6", "mtu_discover") => Some(libc::IPV6_MTU_DISCOVER),
            ("ipv6", "multicast_hops") => Some(libc::IPV6_MULTICAST_HOPS),
            ("ipv6", "unicast_hops") => Some(libc::IPV6_UNICAST_HOPS),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// `prim_socket:init/0` calls this private NIF for each of its five tables.
/// This is a live boot producer: the returned lists are folded by OTP's
/// `protocols_table`, `options_table`, and `merge_values` without a second
/// DREAM-owned copy of the tables.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_supports", arity = 1, cost = 3)]
pub fn bif_ps_nif_supports_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let key = key.as_ref().map(Atom::as_str);
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        match key {
            Some("ioctl_requests") => {
                for (name, code, _) in socket_ioctl::IOCTL_REQUESTS.iter().rev() {
                    list = selected_nif_support_pair(builder, name, *code as i64, list)?;
                }
            }
            Some("ioctl_flags") => {
                for (name, bit) in socket_ioctl::IOCTL_FLAGS.iter().rev() {
                    list = selected_nif_support_pair(builder, name, i64::from(*bit), list)?;
                }
            }
            Some("msg_flags") => {
                for (name, bit) in MSG_FLAG_TABLE.iter().rev() {
                    list = selected_nif_support_pair(builder, name, i64::from(*bit), list)?;
                }
            }
            Some("protocols") => {
                let protocols = [
                    ("ip", libc::IPPROTO_IP),
                    ("ipv6", libc::IPPROTO_IPV6),
                    ("tcp", libc::IPPROTO_TCP),
                    ("udp", libc::IPPROTO_UDP),
                    ("sctp", IPPROTO_SCTP),
                ];
                for (name, number) in protocols.into_iter().rev() {
                    if name == "sctp" && !host_supports_sctp() {
                        continue;
                    }
                    let name = builder.atom(Atom::known(name))?;
                    let nil = builder.nil()?;
                    let names = builder.cons(name, nil)?;
                    let number = builder.signed_integer(i64::from(number))?;
                    let pair = builder.tuple(&[names, number])?;
                    list = builder.cons(pair, list)?;
                }
            }
            Some("options") => {
                for (level, _) in OPTION_LEVELS.iter().rev() {
                    let mut options = builder.nil()?;
                    for name in supported_option_names(level).into_iter().rev() {
                        let name_word = builder.atom(Atom::known(name))?;
                        let option = if let Some(number) = selected_nif_option_number(level, name) {
                            let number = builder.signed_integer(i64::from(number))?;
                            builder.tuple(&[name_word, number])?
                        } else {
                            name_word
                        };
                        options = builder.cons(option, options)?;
                    }
                    let level_number = match *level {
                        "socket" => libc::SOL_SOCKET,
                        "ip" => libc::IPPROTO_IP,
                        "ipv6" => libc::IPPROTO_IPV6,
                        "tcp" => libc::IPPROTO_TCP,
                        "udp" => libc::IPPROTO_UDP,
                        _ => unreachable!("only hosted option levels are iterated"),
                    };
                    let level = builder.atom(Atom::known(level))?;
                    let number = builder.signed_integer(i64::from(level_number))?;
                    let entry = builder.tuple(&[level, number, options])?;
                    list = builder.cons(entry, list)?;
                }
            }
            _ => {}
        }
        builder.select(list)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_install_failure(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected prim_socket capability BIF installs at most one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_open_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: &'static str,
    reason: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let kind = builder.atom(Atom::known(kind))?;
        let reason = builder.atom(Atom::known(reason))?;
        let result = builder.tuple(&[kind, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_integer_range<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    argument: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[argument], |builder| {
        let invalid = builder.atom(Atom::known("invalid"))?;
        let range = builder.atom(Atom::known("integer_range"))?;
        let value = builder.argument(0)?;
        let reason = builder.tuple(&[range, value])?;
        let result = builder.tuple(&[invalid, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_open_use_registry(args: BifArgs<'_>, default: bool) -> Result<bool, ExceptionSpec> {
    let option = args.with_term_ref(3, |value| {
        if !matches!(value.class()?, dreamvm_term::LexicalTermClass::Map { .. }) {
            return Ok(None);
        }
        value
            .atom_map_scalar(&Atom::known("use_registry"), usize::MAX)
            .map(Some)
    });
    match option {
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Ok(Some(Some((Some(atom), _))))) => match atom.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Ok(default),
        },
        Ok(Ok(Some(_))) => Ok(default),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// OTP's private open leaf prepares a descriptor, then publishes its ref
/// registry entry only after the destination result has installed. A rejected
/// build drops the unregistered descriptor and cannot leak a live socket.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_open",
    arity = 4,
    cost = 30,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_open_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let protocol = match args.with_term_ref(2, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => {
            i32::try_from(value).map_err(|_| ())
        }
        Ok(Ok(TermIntegerSignMagnitude::Negative(value))) => i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok())
            .ok_or(()),
        Ok(Ok(
            TermIntegerSignMagnitude::PositiveOverflow | TermIntegerSignMagnitude::NegativeOverflow,
        )) => {
            return selected_socket_integer_range(call, args, 2);
        }
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let protocol = match protocol {
        Ok(value) => value,
        Err(_) => return selected_socket_integer_range(call, args, 2),
    };
    let use_registry = match selected_open_use_registry(
        args,
        registry.default_use_registry.load(Ordering::Acquire),
    ) {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let domain = match selected_socket_atom_arg(args, 0) {
        Ok(Some(value)) => match value.as_str() {
            "inet" => SockDomain::Inet,
            "inet6" => SockDomain::Inet6,
            "local" => SockDomain::Local,
            _ => return selected_open_result(call, args, "invalid", "domain"),
        },
        Ok(None) => return selected_open_result(call, args, "invalid", "domain"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let typ = match selected_socket_atom_arg(args, 1) {
        Ok(Some(value)) => match value.as_str() {
            "stream" => SockType::Stream,
            "dgram" => SockType::Dgram,
            "seqpacket" => SockType::SeqPacket,
            "raw" => SockType::Raw,
            _ => return selected_open_result(call, args, "invalid", "type"),
        },
        Ok(None) => return selected_open_result(call, args, "invalid", "type"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let s2_type = match typ {
        SockType::Stream => socket2::Type::STREAM,
        SockType::Dgram => socket2::Type::DGRAM,
        SockType::SeqPacket => socket2::Type::SEQPACKET,
        SockType::Raw => socket2::Type::RAW,
    };
    let s2_protocol = (protocol != 0).then(|| socket2::Protocol::from(protocol));
    #[cfg(test)]
    HOST_SOCKET_OPEN_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
    let socket = match socket2::Socket::new(s2_domain(domain), s2_type, s2_protocol) {
        Ok(socket) => socket,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    let owner = async_bif::owning_pid_attribution()
        .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let inbox = native_message_inbox::current_or_fallback();
    let effective_protocol = if protocol == 0 {
        match (domain, typ) {
            (SockDomain::Local, _) | (_, SockType::Raw) => libc::IPPROTO_IP,
            (_, SockType::Stream) => libc::IPPROTO_TCP,
            (_, SockType::Dgram) => libc::IPPROTO_UDP,
            (_, SockType::SeqPacket) => IPPROTO_SCTP,
        }
    } else {
        protocol
    };
    let slot = Arc::new(Slot::new(
        SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
        domain,
        typ,
        effective_protocol,
        owner,
        SockState::Raw(socket),
    ));
    let returned = reference.clone();
    let outcome = match call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let reference = builder.reference(returned)?;
        let result = builder.tuple(&[ok, reference])?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        registry.insert(words, slot);
        if use_registry {
            notify_socket_registry(&inbox, "add", &reference);
        }
    }
    outcome
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_key(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<RefKey, ExceptionSpec> {
    let key = args.with_term_ref(0, |value| {
        value.with_ordinary_ref(|reference| {
            reference.local_parts(&registry.identity_domain)?;
            let ids = reference.ids();
            (ids.len() >= 3).then(|| [ids[0], ids[1], ids[2]])
        })
    });
    match key {
        Ok(Ok(Some(Some(key)))) => Ok(key),
        Ok(Ok(Some(None) | None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// Close the selected descriptor only after installing its return terminal.
/// Cancellation before that point leaves the live registry and fd intact.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_close",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        retire_socket_slot(&registry, Some(key));
    }
    outcome
}

/// The synchronous selected close path has already retired the descriptor.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_finalize_close",
    arity = 1,
    cost = 2,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_finalize_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_listen_host(slot: &Slot, backlog: i32) -> Result<(), &'static str> {
    let mut state = slot.state.lock().expect("slot lock");
    if slot.typ.is_message_oriented() {
        let result = match &mut *state {
            SockState::Closed => return Err("closed"),
            SockState::Udp(socket) => socket2::SockRef::from(socket.as_ref()).listen(backlog),
            SockState::Raw(socket) => {
                if let Err(error) = socket
                    .listen(backlog)
                    .and_then(|()| socket.set_nonblocking(true))
                {
                    return Err(io_reason(&error));
                }
                let owned = std::mem::replace(&mut *state, SockState::Closed);
                let SockState::Raw(owned) = owned else {
                    unreachable!("selected listen inspected a raw descriptor")
                };
                match ModernDatagram::from_socket(slot.domain, owned) {
                    Ok(socket) => {
                        *state = SockState::Udp(Arc::new(socket));
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            _ => return Err("einval"),
        };
        result.map_err(|error| io_reason(&error))?;
        slot.listening.store(true, Ordering::Release);
        return Ok(());
    }
    match &mut *state {
        SockState::Closed => Err("closed"),
        SockState::Raw(socket) => {
            socket
                .listen(backlog)
                .and_then(|()| socket.set_nonblocking(true))
                .map_err(|error| io_reason(&error))?;
            let owned = std::mem::replace(&mut *state, SockState::Closed);
            let SockState::Raw(socket) = owned else {
                unreachable!("selected listen inspected a raw descriptor")
            };
            let listener = match slot.domain {
                SockDomain::Inet | SockDomain::Inet6 => {
                    let listener: std::net::TcpListener = socket.into();
                    TcpListener::from_std(listener).map(ModernListener::Tcp)
                }
                SockDomain::Local => {
                    let listener: std::os::unix::net::UnixListener = socket.into();
                    UnixListener::from_std(listener).map(ModernListener::Unix)
                }
            };
            match listener {
                Ok(listener) => {
                    *state = SockState::Listener(Arc::new(listener));
                    slot.listening.store(true, Ordering::Release);
                    Ok(())
                }
                Err(error) => Err(io_reason(&error)),
            }
        }
        _ => Err("einval"),
    }
}

/// OTP's private listen leaf accepts the signed C `int` backlog and reports
/// integer-range failures using the original argument value.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_listen",
    arity = 2,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_listen_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let backlog = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => i32::try_from(value).ok(),
        Ok(Ok(TermIntegerSignMagnitude::Negative(value))) => i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok()),
        Ok(Ok(
            TermIntegerSignMagnitude::PositiveOverflow | TermIntegerSignMagnitude::NegativeOverflow,
        )) => None,
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(backlog) = backlog else {
        return selected_socket_integer_range(call, args, 1);
    };
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry
            .closed
            .lock()
            .expect("closed socket map poisoned")
            .contains_key(&key)
        {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    match selected_listen_host(&slot, backlog) {
        Ok(()) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Err(reason) => selected_open_result(call, args, "error", reason),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_select_handle_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<dreamvm_term::Ref>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.with_ordinary_ref(Clone::clone)) {
        Ok(Ok(handle)) => Ok(handle),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// A hard accept error ends the current request and aborts every queued
/// follower with the same host reason. OTP drains the acceptor queue here;
/// promoting another waiter would leave it parked on a failed listener state.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_abort_accept_queue(slot: &Slot, reason: &'static str) {
    let (current, waiting, stale) = {
        let mut queue = slot.accept_queue.lock().expect("accept queue poisoned");
        let mut pending = slot.pending_accept.lock().expect("pending accept poisoned");
        let current = queue.current.take().and_then(|key| pending.remove(&key));
        let waiting = queue
            .waiting
            .drain(..)
            .filter_map(|key| pending.remove(&key))
            .collect::<Vec<_>>();
        let stale = pending
            .drain()
            .map(|(_, registration)| registration)
            .collect::<Vec<_>>();
        (current, waiting, stale)
    };
    let reason = Atom::from_utf8(reason.as_bytes()).expect("host errno name is a valid atom");
    if let Some(registration) = current {
        cancel_select_registration(&registration);
    }
    for registration in waiting {
        cancel_select_registration(&registration);
        publish_select_notification(
            &registration,
            slot.registry.socket_ref.clone(),
            SelectNotification::Abort(reason.clone()),
        );
    }
    for registration in stale {
        cancel_select_registration(&registration);
    }
}

/// OTP permits one queued accept request per process. The active process may
/// retry with a new handle, but a second queued request raises invalid state.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_accept_owner_already_waiting(slot: &Slot, owner: &Pid) -> bool {
    let queue = slot.accept_queue.lock().expect("accept queue poisoned");
    let pending = slot.pending_accept.lock().expect("pending accept poisoned");
    queue.current.is_some_and(|current| {
        pending
            .get(&current)
            .is_some_and(|registration| &registration.owner != owner)
            && queue.waiting.iter().any(|key| {
                pending
                    .get(key)
                    .is_some_and(|registration| &registration.owner == owner)
            })
    })
}

/// OTP's private accept leaf attempts one nonblocking accept. A pending
/// listener retains the request in its FIFO and sends a typed select message
/// when readable; the retry is the only operation that consumes the connection.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_accept",
    arity = 2,
    cost = 50,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_accept_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let listener = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Listener(listener) => Arc::clone(listener),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            _ if slot.typ.is_message_oriented() => {
                return selected_open_result(call, args, "error", "enotsup");
            }
            _ => return selected_open_result(call, args, "error", "einval"),
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let handle = match selected_select_handle_arg(args, 1) {
        Ok(handle) => handle,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let owner = async_bif::owning_pid_attribution();
    if owner.is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    if handle.is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let admission = if let (Some(owner), Some(handle)) = (owner.clone(), handle) {
        let words = handle.ids();
        if handle.local_parts(&registry.identity_domain).is_none() || words.len() < 3 {
            return selected_open_result(call, args, "error", "system_limit");
        }
        if selected_accept_owner_already_waiting(&slot, &owner) {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
        let handle_key = [words[0], words[1], words[2]];
        match admit_operation_ref(
            &slot.accept_queue,
            &slot.pending_accept,
            handle_key,
            handle,
            owner.clone(),
        ) {
            QueueAdmission::Waiting(registration) => {
                let outcome = match call.return_atom(args, Atom::known("select")) {
                    Ok(outcome) => outcome,
                    Err(failure) => {
                        if let Some(registration) = take_owned_queued_select(
                            &slot.accept_queue,
                            &slot.pending_accept,
                            &handle_key,
                            Some(&owner),
                        ) {
                            cancel_select_registration(&registration);
                        }
                        return selected_socket_raise(
                            call,
                            selected_socket_install_failure(failure),
                        );
                    }
                };
                arm_queued_accept_ready_ref(
                    slot.registry.socket_ref.clone(),
                    registration,
                    listener,
                );
                return outcome;
            }
            QueueAdmission::SystemLimit => {
                return selected_open_result(call, args, "error", "system_limit");
            }
            QueueAdmission::Active(registration) => Some((handle_key, registration)),
        }
    } else {
        None
    };

    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .acc_tries += 1;
    let attempt = try_accept_now(&listener);
    match attempt {
        AcceptNow::Ready(stream) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_success += 1;
            let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
            let reference = registry
                .identity_domain
                .mint_ref(words)
                .expect("socket reference words satisfy OTP bounds");
            let use_registry = slot.registry.use_registry.load(Ordering::Acquire);
            let inbox = Arc::clone(&slot.registry.registry_inbox);
            let accepted_owner = owner
                .as_ref()
                .filter(|pid| pid.local_parts(&registry.identity_domain).is_some())
                .cloned();
            let identity = SockIdentity::of(&slot);
            // `essio_accept_accepted` copies these OTP-level receive/control
            // settings from the listener. Meta and select-read remain at the
            // new descriptor's defaults in the pinned implementation.
            let inherited = {
                let otp = slot.otp.lock().expect("socket otp options poisoned");
                (
                    otp.rbufsz,
                    otp.rnum,
                    otp.rctrlsz,
                    otp.wctrlsz,
                    otp.iow,
                    otp.debug,
                )
            };
            let accepted = Arc::new(Slot::new(
                SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
                identity.domain,
                identity.typ,
                identity.protocol,
                accepted_owner,
                make_stream_state(stream),
            ));
            {
                let mut otp = accepted.otp.lock().expect("socket otp options poisoned");
                (
                    otp.rbufsz,
                    otp.rnum,
                    otp.rctrlsz,
                    otp.wctrlsz,
                    otp.iow,
                    otp.debug,
                ) = inherited;
            }
            let returned = reference.clone();
            let outcome = call.return_built(args, &[], move |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let reference = builder.reference(returned)?;
                let result = builder.tuple(&[ok, reference])?;
                builder.select(result)
            });
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(failure) => {
                    complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                registry.insert(words, accepted);
                if use_registry {
                    notify_socket_registry(&inbox, "add", &reference);
                }
            }
            complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
            outcome
        }
        AcceptNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_fails += 1;
            selected_abort_accept_queue(&slot, io_reason(&error));
            selected_open_result(call, args, "error", io_reason(&error))
        }
        AcceptNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .acc_waits += 1;
            let outcome = match call.return_atom(args, Atom::known("select")) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if let Some((handle_key, _)) = &admission
                        && let Some(registration) = take_owned_queued_select(
                            &slot.accept_queue,
                            &slot.pending_accept,
                            handle_key,
                            owner.as_ref(),
                        )
                    {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            if let Some((_, registration)) = admission {
                arm_queued_accept_ready_ref(
                    slot.registry.socket_ref.clone(),
                    registration,
                    listener,
                );
            }
            outcome
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_endpoint_map<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    endpoint: SocketEndpoint,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match endpoint {
        SocketEndpoint::Inet(SocketAddr::V4(address)) => {
            let mut octets = Vec::new();
            octets
                .try_reserve_exact(4)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for octet in address.ip().octets() {
                octets.push(builder.small(i64::from(octet))?);
            }
            let addr = builder.tuple(&octets)?;
            let family = builder.atom(Atom::known("inet"))?;
            let port = builder.small(i64::from(address.port()))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])
        }
        SocketEndpoint::Inet(SocketAddr::V6(address)) => {
            let mut segments = Vec::new();
            segments
                .try_reserve_exact(8)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for segment in address.ip().segments() {
                segments.push(builder.small(i64::from(segment))?);
            }
            let addr = builder.tuple(&segments)?;
            let family = builder.atom(Atom::known("inet6"))?;
            let flowinfo = builder.small(i64::from(address.flowinfo()))?;
            let port = builder.small(i64::from(address.port()))?;
            let scope_id = builder.small(i64::from(address.scope_id()))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("flowinfo"), flowinfo),
                (Atom::known("port"), port),
                (Atom::known("scope_id"), scope_id),
            ])
        }
        SocketEndpoint::Local(path) => {
            let family = builder.atom(Atom::known("local"))?;
            let path = builder.binary(path)?;
            builder
                .ordered_atom_map(&[(Atom::known("family"), family), (Atom::known("path"), path)])
        }
    }
}

/// Project the map already encoded by `prim_socket:enc_sockaddr/1` before the
/// host call. The private NIF reports `invalid,sockaddr` for a failed decode;
/// the loaded wrapper attaches the caller's original address to that reason.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_endpoint_ref(value: TermRef<'_>) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    let map = match value.bounded_map_pairs(32, 8) {
        Ok(map) => map,
        Err(RegionSetTermProjectionRejection::Allocation) => {
            return Err(ExceptionSpec::SystemLimit);
        }
        Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    let pairs = match map {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let field = |name| selected_ioctl_map_value(&pairs, name);
    let Some(LexicalBoundedMapField::Atom(family)) = field("family") else {
        return Ok(None);
    };
    let endpoint = match family.as_str() {
        "inet" | "inet6" => {
            let Some(LexicalBoundedMapField::Small(port)) = field("port") else {
                return Ok(None);
            };
            let Ok(port) = u16::try_from(*port) else {
                return Ok(None);
            };
            let address = match (family.as_str(), field("addr")) {
                ("inet", Some(LexicalBoundedMapField::Atom(atom))) => match atom.as_str() {
                    "any" => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)),
                    "loopback" => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
                    "broadcast" => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)),
                    _ => return Ok(None),
                },
                ("inet", Some(LexicalBoundedMapField::SmallTuple(parts))) if parts.len() == 4 => {
                    let mut octets = [0_u8; 4];
                    for (octet, part) in octets.iter_mut().zip(parts.iter()) {
                        let Ok(value) = u8::try_from(*part) else {
                            return Ok(None);
                        };
                        *octet = value;
                    }
                    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), port))
                }
                ("inet6", value) => {
                    let address = match value {
                        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "any" => {
                            Ipv6Addr::UNSPECIFIED
                        }
                        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "loopback" => {
                            Ipv6Addr::LOCALHOST
                        }
                        Some(LexicalBoundedMapField::SmallTuple(parts)) if parts.len() == 8 => {
                            let mut segments = [0_u16; 8];
                            for (segment, part) in segments.iter_mut().zip(parts.iter()) {
                                let Ok(value) = u16::try_from(*part) else {
                                    return Ok(None);
                                };
                                *segment = value;
                            }
                            Ipv6Addr::from(segments)
                        }
                        _ => return Ok(None),
                    };
                    let scalar = |name| match field(name) {
                        Some(LexicalBoundedMapField::Small(value)) => u32::try_from(*value).ok(),
                        _ => None,
                    };
                    let (Some(flowinfo), Some(scope_id)) = (scalar("flowinfo"), scalar("scope_id"))
                    else {
                        return Ok(None);
                    };
                    SocketAddr::V6(SocketAddrV6::new(address, port, flowinfo, scope_id))
                }
                _ => return Ok(None),
            };
            SocketEndpoint::Inet(address)
        }
        "local" => match field("path") {
            Some(LexicalBoundedMapField::Binary(path)) => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(path.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.extend_from_slice(path);
                SocketEndpoint::Local(bytes)
            }
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some(endpoint))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_endpoint_arg(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    match args.with_term_ref(index, selected_endpoint_ref) {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// The loaded `prim_socket:connect/3` wrapper encodes one sockaddr or a
/// proper list of sockaddrs before it calls the private NIF. OTP routes the
/// latter through `sctp_connectx`; this host has no linked libsctp helper, as
/// reported by its `nif_info/0` result.
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedConnectAddress {
    Single(SocketEndpoint),
    List,
    Invalid,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_connect_address_arg(
    args: BifArgs<'_>,
) -> Result<SelectedConnectAddress, ExceptionSpec> {
    let selected = args.with_term_ref(2, |value| {
        let class = value.class().map_err(|rejection| match rejection {
            RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
            _ => ExceptionSpec::RustPanic,
        })?;
        if !matches!(
            class,
            dreamvm_term::LexicalTermClass::Nil | dreamvm_term::LexicalTermClass::ListCell
        ) {
            return Ok(match selected_endpoint_ref(value)? {
                Some(endpoint) => SelectedConnectAddress::Single(endpoint),
                None => SelectedConnectAddress::Invalid,
            });
        }
        let mut failure = None;
        let visited = value
            .visit_list(usize::MAX, |item| {
                let TermRefListItem::Element(item) = item else {
                    failure = Some(ExceptionSpec::Badarg);
                    return false;
                };
                match selected_endpoint_ref(item) {
                    Ok(Some(_)) => true,
                    Ok(None) => {
                        failure = Some(ExceptionSpec::Badarg);
                        false
                    }
                    Err(error) => {
                        failure = Some(error);
                        false
                    }
                }
            })
            .map_err(|rejection| match rejection {
                RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            })?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visited {
            TermRefListVisit::Proper { .. } => Ok(SelectedConnectAddress::List),
            TermRefListVisit::Improper { .. } | TermRefListVisit::Cycle { .. } => {
                Ok(SelectedConnectAddress::Invalid)
            }
            TermRefListVisit::Limit { .. } | TermRefListVisit::Stopped { .. } => {
                Err(ExceptionSpec::RustPanic)
            }
        }
    });
    match selected {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_connect_finalize<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    owner: &Pid,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let owns_connector = slot
        .pending_connect
        .lock()
        .expect("pending connect poisoned")
        .values()
        .any(|registration| &registration.owner == owner);
    if !owns_connector {
        return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
    }
    let mut state = slot.state.lock().expect("socket slot poisoned");
    let SockState::Connecting(stream) = &*state else {
        return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
    };
    // OTP verifies the nonblocking connect with SO_ERROR after the select.
    let status = stream.take_error();
    let outcome = match &status {
        Ok(None) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Ok(Some(error)) | Err(error) => selected_open_result(call, args, "error", io_reason(error)),
    };
    if !matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        return outcome;
    }
    let SockState::Connecting(stream) = std::mem::replace(&mut *state, SockState::Closed) else {
        unreachable!("selected connect finalize held the slot lock")
    };
    *state = if matches!(status, Ok(None)) {
        make_stream_state(stream)
    } else {
        stream
            .into_socket()
            .map(SockState::Raw)
            .unwrap_or(SockState::Closed)
    };
    drop(state);
    retire_owner_select(&slot.pending_connect, Some(owner));
    outcome
}

/// Private OTP connect leaf. The descriptor and select handle stay owned by
/// the socket registry; only a detached endpoint and canonical reference
/// identity cross the lexical boundary.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_connect",
    arity = 3,
    cost = 30,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_select_handle_arg(args, 1) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let address = match selected_connect_address_arg(args) {
        Ok(address) => address,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let endpoint = match address {
        SelectedConnectAddress::Single(endpoint) => endpoint,
        SelectedConnectAddress::List => {
            // This pinned OTP build has no linked `sctp_connectx` helper. Its
            // private NIF raises `notsup` after valid list decoding.
            return selected_socket_raise(call, ExceptionSpec::ErrorName("notsup"));
        }
        SelectedConnectAddress::Invalid => {
            return selected_open_result(call, args, "invalid", "sockaddr");
        }
    };
    let family_matches = matches!(
        (&endpoint, slot.domain),
        (SocketEndpoint::Inet(SocketAddr::V4(_)), SockDomain::Inet)
            | (SocketEndpoint::Inet(SocketAddr::V6(_)), SockDomain::Inet6)
            | (SocketEndpoint::Local(_), SockDomain::Local)
    );
    if !family_matches {
        return selected_open_result(call, args, "error", "eafnosupport");
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let words = handle.ids();
    if handle.local_parts(&registry.identity_domain).is_none() || words.len() < 3 {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle_key = [words[0], words[1], words[2]];
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }

    let mut state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Connecting(_)) {
        drop(state);
        let owns_connector = slot
            .pending_connect
            .lock()
            .expect("pending connect poisoned")
            .values()
            .any(|registration| registration.owner == owner);
        return if owns_connector {
            selected_connect_finalize(call, args, &slot, &owner)
        } else {
            selected_open_result(call, args, "error", "already")
        };
    }
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    if slot.typ.is_message_oriented() {
        let host_result = match &mut *state {
            SockState::Raw(socket) => connect_endpoint(socket, &endpoint),
            SockState::Udp(socket) => {
                connect_endpoint(&socket2::SockRef::from(socket.as_ref()), &endpoint)
            }
            _ => return selected_open_result(call, args, "error", "einval"),
        };
        if let Err(error) = host_result {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        if matches!(&*state, SockState::Raw(_)) {
            let SockState::Raw(socket) = std::mem::replace(&mut *state, SockState::Closed) else {
                unreachable!("selected connect inspected a raw datagram descriptor")
            };
            if let Err(error) = socket.set_nonblocking(true) {
                *state = SockState::Raw(socket);
                return selected_open_result(call, args, "error", io_reason(&error));
            }
            let preserved = match socket.try_clone() {
                Ok(preserved) => preserved,
                Err(error) => {
                    *state = SockState::Raw(socket);
                    return selected_open_result(call, args, "error", io_reason(&error));
                }
            };
            *state = match ModernDatagram::from_socket(slot.domain, socket) {
                Ok(socket) => SockState::Udp(Arc::new(socket)),
                Err(error) => {
                    *state = SockState::Raw(preserved);
                    return selected_open_result(call, args, "error", io_reason(&error));
                }
            };
        }
        drop(state);
        return call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                close_slot_state(&slot);
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    let SockState::Raw(raw) = &mut *state else {
        return selected_open_result(call, args, "error", "einval");
    };
    if slot
        .pending_connect
        .lock()
        .expect("pending connect poisoned")
        .try_reserve(1)
        .is_err()
    {
        return selected_open_result(call, args, "error", "system_limit");
    }
    if let Err(error) = raw.set_nonblocking(true) {
        return selected_open_result(call, args, "error", io_reason(&error));
    }
    let in_progress = match connect_endpoint(raw, &endpoint) {
        Ok(()) => false,
        Err(error) if connect_in_progress(&error) => true,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    let SockState::Raw(raw) = std::mem::replace(&mut *state, SockState::Closed) else {
        unreachable!("selected connect inspected a raw stream descriptor")
    };
    // Tokio conversion consumes its input even if reactor registration fails.
    // A duplicate keeps the original socket description live for a retry.
    let preserved = match raw.try_clone() {
        Ok(preserved) => preserved,
        Err(error) => {
            *state = SockState::Raw(raw);
            return selected_open_result(call, args, "error", io_reason(&error));
        }
    };
    let stream = match slot.domain {
        SockDomain::Inet | SockDomain::Inet6 => {
            let stream: std::net::TcpStream = raw.into();
            TcpStream::from_std(stream).map(ModernStream::Tcp)
        }
        SockDomain::Local => {
            let stream: std::os::unix::net::UnixStream = raw.into();
            UnixStream::from_std(stream).map(ModernStream::Unix)
        }
    };
    let stream = match stream {
        Ok(stream) => stream,
        Err(error) => {
            *state = SockState::Raw(preserved);
            return selected_open_result(call, args, "error", io_reason(&error));
        }
    };
    if !in_progress {
        *state = make_stream_state(stream);
        drop(state);
        return call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                close_slot_state(&slot);
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    let readiness_socket = socket2::SockRef::from(&stream).try_clone();
    *state = SockState::Connecting(stream);
    let registration = new_select_registration_ref(handle, owner.clone(), true);
    if let Some(previous) = slot
        .pending_connect
        .lock()
        .expect("pending connect poisoned")
        .insert(handle_key, Arc::clone(&registration))
    {
        cancel_select_registration(&previous);
    }
    drop(state);
    let outcome = match call.return_atom(args, Atom::known("select")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            if let Some(registration) =
                take_owned_select(&slot.pending_connect, &handle_key, Some(&owner))
            {
                cancel_select_registration(&registration);
            }
            reset_cancelled_connect(&slot);
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        arm_selected_connect_ready(slot, registration, readiness_socket);
    }
    outcome
}

/// The loaded `socket:connect/3` wrapper calls this leaf after consuming a
/// select notification. An early same-owner retry of `/3` takes the same path.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_connect",
    arity = 1,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_connect_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    selected_connect_finalize(call, args, &slot, &owner)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bind_host(slot: &Slot, endpoint: &SocketEndpoint) -> Result<(), &'static str> {
    let family_matches = matches!(
        (endpoint, slot.domain),
        (SocketEndpoint::Inet(SocketAddr::V4(_)), SockDomain::Inet)
            | (SocketEndpoint::Inet(SocketAddr::V6(_)), SockDomain::Inet6)
            | (SocketEndpoint::Local(_), SockDomain::Local)
    );
    if !family_matches {
        return Err("eafnosupport");
    }
    let mut state = slot.state.lock().expect("slot lock");
    match &mut *state {
        SockState::Raw(socket) => {
            bind_endpoint(socket, endpoint).map_err(|error| io_reason(&error))?;
            if slot.typ.is_message_oriented() {
                socket
                    .set_nonblocking(true)
                    .map_err(|error| io_reason(&error))?;
                let owned = std::mem::replace(&mut *state, SockState::Closed);
                let SockState::Raw(socket) = owned else {
                    unreachable!("selected bind inspected a raw descriptor")
                };
                *state = SockState::Udp(Arc::new(
                    ModernDatagram::from_socket(slot.domain, socket)
                        .map_err(|error| io_reason(&error))?,
                ));
            }
            slot.bound.store(true, Ordering::Release);
            Ok(())
        }
        SockState::Udp(socket) if !slot.bound.load(Ordering::Acquire) => {
            bind_endpoint(&socket2::SockRef::from(socket.as_ref()), endpoint)
                .map_err(|error| io_reason(&error))?;
            slot.bound.store(true, Ordering::Release);
            Ok(())
        }
        SockState::Closed => Err("closed"),
        _ => Err("einval"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_bind",
    arity = 2,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_bind_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let endpoint = match selected_endpoint_arg(args, 1) {
        Ok(Some(endpoint)) => endpoint,
        Ok(None) => return selected_open_result(call, args, "invalid", "sockaddr"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    match selected_bind_host(&slot, &endpoint) {
        Ok(()) => call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            }),
        Err(reason) => selected_open_result(call, args, "error", reason),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_endpoint_query<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    peer: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let endpoint = if peer {
        let state = slot.state.lock().expect("slot lock");
        match &*state {
            SockState::Stream(stream) => Ok(stream.peer.clone()),
            SockState::Udp(socket) => socket2::SockRef::from(socket.as_ref())
                .peer_addr()
                .map_err(|error| io_reason(&error))
                .and_then(|address| endpoint_from_sockaddr(&address).ok_or("einval")),
            SockState::Closed => Err("closed"),
            _ => Err("enotconn"),
        }
    } else {
        local_addr_of(&slot).ok_or("einval")
    };
    let endpoint = match endpoint {
        Ok(endpoint) => endpoint,
        Err(reason) => return selected_open_result(call, args, "error", reason),
    };
    call.return_built(args, &[], move |builder| {
        let ok = builder.atom(Atom::known("ok"))?;
        let endpoint = selected_endpoint_map(builder, endpoint)?;
        let result = builder.tuple(&[ok, endpoint])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sockname",
    arity = 1,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sockname_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_endpoint_query(call, args, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_peername",
    arity = 1,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_peername_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_endpoint_query(call, args, true)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_atom_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<Atom>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.as_atom()) {
        Ok(Ok(atom)) => Ok(atom),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_option_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<(Atom, Atom)>, ExceptionSpec> {
    let option = args.with_term_ref(ordinal, |value| {
        if value.tuple_arity()? != Some(2) {
            return Ok(None);
        }
        let Some(level) = value.with_tuple_element(0, |field| field.as_atom())? else {
            return Ok(None);
        };
        let Some(level) = level? else {
            return Ok(None);
        };
        let Some(name) = value.with_tuple_element(1, |field| field.as_atom())? else {
            return Ok(None);
        };
        Ok(name?.map(|name| (level, name)))
    });
    match option {
        Ok(Ok(option)) => Ok(option),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_option_number(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Option<i32>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => Ok(i32::try_from(value).ok()),
        Ok(Ok(TermIntegerSignMagnitude::Negative(value))) => Ok(i64::try_from(value)
            .ok()
            .and_then(|value| i32::try_from(-value).ok())),
        Ok(Ok(
            TermIntegerSignMagnitude::PositiveOverflow | TermIntegerSignMagnitude::NegativeOverflow,
        )) => Ok(None),
        Ok(Ok(_)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_option_projection_failure(
    rejection: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_rcvbuf_size(value: TermRef<'_>) -> Result<Option<usize>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "default")
    {
        return Ok(Some(OTP_RECV_BUFFER_SIZE_DEFAULT));
    }
    match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        TermIntegerSignMagnitude::Nonnegative(size) if size > 0 => Ok(usize::try_from(size).ok()),
        _ => Ok(None),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_rcvbuf_value(value: TermRef<'_>) -> Result<Option<(u32, usize)>, ExceptionSpec> {
    if let Some(size) = selected_rcvbuf_size(value)? {
        return Ok(Some((0, size)));
    }
    if value
        .tuple_arity()
        .map_err(selected_option_projection_failure)?
        != Some(2)
    {
        return Ok(None);
    }
    let Some(reads) = value
        .with_tuple_element(0, |part| part.integer_sign_magnitude())
        .map_err(selected_option_projection_failure)?
    else {
        return Ok(None);
    };
    let reads = match reads.map_err(selected_option_projection_failure)? {
        TermIntegerSignMagnitude::Nonnegative(reads) if reads > 0 => match u32::try_from(reads) {
            Ok(reads) => reads,
            Err(_) => return Ok(None),
        },
        _ => return Ok(None),
    };
    let Some(size) = value
        .with_tuple_element(1, selected_rcvbuf_size)
        .map_err(selected_option_projection_failure)?
    else {
        return Ok(None);
    };
    Ok(size?.map(|size| (reads, size)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_controller_pid_arg(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<Option<Pid>, ExceptionSpec> {
    match args.with_term_ref(3, |value| value.with_pid(Clone::clone)) {
        Ok(Ok(Some(pid))) => Ok(pid
            .local_parts(&registry.identity_domain)
            .is_some()
            .then_some(pid)),
        Ok(Ok(None)) => Ok(None),
        Ok(Err(rejection)) => Err(selected_option_projection_failure(rejection)),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_not_socket_controller<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let invalid = builder.atom(Atom::known("invalid"))?;
        let not_owner = builder.atom(Atom::known("not_owner"))?;
        let detail = builder.tuple(&[invalid, not_owner])?;
        let result = builder.tuple(&[error, detail])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Publish option 1003 under the same registry lock used by owner-exit
/// reclamation. Existing reader and writer requestors retain their original
/// PID, as in OTP; transferring descriptor control does not transfer a select.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_set_controller<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    registry: &PrimSocketRegistry,
    key: RefKey,
    slot: &Arc<Slot>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(caller) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if caller.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(process_liveness) = registry.process_liveness.get() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    let mut slots = registry
        .slots
        .lock()
        .expect("prim_socket registry poisoned");
    if !slots
        .get(&key)
        .is_some_and(|current| Arc::ptr_eq(current, slot))
    {
        return selected_open_result(call, args, "error", "closed");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let mut owner = slot.owner.lock().expect("socket owner poisoned");
    if owner.as_ref() != Some(&caller) {
        return selected_not_socket_controller(call, args);
    }
    let target = match selected_controller_pid_arg(args, registry) {
        Ok(Some(target)) => target,
        Ok(None) => return selected_open_result(call, args, "invalid", "value"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    // The LiveSet close observer obtains `slots` after marking a PID closing.
    // A dead-before-transfer target closes here; a death after this read
    // waits for this lock and closes the newly published controller instead.
    let target_alive = process_liveness(&target);
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        });
    let dead_slot = if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        if target_alive {
            *owner = Some(target);
            None
        } else {
            Some(
                slots
                    .remove(&key)
                    .expect("validated socket must remain under the registry lock"),
            )
        }
    } else {
        None
    };
    drop(owner);
    drop(state);
    drop(slots);
    if let Some(dead_slot) = dead_slot {
        close_slot_after_controller_exit(&dead_slot);
    }
    outcome
}

/// The OTP wrapper passes the descriptor-local `rcvbuf` option as level
/// `otp`, number 1004, native flag zero. Installing `ok` before mutation
/// keeps a failed result terminal from changing the listener's option state.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_setopt",
    arity = 5,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_setopt_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let native = match selected_socket_option_number(args, 4) {
        Ok(Some(native)) => native,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let option = match selected_socket_option_number(args, 2) {
        Ok(Some(option)) => option,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_socket_atom_arg(args, 1) {
        Ok(level) => level,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if native != 0 || level.as_ref().is_none_or(|level| level.as_str() != "otp") {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    if option == 1003 {
        return selected_set_controller(call, args, &registry, key, &slot);
    }
    if option == 1011 {
        let state = slot.state.lock().expect("socket slot poisoned");
        if matches!(&*state, SockState::Closed) {
            return selected_open_result(call, args, "error", "closed");
        }
        let value = match selected_socket_atom_arg(args, 3) {
            Ok(Some(value)) if value.as_str() == "true" => true,
            Ok(Some(value)) if value.as_str() == "false" => false,
            Ok(_) => return selected_open_result(call, args, "invalid", "value"),
            Err(exception) => return selected_socket_raise(call, exception),
        };
        let outcome = call
            .return_atom(args, Atom::known("ok"))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
        if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
            slot.otp
                .lock()
                .expect("socket otp options poisoned")
                .select_read = value;
        }
        return outcome;
    }
    if option != 1004 {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let value = match args.with_term_ref(3, selected_rcvbuf_value) {
        Ok(Ok(value)) => value,
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let Some((reads, size)) = value else {
        return selected_open_result(call, args, "invalid", "value");
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        let mut otp = slot.otp.lock().expect("socket otp options poisoned");
        otp.rnum = reads;
        otp.rbufsz = size;
    }
    drop(state);
    outcome
}

/// Read the same descriptor-local pair under the owner, then construct
/// `{ok, Size | {Reads, Size}}` in the caller's selected destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_getopt",
    arity = 3,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_getopt_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let option = match selected_socket_option_number(args, 2) {
        Ok(Some(option)) => option,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_socket_atom_arg(args, 1) {
        Ok(level) => level,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if level.as_ref().is_none_or(|level| level.as_str() != "otp") {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    if option == 1011 {
        let select_read = {
            let state = slot.state.lock().expect("socket slot poisoned");
            if matches!(&*state, SockState::Closed) {
                return selected_open_result(call, args, "error", "closed");
            }
            slot.otp
                .lock()
                .expect("socket otp options poisoned")
                .select_read
        };
        return call
            .return_built(args, &[], move |builder| {
                let ok = builder.atom(Atom::known("ok"))?;
                let value =
                    builder.atom(Atom::known(if select_read { "true" } else { "false" }))?;
                let result = builder.tuple(&[ok, value])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            });
    }
    if option != 1004 {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let (reads, size) = {
        let state = slot.state.lock().expect("socket slot poisoned");
        if matches!(&*state, SockState::Closed) {
            return selected_open_result(call, args, "error", "closed");
        }
        let otp = slot.otp.lock().expect("socket otp options poisoned");
        (otp.rnum, otp.rbufsz)
    };
    call.return_built(args, &[], move |builder| {
        let size = match i64::try_from(size) {
            Ok(size) => builder.signed_integer(size)?,
            Err(_) => builder.bigint(num_bigint::BigInt::from(size))?,
        };
        let value = if reads == 0 {
            size
        } else {
            let reads = builder.signed_integer(i64::from(reads))?;
            builder.tuple(&[reads, size])?
        };
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_binary_arg(args: BifArgs<'_>, ordinal: usize) -> Result<Vec<u8>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.as_binary_bytes()) {
        Ok(Ok(Some(bytes))) => Ok(bytes),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_select_ref_key(
    handle: &dreamvm_term::Ref,
    registry: &PrimSocketRegistry,
) -> Result<RefKey, ExceptionSpec> {
    let words = handle.ids();
    if handle.local_parts(&registry.identity_domain).is_none() || words.len() < 3 {
        return Err(ExceptionSpec::Badarg);
    }
    Ok([words[0], words[1], words[2]])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_send_partial<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    written: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let select = builder.atom(Atom::known("select"))?;
        let written = match i64::try_from(written) {
            Ok(written) => builder.signed_integer(written)?,
            Err(_) => builder.bigint(num_bigint::BigInt::from(written))?,
        };
        let result = builder.tuple(&[select, written])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSendVector {
    chunks: Vec<Vec<u8>>,
    byte_len: usize,
    has_tail: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedSendVectorRejection {
    Invalid,
    Exception(ExceptionSpec),
}

/// OTP's `enif_inspect_iovec` examines at most `iov_max` list elements per
/// NIF invocation. `prim_socket:sendv_result/5` retries the remaining list
/// immediately when the inspected prefix was written in full.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_send_vector_arg(
    args: BifArgs<'_>,
) -> Result<SelectedSendVector, SelectedSendVectorRejection> {
    let limit = usize::try_from(host_iov_max().max(16)).unwrap_or(16);
    let projected = args.with_term_ref(1, |value| {
        let mut chunks = Vec::new();
        let mut byte_len = 0usize;
        let mut invalid = false;
        let mut projection_failure = None;
        let visited = value.visit_list(limit, |item| {
            let TermRefListItem::Element(item) = item else {
                invalid = true;
                return false;
            };
            let bytes = match item.as_binary_bytes() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    invalid = true;
                    return false;
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    projection_failure = Some(ExceptionSpec::SystemLimit);
                    return false;
                }
                Err(_) => {
                    projection_failure = Some(ExceptionSpec::RustPanic);
                    return false;
                }
            };
            let Some(sum) = byte_len.checked_add(bytes.len()) else {
                invalid = true;
                return false;
            };
            if sum > isize::MAX as usize {
                invalid = true;
                return false;
            }
            byte_len = sum;
            if !bytes.is_empty() {
                if chunks.try_reserve(1).is_err() {
                    projection_failure = Some(ExceptionSpec::SystemLimit);
                    return false;
                }
                chunks.push(bytes);
            }
            true
        });
        if let Some(exception) = projection_failure {
            return Err(SelectedSendVectorRejection::Exception(exception));
        }
        if invalid {
            return Err(SelectedSendVectorRejection::Invalid);
        }
        match visited {
            Ok(TermRefListVisit::Proper { .. }) => Ok(SelectedSendVector {
                chunks,
                byte_len,
                has_tail: false,
            }),
            Ok(TermRefListVisit::Limit { .. }) => Ok(SelectedSendVector {
                chunks,
                byte_len,
                has_tail: true,
            }),
            Ok(TermRefListVisit::Improper { .. } | TermRefListVisit::Cycle { .. }) => {
                Err(SelectedSendVectorRejection::Invalid)
            }
            Ok(TermRefListVisit::Stopped { .. }) => Err(SelectedSendVectorRejection::Exception(
                ExceptionSpec::RustPanic,
            )),
            Err(RegionSetTermProjectionRejection::Allocation) => Err(
                SelectedSendVectorRejection::Exception(ExceptionSpec::SystemLimit),
            ),
            Err(_) => Err(SelectedSendVectorRejection::Exception(
                ExceptionSpec::RustPanic,
            )),
        }
    });
    match projected {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(SelectedSendVectorRejection::Exception(
                ExceptionSpec::SystemLimit,
            ))
        }
        Err(_) => Err(SelectedSendVectorRejection::Exception(
            ExceptionSpec::RustPanic,
        )),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn try_writev_now(
    wr: &Arc<Mutex<Option<ModernWriteHalf>>>,
    vector: &SelectedSendVector,
) -> Result<WriteNow, ExceptionSpec> {
    let mut slices = Vec::new();
    slices
        .try_reserve_exact(vector.chunks.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    slices.extend(vector.chunks.iter().map(|chunk| io::IoSlice::new(chunk)));
    let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(write) = write.as_ref() else {
        return Ok(WriteNow::Error(io::ErrorKind::NotConnected.into()));
    };
    Ok(
        match nix::sys::uio::writev(write.as_fd(), &slices).map_err(nix_io_error) {
            Ok(written) if written == vector.byte_len => WriteNow::Complete(written),
            Ok(written) => WriteNow::Partial(written),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                WriteNow::WouldBlock
            }
            Err(error) => WriteNow::Error(error),
        },
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_sendv_count<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    tag: &'static str,
    written: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let tag = builder.atom(Atom::known(tag))?;
        let written = match i64::try_from(written) {
            Ok(written) => builder.signed_integer(written)?,
            Err(_) => builder.bigint(num_bigint::BigInt::from(written))?,
        };
        let result = builder.tuple(&[tag, written])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// The private vector leaf reports only the inspected-prefix byte count.
/// `prim_socket:sendv_result/5` owns the remaining IOV and its immediate
/// `iov` retry, while this leaf owns descriptor FIFO and select registration.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendv",
    arity = 3,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendv_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_select_handle_arg(args, 2) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let wr = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => Arc::clone(&stream.wr),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_) => {
                return selected_open_result(call, args, "invalid", "state");
            }
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    let vector = match selected_send_vector_arg(args) {
        Ok(vector) => vector,
        Err(SelectedSendVectorRejection::Invalid) => {
            return selected_open_result(call, args, "invalid", "iov");
        }
        Err(SelectedSendVectorRejection::Exception(exception)) => {
            return selected_socket_raise(call, exception);
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let registration = match admit_operation_ref(
        &slot.write_queue,
        &slot.pending_send,
        handle_key,
        handle,
        owner.clone(),
    ) {
        QueueAdmission::Waiting(registration) => {
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else if let Some(registration) = take_owned_queued_select(
                &slot.write_queue,
                &slot.pending_send,
                &handle_key,
                Some(&owner),
            ) {
                cancel_select_registration(&registration);
            }
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = match try_writev_now(&wr, &vector) {
        Ok(attempt) => attempt,
        Err(exception) => {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            return selected_socket_raise(call, exception);
        }
    };
    match attempt {
        WriteNow::Complete(written) if !vector.has_tail => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            call.return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
        }
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_sendv_count(call, args, "iov", written);
            if !matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_sendv_count(call, args, "select", written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

/// OTP's private send leaf takes an already encoded flags integer and a
/// whole-byte binary. A blocked writer keeps its reference in the socket's
/// FIFO; the wrapper owns the unsent binary and retries after select.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_send",
    arity = 4,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_send_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_select_handle_arg(args, 3) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let data = match selected_socket_binary_arg(args, 1) {
        Ok(data) => data,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let wr = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => Arc::clone(&stream.wr),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_) => {
                return selected_open_result(call, args, "invalid", "state");
            }
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let registration = match admit_operation_ref(
        &slot.write_queue,
        &slot.pending_send,
        handle_key,
        handle,
        owner.clone(),
    ) {
        QueueAdmission::Waiting(registration) => {
            let outcome = match call.return_atom(args, Atom::known("select")) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if let Some(registration) = take_owned_queued_select(
                        &slot.write_queue,
                        &slot.pending_send,
                        &handle_key,
                        Some(&owner),
                    ) {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = try_write_now(&wr, &data, flags);
    match attempt {
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            call.return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_send_partial(call, args, written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_recv_bytes_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    tag: &'static str,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let tag = builder.atom(Atom::known(tag))?;
        let bytes = builder.binary(bytes)?;
        let result = builder.tuple(&[tag, bytes])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_recv_partial<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    tag: &'static str,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if bytes.is_empty() {
        call.return_atom(args, Atom::known(tag))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
    } else {
        selected_recv_bytes_result(call, args, tag, bytes)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_recv_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: &'static str,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if bytes.is_empty() {
        return selected_open_result(call, args, "error", reason);
    }
    call.return_built(args, &[], move |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let reason = builder.atom(Atom::known(reason))?;
        let bytes = builder.binary(bytes)?;
        let detail = builder.tuple(&[reason, bytes])?;
        let result = builder.tuple(&[error, detail])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedRecvHandle {
    Poll,
    Select {
        reference: dreamvm_term::Ref,
        key: RefKey,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_recv_handle_arg(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<SelectedRecvHandle, ExceptionSpec> {
    if selected_socket_atom_arg(args, 3)?.is_some_and(|atom| atom.as_str() == "zero") {
        return Ok(SelectedRecvHandle::Poll);
    }
    let reference = selected_select_handle_arg(args, 3)?.ok_or(ExceptionSpec::Badarg)?;
    let key = selected_socket_select_ref_key(&reference, registry)?;
    Ok(SelectedRecvHandle::Select { reference, key })
}

/// Private OTP receive leaf. A select request retains only its canonical
/// handle and source-free stream owner while the caller waits; bytes returned
/// by the host syscall enter the destination builder as owned binary data.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_recv",
    arity = 4,
    cost = 20,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_recv_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_recv_handle_arg(args, &registry) {
        Ok(handle) => handle,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let length = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(length))) => match isize::try_from(length) {
            Ok(length) => length as usize,
            Err(_) => return selected_socket_integer_range(call, args, 1),
        },
        Ok(Ok(
            TermIntegerSignMagnitude::Negative(_)
            | TermIntegerSignMagnitude::PositiveOverflow
            | TermIntegerSignMagnitude::NegativeOverflow,
        )) => {
            return selected_socket_integer_range(call, args, 1);
        }
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let rd = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => Arc::clone(&stream.rd),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    let zero_plan = slot.zero_length_read_plan();
    let buffers = match prepare_stream_read(length, zero_plan) {
        Ok(buffers) => buffers,
        Err(()) => return selected_open_result(call, args, "error", "system_limit"),
    };
    let owner = async_bif::owning_pid_attribution();
    let admission = match handle {
        SelectedRecvHandle::Poll => None,
        SelectedRecvHandle::Select { reference, key } => {
            if tokio::runtime::Handle::try_current().is_err() {
                return selected_socket_raise(call, ExceptionSpec::NoRuntime);
            }
            let Some(owner) = owner.as_ref() else {
                return selected_socket_raise(call, ExceptionSpec::NoRuntime);
            };
            if owner.local_parts(&registry.identity_domain).is_none() {
                return selected_socket_raise(call, ExceptionSpec::NoRuntime);
            }
            match admit_operation_ref(
                &slot.read_queue,
                &slot.pending_recv,
                key,
                reference,
                owner.clone(),
            ) {
                QueueAdmission::Waiting(registration) => {
                    let outcome = match call.return_atom(args, Atom::known("select")) {
                        Ok(outcome) => outcome,
                        Err(failure) => {
                            if let Some(registration) = take_owned_queued_select(
                                &slot.read_queue,
                                &slot.pending_recv,
                                &key,
                                Some(owner),
                            ) {
                                cancel_select_registration(&registration);
                            }
                            return selected_socket_raise(
                                call,
                                selected_socket_install_failure(failure),
                            );
                        }
                    };
                    arm_selected_recv_ready(&slot, registration);
                    return outcome;
                }
                QueueAdmission::SystemLimit => {
                    return selected_open_result(call, args, "error", "system_limit");
                }
                QueueAdmission::Active(registration) => Some(registration),
            }
        }
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    // OTP's read mutex serializes the selectRead option with a completed
    // receive. Hold the descriptor-local option lock through this nonblocking
    // syscall so the completion observes one exact option value.
    let (attempt, select_read) = {
        let otp = slot.otp.lock().expect("socket otp options poisoned");
        (
            try_read_now(&rd, length, zero_plan, flags, buffers),
            otp.select_read,
        )
    };
    match attempt {
        ReadNow::Data(bytes) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(bytes.len());
            if select_read && let Some(registration) = admission.as_ref() {
                let outcome = selected_recv_bytes_result(call, args, "select_read", bytes);
                if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                    arm_selected_recv_ready(&slot, Arc::clone(registration));
                } else {
                    complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
                }
                return outcome;
            }
            if admission.is_some() {
                complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            }
            selected_recv_bytes_result(call, args, "ok", bytes)
        }
        ReadNow::Eof(bytes) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            if admission.is_some() {
                complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            }
            selected_recv_error(call, args, "closed", bytes)
        }
        ReadNow::Error(reason, bytes) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            if admission.is_some() {
                complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            }
            selected_recv_error(call, args, reason, bytes)
        }
        ReadNow::WouldBlock(bytes) => {
            if let Some(registration) = admission {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                let outcome = selected_recv_partial(call, args, "select", bytes);
                if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                    arm_selected_recv_ready(&slot, registration);
                } else {
                    complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
                }
                outcome
            } else {
                selected_recv_partial(call, args, "timeout", bytes)
            }
        }
    }
}

/// The selected timeout and explicit-cancel terminal for the private stream
/// select leaves. Removing the exact owner/ref registration also stops its
/// Tokio watcher and advances a queued successor where that operation has a
/// FIFO. `socket.erl` flushes an already sent select after `select_sent`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_cancel",
    arity = 3,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_cancel_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let operation = match selected_socket_atom_arg(args, 1) {
        Ok(Some(operation)) => operation,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle = match selected_select_handle_arg(args, 2) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let owner = async_bif::owning_pid_attribution();
    let registration = match operation.as_str() {
        "accept" => take_owned_queued_select(
            &slot.accept_queue,
            &slot.pending_accept,
            &handle_key,
            owner.as_ref(),
        ),
        "connect" => take_owned_select(&slot.pending_connect, &handle_key, owner.as_ref()),
        "recv" => take_owned_queued_select(
            &slot.read_queue,
            &slot.pending_recv,
            &handle_key,
            owner.as_ref(),
        ),
        "send" | "sendv" => take_owned_queued_select(
            &slot.write_queue,
            &slot.pending_send,
            &handle_key,
            owner.as_ref(),
        ),
        _ => None,
    };
    let result = registration
        .map(|registration| cancel_select_registration(&registration))
        .unwrap_or(CancelSelectResult::NotFound);
    if operation.as_str() == "connect" && result != CancelSelectResult::NotFound {
        reset_cancelled_connect(&slot);
    }
    let atom = match result {
        CancelSelectResult::Ok => "ok",
        CancelSelectResult::SelectSent => "select_sent",
        CancelSelectResult::NotFound => "not_found",
    };
    call.return_atom(args, Atom::known(atom))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        })
}

/// `prim_socket:supports() -> [{Feature, boolean()}]`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "supports", arity = 0, cost = 3)]
pub fn bif_ps_supports_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_capability_terminal(
        call,
        args,
        SelectedCapabilityQuery::Features {
            sctp: host_supports_sctp(),
        },
    )
}

/// `prim_socket:supports(Key) -> [{Capability, boolean()}]`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "supports", arity = 1, cost = 3)]
pub fn bif_ps_supports_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let query = match key.as_ref().map(Atom::as_str) {
        Some("protocols") => SelectedCapabilityQuery::Protocols(supported_protocols()),
        Some("options") => SelectedCapabilityQuery::Options,
        Some("msg_flags") => SelectedCapabilityQuery::MsgFlags,
        Some("ioctl_requests") => SelectedCapabilityQuery::IoctlRequests,
        Some("ioctl_flags") => SelectedCapabilityQuery::IoctlFlags,
        _ => SelectedCapabilityQuery::Empty,
    };
    selected_capability_terminal(call, args, query)
}

/// `prim_socket:supports(options, Level) -> [{Option, boolean()}]`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "supports", arity = 2, cost = 3)]
pub fn bif_ps_supports_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_socket_atom_arg(args, 1) {
        Ok(level) => level,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let query = match (key.as_ref().map(Atom::as_str), level) {
        (Some("options"), Some(level)) => SelectedCapabilityQuery::OptionsLevel(level),
        _ => SelectedCapabilityQuery::Empty,
    };
    selected_capability_terminal(call, args, query)
}

fn is_supported_feature(name: &str) -> bool {
    match name {
        "ioctl_requests" | "ioctl_flags" | "options" | "msg_flags" | "protocols" => true,
        "ipv6" | "local" | "sendfile" => true,
        "sctp" => host_supports_sctp(),
        "netns" => false,
        _ => false,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_bool_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_bool(args, value).unwrap_or_else(|failure| {
        selected_socket_raise(call, selected_socket_install_failure(failure))
    })
}

/// `prim_socket:is_supported(Key) -> boolean()`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "is_supported", arity = 1, cost = 2)]
pub fn bif_ps_is_supported_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    selected_socket_bool_terminal(
        call,
        args,
        key.as_ref()
            .is_some_and(|key| is_supported_feature(key.as_str())),
    )
}

fn is_supported_option_name(level: &str, name: &str) -> bool {
    supported_option_names(level).contains(&name)
}

/// `prim_socket:is_supported(Key, Capability) -> boolean()`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "is_supported", arity = 2, cost = 2)]
pub fn bif_ps_is_supported_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let key = match selected_socket_atom_arg(args, 0) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let supported = match key.as_ref().map(Atom::as_str) {
        Some("protocols") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => supported_protocols().contains(&name.as_str()),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("options") => match selected_socket_option_arg(args, 1) {
            Ok(Some((level, name))) => is_supported_option_name(level.as_str(), name.as_str()),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("ioctl_requests") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => socket_ioctl::ioctl_request(name.as_str()).is_some(),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("ioctl_flags") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => socket_ioctl::IOCTL_FLAGS
                .iter()
                .any(|(candidate, bit)| *candidate == name.as_str() && *bit != 0),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        Some("msg_flags") => match selected_socket_atom_arg(args, 1) {
            Ok(Some(name)) => MSG_FLAG_TABLE
                .iter()
                .any(|(candidate, value)| *candidate == name.as_str() && *value != 0),
            Ok(None) => false,
            Err(exception) => return selected_socket_raise(call, exception),
        },
        _ => false,
    };
    selected_socket_bool_terminal(call, args, supported)
}

// ---------------------------------------------------------------------------
// prim_socket:ioctl/2,3,4
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedIoctlRequest {
    Known(&'static str, libc::c_ulong),
    Unsupported,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_request(
    args: BifArgs<'_>,
    shapes: &[IoctlShape],
) -> Result<SelectedIoctlRequest, ExceptionSpec> {
    // `prim_socket.erl` has already mapped the public request name through
    // its boot-time table. The private NIF accepts only an unsigned long.
    let number = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => {
            libc::c_ulong::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
        }
        Ok(Ok(_)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return Err(ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return Err(ExceptionSpec::RustPanic),
    };
    Ok(socket_ioctl::IOCTL_REQUESTS
        .iter()
        .find(|(_, code, shape)| *code == number && shapes.contains(shape))
        .map(|(name, _, _)| SelectedIoctlRequest::Known(name, number))
        .unwrap_or(SelectedIoctlRequest::Unsupported))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_slot(args: BifArgs<'_>) -> Result<Option<Arc<Slot>>, ExceptionSpec> {
    let Some(registry) = current_prim_socket_registry() else {
        return Ok(None);
    };
    let key = args.with_term_ref(0, |value| {
        value.with_ordinary_ref(|reference| {
            reference.local_parts(&registry.identity_domain)?;
            let ids = reference.ids();
            (ids.len() >= 3).then(|| [ids[0], ids[1], ids[2]])
        })
    });
    match key {
        Ok(Ok(Some(Some(key)))) => Ok(registry.get(&key)),
        Ok(Ok(Some(None) | None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_interface_name(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(16)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    let mut rejection = None;
    let visit = value.visit_list(65_536, |item| match item {
        TermRefListItem::Element(element) => {
            let Some(byte) = element.as_small().and_then(|n| u8::try_from(n).ok()) else {
                rejection = Some(ExceptionSpec::Badarg);
                return false;
            };
            if bytes.len() == bytes.capacity() && bytes.try_reserve(1).is_err() {
                rejection = Some(ExceptionSpec::SystemLimit);
                return false;
            }
            bytes.push(byte);
            true
        }
        TermRefListItem::ImproperTail(_) => {
            rejection = Some(ExceptionSpec::Badarg);
            false
        }
    });
    if let Some(rejection) = rejection {
        return Err(rejection);
    }
    match visit {
        Ok(TermRefListVisit::Proper { .. }) => Ok(bytes),
        Ok(TermRefListVisit::Limit { .. }) => Err(ExceptionSpec::SystemLimit),
        Ok(
            TermRefListVisit::Improper { .. }
            | TermRefListVisit::Cycle { .. }
            | TermRefListVisit::Stopped { .. },
        ) => Err(ExceptionSpec::Badarg),
        Err(RegionSetTermProjectionRejection::Allocation) => Err(ExceptionSpec::SystemLimit),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_fd<T>(
    slot: &Arc<Slot>,
    operation: impl FnOnce(BorrowedFd<'_>) -> io::Result<T>,
) -> Result<T, &'static str> {
    let state = slot.state.lock().expect("slot");
    if matches!(&*state, SockState::Closed) {
        return Err("closed");
    }
    with_host_socket(&state, |socket| operation(socket.as_fd())).map_err(|error| io_reason(&error))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_read_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: Result<socket_ioctl::SelectedIoctlRead, &'static str>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let result = match result {
            Ok(value) => socket_ioctl::selected_build_ioctl_read(builder, value)?,
            Err(reason) => {
                let error = builder.atom(Atom::known("error"))?;
                let reason = builder.atom(Atom::known(reason))?;
                builder.tuple(&[error, reason])?
            }
        };
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_map(args: BifArgs<'_>) -> Result<RegionSetBoundedMapProjection, ExceptionSpec> {
    match args.with_term_ref(3, |value| value.bounded_map_pairs(65_536, 8)) {
        Ok(Ok(map)) => Ok(map),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_map_value<'a>(
    pairs: &'a [(LexicalBoundedMapField, LexicalBoundedMapField)],
    name: &str,
) -> Option<&'a LexicalBoundedMapField> {
    pairs.iter().find_map(|(key, value)| match key {
        LexicalBoundedMapField::Atom(atom) if atom.as_str() == name => Some(value),
        _ => None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_sockaddr(
    pairs: &[(LexicalBoundedMapField, LexicalBoundedMapField)],
) -> Option<[u8; 16]> {
    let family = selected_ioctl_map_value(pairs, "family")?;
    let mut raw = [0_u8; 16];
    let (family_number, native_family) = match family {
        LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
            "inet" => (libc::AF_INET, false),
            "inet6" => (libc::AF_INET6, false),
            "local" => (libc::AF_UNIX, false),
            "unspec" => (libc::AF_UNSPEC, true),
            _ => return None,
        },
        // esock_decode_domain returns the native path for an integer family,
        // even when its number names a known atom-backed family.
        LexicalBoundedMapField::Small(number) => (i32::try_from(*number).ok()?, true),
        _ => return None,
    };
    raw[..2].copy_from_slice(&(family_number as u16).to_ne_bytes());
    match (native_family, family_number) {
        (false, libc::AF_INET) => {
            let LexicalBoundedMapField::Small(port) = selected_ioctl_map_value(pairs, "port")?
            else {
                return None;
            };
            raw[2..4].copy_from_slice(&(i32::try_from(*port).ok()? as u16).to_be_bytes());
            let address = selected_ioctl_map_value(pairs, "addr")?;
            match address {
                LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
                    "any" => {}
                    "loopback" => raw[4..8].copy_from_slice(&[127, 0, 0, 1]),
                    "broadcast" => raw[4..8].fill(255),
                    _ => return None,
                },
                LexicalBoundedMapField::SmallTuple(octets) if octets.len() == 4 => {
                    for (destination, octet) in raw[4..8].iter_mut().zip(octets.iter()) {
                        *destination = u8::try_from(*octet).ok()?;
                    }
                }
                _ => return None,
            }
        }
        (false, libc::AF_INET6) => {
            let LexicalBoundedMapField::Small(port) = selected_ioctl_map_value(pairs, "port")?
            else {
                return None;
            };
            raw[2..4].copy_from_slice(&(i32::try_from(*port).ok()? as u16).to_be_bytes());
            let LexicalBoundedMapField::Small(flowinfo) =
                selected_ioctl_map_value(pairs, "flowinfo")?
            else {
                return None;
            };
            raw[4..8].copy_from_slice(&u32::try_from(*flowinfo).ok()?.to_ne_bytes());
            let LexicalBoundedMapField::Small(scope_id) =
                selected_ioctl_map_value(pairs, "scope_id")?
            else {
                return None;
            };
            u32::try_from(*scope_id).ok()?;
            match selected_ioctl_map_value(pairs, "addr")? {
                LexicalBoundedMapField::Atom(atom)
                    if matches!(atom.as_str(), "any" | "loopback") =>
                {
                    // The first half of both addresses is zero. The trailing
                    // loopback byte falls outside Linux ifreq's sockaddr field.
                }
                LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 8 => {
                    for (index, part) in parts.iter().take(4).enumerate() {
                        raw[8 + 2 * index..10 + 2 * index]
                            .copy_from_slice(&u16::try_from(*part).ok()?.to_be_bytes());
                    }
                    if parts
                        .iter()
                        .skip(4)
                        .any(|part| u16::try_from(*part).is_err())
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        (false, libc::AF_UNIX) => {
            let LexicalBoundedMapField::Binary(path) = selected_ioctl_map_value(pairs, "path")?
            else {
                return None;
            };
            if path.len() > 108 || path.is_empty() {
                return None;
            }
            raw[2..2 + path.len().min(14)].copy_from_slice(&path[..path.len().min(14)]);
        }
        _ => {
            let LexicalBoundedMapField::Binary(address) = selected_ioctl_map_value(pairs, "addr")?
            else {
                return None;
            };
            // OTP's ESockAddress union is sockaddr_storage (128 bytes) on
            // Linux, with a two-byte family before sa_data.
            if address.len() > 126 {
                return None;
            }
            raw[2..2 + address.len().min(14)].copy_from_slice(&address[..address.len().min(14)]);
        }
    }
    Some(raw)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_flag_changes(args: BifArgs<'_>) -> Result<Vec<(i32, bool)>, ExceptionSpec> {
    let RegionSetBoundedMapProjection::Pairs(mut pairs) = selected_ioctl_map(args)? else {
        return Err(ExceptionSpec::Badarg);
    };
    // OTP's map iterator visits keys in term order. Flag masks can overlap,
    // so applying them in insertion or HAMT order would change the result.
    pairs.sort_by_key(|(key, _)| match key {
        LexicalBoundedMapField::Small(number) => *number,
        _ => i64::MIN,
    });
    let mut changes = Vec::new();
    changes
        .try_reserve_exact(pairs.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for (key, value) in pairs {
        let LexicalBoundedMapField::Small(mask) = key else {
            return Err(ExceptionSpec::Badarg);
        };
        let mask = i32::try_from(mask).map_err(|_| ExceptionSpec::Badarg)?;
        changes.push((
            mask,
            matches!(value, LexicalBoundedMapField::Atom(atom) if atom.as_str() == "true"),
        ));
    }
    Ok(changes)
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedIoctlWriteResult {
    Ok,
    Error(&'static str),
    Invalid(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_ioctl_write_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    result: SelectedIoctlWriteResult,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let result = match result {
            SelectedIoctlWriteResult::Ok => builder.atom(Atom::known("ok"))?,
            SelectedIoctlWriteResult::Error(reason) => {
                let error = builder.atom(Atom::known("error"))?;
                let reason = builder.atom(Atom::known(reason))?;
                builder.tuple(&[error, reason])?
            }
            SelectedIoctlWriteResult::Invalid(kind) => {
                let error = builder.atom(Atom::known("error"))?;
                let invalid = builder.atom(Atom::known("invalid"))?;
                let kind = builder.atom(Atom::known(kind))?;
                let detail = builder.tuple(&[invalid, kind])?;
                builder.tuple(&[error, detail])?
            }
        };
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_ioctl", arity = 2, cost = 10)]
pub fn bif_ps_nif_ioctl_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let request = match selected_ioctl_request(args, &[IoctlShape::Nullary]) {
        Ok(request) => request,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = match selected_ioctl_slot(args) {
        Ok(Some(slot)) => slot,
        Ok(None) => return selected_ioctl_read_terminal(call, args, Err("closed")),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (name, code) = match request {
        SelectedIoctlRequest::Known(name, code) => (name, code),
        SelectedIoctlRequest::Unsupported => {
            return selected_ioctl_read_terminal(call, args, Err("enotsup"));
        }
    };
    let result = selected_ioctl_fd(&slot, |fd| {
        socket_ioctl::selected_ioctl_nullary(fd, name, code)
    });
    selected_ioctl_read_terminal(call, args, result)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_ioctl", arity = 3, cost = 10)]
pub fn bif_ps_nif_ioctl_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let request = match selected_ioctl_request(args, &[IoctlShape::Index, IoctlShape::Name]) {
        Ok(request) => request,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = match selected_ioctl_slot(args) {
        Ok(Some(slot)) => slot,
        Ok(None) => return selected_ioctl_read_terminal(call, args, Err("closed")),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (name, code) = match request {
        SelectedIoctlRequest::Known(name, code) => (name, code),
        SelectedIoctlRequest::Unsupported => {
            return selected_ioctl_read_terminal(call, args, Err("enotsup"));
        }
    };
    let result = if name == "gifname" {
        let index = match args.with_term_ref(2, |value| value.as_small()) {
            Ok(Some(value)) => match i32::try_from(value) {
                Ok(value) => value,
                Err(_) => return selected_socket_raise(call, ExceptionSpec::Badarg),
            },
            Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
            Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        };
        selected_ioctl_fd(&slot, |fd| {
            socket_ioctl::selected_ioctl_by_index(fd, code, index)
        })
    } else {
        let interface = match args.with_term_ref(2, selected_ioctl_interface_name) {
            Ok(Ok(value)) => value,
            Ok(Err(exception)) => return selected_socket_raise(call, exception),
            Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        };
        selected_ioctl_fd(&slot, |fd| {
            socket_ioctl::selected_ioctl_by_name(fd, name, code, &interface)
        })
    };
    selected_ioctl_read_terminal(call, args, result)
}

/// OTP's public `prim_socket:ioctl/4` supplies a numeric request and, for
/// `sifflags`, an already encoded numeric-key flag map to this private NIF.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "nif_ioctl", arity = 4, cost = 10)]
pub fn bif_ps_nif_ioctl_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let request = match selected_ioctl_request(args, &[IoctlShape::Set]) {
        Ok(request) => request,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = match selected_ioctl_slot(args) {
        Ok(Some(slot)) => slot,
        Ok(None) => {
            return selected_ioctl_write_terminal(
                call,
                args,
                SelectedIoctlWriteResult::Error("closed"),
            );
        }
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let (name, code) = match request {
        SelectedIoctlRequest::Known(name, code) => (name, code),
        SelectedIoctlRequest::Unsupported => {
            return selected_ioctl_write_terminal(
                call,
                args,
                SelectedIoctlWriteResult::Error("enotsup"),
            );
        }
    };
    let interface = match args.with_term_ref(2, selected_ioctl_interface_name) {
        Ok(Ok(interface)) => interface,
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };

    if name == "sifflags" {
        // Pinned OTP reads current flags before it inspects the flag map.
        // The slot lock spans both syscalls and the lexical owner borrow.
        let result = selected_ioctl_fd(&slot, |fd| {
            socket_ioctl::selected_ioctl_set_flags(fd, code, &interface, || {
                selected_ioctl_flag_changes(args)
            })
        });
        return match result {
            Ok(Ok(())) => selected_ioctl_write_terminal(call, args, SelectedIoctlWriteResult::Ok),
            Ok(Err(exception)) => selected_socket_raise(call, exception),
            Err(reason) => {
                selected_ioctl_write_terminal(call, args, SelectedIoctlWriteResult::Error(reason))
            }
        };
    }

    let value = match name {
        "sifmtu" | "siftxqlen" => {
            let integer = match args.with_term_ref(3, |value| value.as_small()) {
                Ok(Some(integer)) => i32::try_from(integer).ok(),
                Ok(None) => None,
                Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
            let Some(integer) = integer else {
                return selected_ioctl_write_terminal(
                    call,
                    args,
                    SelectedIoctlWriteResult::Invalid(if name == "sifmtu" {
                        "mtu"
                    } else {
                        "txqlen"
                    }),
                );
            };
            socket_ioctl::SelectedIoctlWrite::Integer(integer)
        }
        _ => {
            let map = match selected_ioctl_map(args) {
                Ok(map) => map,
                Err(exception) => return selected_socket_raise(call, exception),
            };
            let Some(address) = (match map {
                RegionSetBoundedMapProjection::Pairs(pairs) => selected_ioctl_sockaddr(&pairs),
                RegionSetBoundedMapProjection::NotMap
                | RegionSetBoundedMapProjection::Limit { .. } => None,
            }) else {
                return selected_ioctl_write_terminal(
                    call,
                    args,
                    SelectedIoctlWriteResult::Invalid("sockaddr"),
                );
            };
            socket_ioctl::SelectedIoctlWrite::Sockaddr(address)
        }
    };
    let result = selected_ioctl_fd(&slot, |fd| {
        socket_ioctl::selected_ioctl_set(fd, code, &interface, value)
    });
    selected_ioctl_write_terminal(
        call,
        args,
        match result {
            Ok(()) => SelectedIoctlWriteResult::Ok,
            Err(reason) => SelectedIoctlWriteResult::Error(reason),
        },
    )
}

// ---------------------------------------------------------------------------
// prim_socket:info/0,1
// ---------------------------------------------------------------------------

/// `prim_socket:use_registry(Boolean) -> ok`
///
/// Set the per-VM default for future modern sockets. Existing descriptors keep
/// their current participation state, matching OTP's global command.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "use_registry", arity = 1, cost = 2)]
pub fn bif_ps_use_registry_1(value: Term) -> Result<Term, Exception> {
    let enabled = match atom_name(&value) {
        Some("true") => true,
        Some("false") => false,
        _ => return Err(Exception::function_clause_no_interner()),
    };
    current_prim_socket_registry()
        .ok_or_else(Exception::system_limit_no_interner)?
        .default_use_registry
        .store(enabled, Ordering::Release);
    Ok(ok())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_socket_count<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    count: u64,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match i64::try_from(count) {
        Ok(count) => builder.signed_integer(count),
        Err(_) => builder.bigint(num_bigint::BigInt::from(count)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_global_counters_info<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    counters: &GlobalSocketCounters,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let num_cnt_bits = builder.small(64)?;
    let num_dinet = selected_socket_count(builder, counters.num_dinet)?;
    let num_dinet6 = selected_socket_count(builder, counters.num_dinet6)?;
    let num_dlocal = selected_socket_count(builder, counters.num_dlocal)?;
    let num_pip = selected_socket_count(builder, counters.num_pip)?;
    let num_psctp = selected_socket_count(builder, counters.num_psctp)?;
    let num_ptcp = selected_socket_count(builder, counters.num_ptcp)?;
    let num_pudp = selected_socket_count(builder, counters.num_pudp)?;
    let num_sockets = selected_socket_count(builder, counters.num_sockets)?;
    let num_tdgrams = selected_socket_count(builder, counters.num_tdgrams)?;
    let num_tseqpkgs = selected_socket_count(builder, counters.num_tseqpkgs)?;
    let num_tstreams = selected_socket_count(builder, counters.num_tstreams)?;
    builder.ordered_atom_map(&[
        (Atom::known("num_cnt_bits"), num_cnt_bits),
        (Atom::known("num_dinet"), num_dinet),
        (Atom::known("num_dinet6"), num_dinet6),
        (Atom::known("num_dlocal"), num_dlocal),
        (Atom::known("num_pip"), num_pip),
        (Atom::known("num_psctp"), num_psctp),
        (Atom::known("num_ptcp"), num_ptcp),
        (Atom::known("num_pudp"), num_pudp),
        (Atom::known("num_sockets"), num_sockets),
        (Atom::known("num_tdgrams"), num_tdgrams),
        (Atom::known("num_tseqpkgs"), num_tseqpkgs),
        (Atom::known("num_tstreams"), num_tstreams),
    ])
}

fn host_iov_max() -> i64 {
    nix::unistd::sysconf(nix::unistd::SysconfVar::IOV_MAX)
        .ok()
        .flatten()
        .filter(|limit| *limit >= 0)
        .unwrap_or(0)
}

/// `prim_socket:info() -> info()`
///
/// Report OTP's global host-information shape and a consistent snapshot of
/// the current VM's live modern sockets. The registry toggle is the per-VM
/// default used by subsequent opens. DREAM does not expose extended-error
/// payloads or use separate I/O worker threads, so those implementation
/// toggles are truthfully `false`. The I/O backend name identifies the Tokio
/// reactor used by this host.
///
/// OTP: `erts/preloaded/src/prim_socket.erl` `info/0` and
/// `erts/emulator/nifs/common/prim_socket_nif.c` `esock_global_info`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "info", arity = 0, cost = 5)]
pub fn bif_ps_info_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let counters = registry.global_counters();
    let use_registry = registry.default_use_registry.load(Ordering::Acquire);
    let iov_max = host_iov_max();
    call.return_built(args, &[], move |builder| {
        let counters = selected_global_counters_info(builder, &counters)?;
        let name = builder.atom(Atom::known("tokio"))?;
        // This is the linked libsctp helper capability, not socket(sctp).
        let sctp = builder.atom(Atom::known("undefined"))?;
        let io_backend = builder
            .ordered_atom_map(&[(Atom::known("name"), name), (Atom::known("sctp"), sctp)])?;
        let false_atom = builder.atom(Atom::known("false"))?;
        let use_registry =
            builder.atom(Atom::known(if use_registry { "true" } else { "false" }))?;
        let iov_max = builder.signed_integer(iov_max)?;
        let info = builder.ordered_atom_map(&[
            (Atom::known("counters"), counters),
            (Atom::known("debug"), false_atom),
            (Atom::known("eei"), false_atom),
            (Atom::known("io_backend"), io_backend),
            (Atom::known("iov_max"), iov_max),
            (Atom::known("iow"), false_atom),
            (Atom::known("socket_debug"), false_atom),
            (Atom::known("use_registry"), use_registry),
        ])?;
        builder.select(info)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_list(names: &[&str]) -> Term {
    names
        .iter()
        .rev()
        .fold(Term::nil(), |tail, name| Term::cons(atom(name), tail))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn protocol_info_term(protocol: i32) -> Term {
    match protocol {
        libc::IPPROTO_IP => atom("ip"),
        libc::IPPROTO_IPV6 => atom("ipv6"),
        libc::IPPROTO_TCP => atom("tcp"),
        libc::IPPROTO_UDP => atom("udp"),
        IPPROTO_SCTP => atom("sctp"),
        other => Term::from(other as i64),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn counters_info_term(counters: &SocketCounters) -> Term {
    let value = |n: u64| Term::from(n as i64);
    Term::map_from_pairs(vec![
        (atom("read_byte"), value(counters.read_byte)),
        (atom("read_fails"), value(counters.read_fails)),
        (atom("read_pkg"), value(counters.read_pkg)),
        (atom("read_pkg_max"), value(counters.read_pkg_max)),
        (atom("read_tries"), value(counters.read_tries)),
        (atom("read_waits"), value(counters.read_waits)),
        (atom("write_byte"), value(counters.write_byte)),
        (atom("write_fails"), value(counters.write_fails)),
        (atom("write_pkg"), value(counters.write_pkg)),
        (atom("write_pkg_max"), value(counters.write_pkg_max)),
        (atom("write_tries"), value(counters.write_tries)),
        (atom("write_waits"), value(counters.write_waits)),
        (atom("acc_success"), value(counters.acc_success)),
        (atom("acc_fails"), value(counters.acc_fails)),
        (atom("acc_tries"), value(counters.acc_tries)),
        (atom("acc_waits"), value(counters.acc_waits)),
    ])
}

/// Build the `socket:info/1` map for a retained closed-socket snapshot.
///
/// Mirrors the live-socket map's shape with the closed-state values OTP reports:
/// `owner => undefined`, read/write states ending in `[closing, closed]`, and
/// the final counter snapshot. `bound` adds the `bound` read state, as it does
/// on a live descriptor.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn closed_info_map(info: &ClosedInfo) -> Term {
    let rstates = if info.bound {
        atom_list(&["bound", "closing", "closed"])
    } else {
        atom_list(&["closing", "closed"])
    };
    Term::map_from_pairs(vec![
        (
            atom("domain"),
            atom(match info.domain {
                SockDomain::Inet => "inet",
                SockDomain::Inet6 => "inet6",
                SockDomain::Local => "local",
            }),
        ),
        (atom("type"), atom(info.typ.name())),
        (atom("protocol"), protocol_info_term(info.protocol)),
        (atom("owner"), atom("undefined")),
        (atom("rstates"), rstates),
        (atom("wstates"), atom_list(&["closing", "closed"])),
        (atom("ctype"), info.origin.ctype()),
        (atom("counters"), counters_info_term(&info.counters)),
        (atom("num_readers"), Term::from(0i64)),
        (atom("num_writers"), Term::from(0i64)),
        (atom("num_acceptors"), Term::from(0i64)),
    ])
}

/// `prim_socket:info(SockRef) -> socket_info()`
///
/// Return the live socket descriptor metadata exposed by OTP's esock NIF:
/// identity, controlling process, read/write lifecycle states, operation
/// counters, and current waiter counts. The native intercept returns the
/// decoded protocol atom because it bypasses `prim_socket.erl`'s numeric-to-name
/// post-processing.
///
/// OTP: `erts/preloaded/src/prim_socket.erl` `info/1` and
/// `erts/emulator/nifs/common/prim_socket_nif.c` `esock_socket_info`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "info", arity = 1, cost = 5)]
pub fn bif_ps_info_1(sref: Term) -> Result<Term, Exception> {
    let registry =
        current_prim_socket_registry().ok_or_else(Exception::system_limit_no_interner)?;
    let Some(slot) = get_slot(&sref) else {
        // A closed handle whose snapshot is still retained reports OTP's
        // closed-state map; any other unknown ref is `badarg`.
        if let Some(key) = ref_key_in(&registry, &sref)
            && let Some(info) = registry.closed_info(&key)
        {
            return Ok(closed_info_map(&info));
        }
        return Err(Exception::badarg_no_interner());
    };

    let (rstates, wstates) = {
        let state = slot.state.lock().expect("slot lock");
        let bound = slot.bound.load(Ordering::Acquire);
        match &*state {
            SockState::Raw(_) => (
                if bound {
                    atom_list(&["bound"])
                } else {
                    Term::nil()
                },
                Term::nil(),
            ),
            SockState::Listener(_) => (atom_list(&["bound", "listening"]), Term::nil()),
            SockState::Stream(_) => (Term::nil(), atom_list(&["connected"])),
            SockState::Udp(socket) => (
                match (bound, slot.listening.load(Ordering::Acquire)) {
                    (true, true) => atom_list(&["bound", "listening"]),
                    (true, false) => atom_list(&["bound"]),
                    (false, true) => atom_list(&["listening"]),
                    (false, false) => Term::nil(),
                },
                // A `connect(2)` on a datagram descriptor records a default
                // peer, which OTP reports as a `connected` write state. The
                // host is the authority: `getpeername(2)` answers `ENOTCONN`
                // until the peer is recorded.
                if socket2::SockRef::from(socket.as_ref()).peer_addr().is_ok() {
                    atom_list(&["connected"])
                } else {
                    Term::nil()
                },
            ),
            SockState::Connecting(_) => (Term::nil(), atom_list(&["connecting"])),
            SockState::Closed => (
                if bound {
                    atom_list(&["bound", "closing", "closed"])
                } else {
                    atom_list(&["closing", "closed"])
                },
                atom_list(&["closing", "closed"]),
            ),
        }
    };
    let owner = slot
        .owner()
        .map(Term::pid)
        .unwrap_or_else(|| atom("undefined"));
    let counters = slot
        .counters
        .lock()
        .expect("socket counters poisoned")
        .clone();
    let num_readers = slot
        .pending_recv
        .lock()
        .expect("pending select poisoned")
        .len() as i64;
    let num_writers = slot
        .pending_send
        .lock()
        .expect("pending select poisoned")
        .len() as i64;
    let num_acceptors = slot
        .pending_accept
        .lock()
        .expect("pending select poisoned")
        .len() as i64;

    Ok(Term::map_from_pairs(vec![
        (
            atom("domain"),
            atom(match slot.domain {
                SockDomain::Inet => "inet",
                SockDomain::Inet6 => "inet6",
                SockDomain::Local => "local",
            }),
        ),
        (atom("type"), atom(slot.typ.name())),
        (atom("protocol"), protocol_info_term(slot.protocol)),
        (atom("owner"), owner),
        (atom("rstates"), rstates),
        (atom("wstates"), wstates),
        (atom("ctype"), slot.origin.ctype()),
        (atom("counters"), counters_info_term(&counters)),
        (atom("num_readers"), Term::from(num_readers)),
        (atom("num_writers"), Term::from(num_writers)),
        (atom("num_acceptors"), Term::from(num_acceptors)),
    ]))
}

// ---------------------------------------------------------------------------
// prim_socket:setopt/3, getopt/2
// ---------------------------------------------------------------------------

/// `esock_decode_bool`: an `otp`-level boolean takes only `true` or `false`.
/// An integer is `{invalid, value}`, not a truthiness test.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_bool(value: &Term) -> Option<bool> {
    match atom_name(value) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

/// `esock_decode_bufsz` (`socket_util.c`): the atom `default`, or a positive
/// integer that fits an `unsigned long`. Zero and negatives fail `GET_ULONG`
/// and are rejected, and so is every other term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_bufsz(value: &Term, default: usize) -> Option<usize> {
    match value.view() {
        ReprView::Int(n) if n > 0 => usize::try_from(n).ok(),
        _ if atom_name(value) == Some("default") => Some(default),
        _ => None,
    }
}

/// `{otp, rcvbuf}`: `default | pos_integer() | {Reads, default | pos_integer()}`
/// decoded into `descP->rNum` and `descP->rBufSz`.
///
/// OTP: `esock_setopt_otp_rcvbuf`. `Reads` goes through `GET_UINT` and must be
/// non-zero; the bare form leaves `rNum` at zero, which is what makes `getopt`
/// answer with a bare size rather than a pair.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_rcvbuf(value: &Term) -> Option<(u32, usize)> {
    if let Some(size) = otp_bufsz(value, OTP_RECV_BUFFER_SIZE_DEFAULT) {
        return Some((0, size));
    }
    let ReprView::Tuple(elements) = value.view() else {
        return None;
    };
    if elements.len() != 2 {
        return None;
    }
    let reads = match elements[0].view() {
        ReprView::Int(n) => u32::try_from(n).ok().filter(|n| *n != 0)?,
        _ => return None,
    };
    Some((
        reads,
        otp_bufsz(&elements[1], OTP_RECV_BUFFER_SIZE_DEFAULT)?,
    ))
}

/// The result of an `otp`-level `setopt`, before it is wrapped in the option
/// and value `prim_socket.erl` names in the error.
enum OtpSet {
    Ok,
    /// `esock_make_invalid(env, esock_atom_value)`, which `setopt_common`
    /// renders as `{invalid, {socket_option, Option, Value}}`.
    InvalidValue,
    /// `esock_make_error_invalid(env, esock_atom_not_owner)`. The NIF builds
    /// this error whole, so it is not re-wrapped.
    NotOwner,
}

/// Apply one `otp`-level option to the descriptor.
///
/// OTP: `esock_setopt_otp` in `erts/emulator/nifs/common/prim_socket_nif.c`.
/// Every handler there checks the descriptor is open first, which the caller
/// has already done; `controlling_process` and `meta` then require the caller
/// to be the current controlling process.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_setopt(slot: &Arc<Slot>, name: &str, value: &Term) -> OtpSet {
    let caller = async_bif::owning_pid_attribution();
    match name {
        "controlling_process" => {
            if !slot.is_owner(caller.as_ref()) {
                return OtpSet::NotOwner;
            }
            // `GET_LPID`: a local pid, which is also the only shape
            // `close_owned_by` can reclaim a descriptor for.
            let ReprView::Pid(pid) = value.view() else {
                return OtpSet::InvalidValue;
            };
            let Some(registry) = current_prim_socket_registry() else {
                return OtpSet::InvalidValue;
            };
            if pid.local_parts(&registry.identity_domain).is_none() {
                return OtpSet::InvalidValue;
            }
            *slot.owner.lock().expect("socket owner poisoned") = Some((*pid).clone());
            OtpSet::Ok
        }
        "meta" => {
            if !slot.is_owner(caller.as_ref()) {
                return OtpSet::NotOwner;
            }
            slot.otp.lock().expect("socket otp options poisoned").meta =
                Some(OffHeapTerm::detach(value));
            OtpSet::Ok
        }
        "debug" | "iow" | "select_read" => {
            let Some(flag) = otp_bool(value) else {
                return OtpSet::InvalidValue;
            };
            let mut otp = slot.otp.lock().expect("socket otp options poisoned");
            match name {
                "debug" => otp.debug = flag,
                "iow" => otp.iow = flag,
                _ => otp.select_read = flag,
            }
            OtpSet::Ok
        }
        "rcvbuf" => {
            let Some((reads, size)) = otp_rcvbuf(value) else {
                return OtpSet::InvalidValue;
            };
            let mut otp = slot.otp.lock().expect("socket otp options poisoned");
            otp.rnum = reads;
            otp.rbufsz = size;
            OtpSet::Ok
        }
        "rcvctrlbuf" | "sndctrlbuf" => {
            let default = if name == "rcvctrlbuf" {
                OTP_RECV_CTRL_BUFFER_SIZE_DEFAULT
            } else {
                OTP_SEND_CTRL_BUFFER_SIZE_DEFAULT
            };
            let Some(size) = otp_bufsz(value, default) else {
                return OtpSet::InvalidValue;
            };
            let mut otp = slot.otp.lock().expect("socket otp options poisoned");
            if name == "rcvctrlbuf" {
                otp.rctrlsz = size;
            } else {
                otp.wctrlsz = size;
            }
            OtpSet::Ok
        }
        _ => unreachable!("guarded by the caller's match"),
    }
}

/// Read one `otp`-level option off the descriptor.
///
/// OTP: `esock_getopt_otp`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_getopt(slot: &Arc<Slot>, name: &str) -> Term {
    let otp = slot.otp.lock().expect("socket otp options poisoned");
    let boolean = |flag: bool| ok_tuple(atom(if flag { "true" } else { "false" }));
    match name {
        "debug" => boolean(otp.debug),
        "iow" => boolean(otp.iow),
        "select_read" => boolean(otp.select_read),
        "meta" => ok_tuple(
            otp.meta
                .as_ref()
                .map_or_else(|| atom("undefined"), |meta| meta.as_term().clone()),
        ),
        "rcvbuf" => ok_tuple(if otp.rnum == 0 {
            Term::from(otp.rbufsz as i64)
        } else {
            Term::tuple2(
                Term::from(i64::from(otp.rnum)),
                Term::from(otp.rbufsz as i64),
            )
        }),
        "rcvctrlbuf" => ok_tuple(Term::from(otp.rctrlsz as i64)),
        "sndctrlbuf" => ok_tuple(Term::from(otp.wctrlsz as i64)),
        "controlling_process" => {
            drop(otp);
            slot.owner()
                .map_or_else(|| err_atom("closed"), |pid| ok_tuple(Term::pid(pid)))
        }
        _ => unreachable!("guarded by the caller's match"),
    }
}

/// `{otp, domain}` and `{otp, fd}` are read-only *internal* options: they are
/// in `esock_getopt_otp`'s switch and not in `esock_setopt_otp`'s, so a write
/// falls through to `esock_raise_invalid`, which raises rather than returning
/// an error. The numbers are `prim_socket.erl`'s `?ESOCK_OPT_OTP_DOMAIN` and
/// `?ESOCK_OPT_OTP_FD`, because `enc_sockopt` has already replaced the name.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_setopt_read_only(name: &str) -> Exception {
    let number = if name == "domain" { 1999i64 } else { 1008 };
    Exception::error(Term::tuple(vec![
        atom("invalid"),
        Term::tuple(vec![atom("otp_socket_option"), Term::from(number)]),
    ]))
}

// ---------------------------------------------------------------------------
// The kernel option table
// ---------------------------------------------------------------------------

/// How a plain kernel option's value crosses the `setsockopt(2)` boundary.
///
/// OTP: the four value codecs the option tables in
/// `erts/emulator/nifs/common/prim_socket_nif.c` point at, `esock_setopt_*`
/// and `esock_getopt_*` for `bool_opt`, `int_opt`, `uint_opt`, and `str_opt`.
/// Anything with more structure than these keeps a handler of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OptShape {
    /// `esock_decode_bool` and `esock_encode_bool` over a `c_int` 0/1. Only
    /// the atoms `true` and `false`; an integer is `{invalid, value}`.
    Bool,
    /// A `c_int`, as `GET_INT` accepts it.
    Int,
    /// An `unsigned int`, as `GET_UINT` accepts it. `TCP_USER_TIMEOUT` is the
    /// only option OTP reads this way.
    Uint,
    /// A NUL-padded string of at most `max - 1` bytes, written from a charlist
    /// or a binary and read back as a charlist. `strip_nul` drops a trailing
    /// NUL the kernel reported, which OTP does for `TCP_CONGESTION` and not
    /// for `SO_BINDTODEVICE`.
    Str { max: usize, strip_nul: bool },
}

/// Whether the kernel option can be written, read, or both.
///
/// A `NULL` setter or getter in OTP's table is `{invalid, {socket_option, _}}`
/// from `esock_setopt` / `esock_getopt`, distinct from the option being
/// unknown, and distinct again from the kernel refusing the call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OptAccess {
    ReadWrite,
    ReadOnly,
}

/// One kernel socket option DREAM carries to and from `setsockopt(2)` without
/// interpreting its value.
///
/// The table is the implementation *and* the capability answer: `supports/1,2`
/// and `is_supported/2` read it, so an option cannot be hosted without being
/// advertised or advertised without being hosted. The per-option `match` arm
/// this replaces let that pair drift.
struct PlainOpt {
    name: &'static str,
    sys_level: libc::c_int,
    sys_opt: libc::c_int,
    shape: OptShape,
    access: OptAccess,
    /// Whether this target has the option at all. A `false` row is invisible
    /// to both the lookup and the capability answer, which is how OTP's own
    /// `#ifdef`-guarded entries behave.
    hosted: bool,
    /// Whether the capability queries name it. `prim_socket.erl` serves
    /// `{socket, peek_off}` and reports it *unsupported* on every host, so
    /// hosting and advertising are separate facts.
    advertised: bool,
}

/// Build one `PlainOpt` row.
macro_rules! plain_opt {
    ($name:literal, $level:expr, $opt:expr, $shape:expr) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadWrite,
            hosted: true,
            advertised: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, read_only) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadOnly,
            hosted: true,
            advertised: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, hosted = $hosted:expr) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadWrite,
            hosted: $hosted,
            advertised: true,
        }
    };
    ($name:literal, $level:expr, $opt:expr, $shape:expr, unadvertised) => {
        PlainOpt {
            name: $name,
            sys_level: $level,
            sys_opt: $opt,
            shape: $shape,
            access: OptAccess::ReadWrite,
            hosted: true,
            advertised: false,
        }
    };
}

/// Whether this target exposes `SO_REUSEPORT`, which OTP guards the same way.
const REUSEPORT_HOSTED: bool = cfg!(all(
    unix,
    not(any(
        target_os = "solaris",
        target_os = "illumos",
        target_os = "cygwin"
    ))
));

/// `SOL_SOCKET` options with a plain value.
const PLAIN_SOCKET_OPTIONS: &[PlainOpt] = &[
    plain_opt!(
        "acceptconn",
        libc::SOL_SOCKET,
        libc::SO_ACCEPTCONN,
        OptShape::Bool
    ),
    plain_opt!(
        "bindtodevice",
        libc::SOL_SOCKET,
        libc::SO_BINDTODEVICE,
        OptShape::Str {
            max: libc::IFNAMSIZ,
            strip_nul: false
        }
    ),
    plain_opt!(
        "broadcast",
        libc::SOL_SOCKET,
        libc::SO_BROADCAST,
        OptShape::Bool
    ),
    // `SO_DEBUG` is an *integer* option on OTP, not a boolean one.
    plain_opt!("debug", libc::SOL_SOCKET, libc::SO_DEBUG, OptShape::Int),
    plain_opt!(
        "dontroute",
        libc::SOL_SOCKET,
        libc::SO_DONTROUTE,
        OptShape::Bool
    ),
    plain_opt!(
        "keepalive",
        libc::SOL_SOCKET,
        libc::SO_KEEPALIVE,
        OptShape::Bool
    ),
    plain_opt!(
        "oobinline",
        libc::SOL_SOCKET,
        libc::SO_OOBINLINE,
        OptShape::Bool
    ),
    plain_opt!(
        "passcred",
        libc::SOL_SOCKET,
        libc::SO_PASSCRED,
        OptShape::Bool
    ),
    // Served, but reported unsupported: `prim_socket.erl`'s
    // `is_supported_option({socket, peek_off}, _)` answers `false` on every
    // host, because `recv` with the `peek` flag can loop forever while a peek
    // offset is set. The option itself still reads and writes.
    plain_opt!(
        "peek_off",
        libc::SOL_SOCKET,
        libc::SO_PEEK_OFF,
        OptShape::Int,
        unadvertised
    ),
    plain_opt!(
        "priority",
        libc::SOL_SOCKET,
        libc::SO_PRIORITY,
        OptShape::Int
    ),
    plain_opt!("rcvbuf", libc::SOL_SOCKET, libc::SO_RCVBUF, OptShape::Int),
    plain_opt!(
        "rcvlowat",
        libc::SOL_SOCKET,
        libc::SO_RCVLOWAT,
        OptShape::Int
    ),
    plain_opt!(
        "reuseaddr",
        libc::SOL_SOCKET,
        libc::SO_REUSEADDR,
        OptShape::Bool
    ),
    plain_opt!(
        "reuseport",
        libc::SOL_SOCKET,
        libc::SO_REUSEPORT,
        OptShape::Bool,
        hosted = REUSEPORT_HOSTED
    ),
    plain_opt!("sndbuf", libc::SOL_SOCKET, libc::SO_SNDBUF, OptShape::Int),
    plain_opt!(
        "sndlowat",
        libc::SOL_SOCKET,
        libc::SO_SNDLOWAT,
        OptShape::Int
    ),
    plain_opt!(
        "timestamp",
        libc::SOL_SOCKET,
        libc::SO_TIMESTAMP,
        OptShape::Bool
    ),
    plain_opt!(
        "timestampns",
        libc::SOL_SOCKET,
        libc::SO_TIMESTAMPNS,
        OptShape::Bool
    ),
];

/// `IPPROTO_IP` options with a plain value.
const PLAIN_IP_OPTIONS: &[PlainOpt] = &[
    plain_opt!(
        "freebind",
        libc::IPPROTO_IP,
        libc::IP_FREEBIND,
        OptShape::Bool
    ),
    plain_opt!(
        "hdrincl",
        libc::IPPROTO_IP,
        libc::IP_HDRINCL,
        OptShape::Bool
    ),
    plain_opt!("minttl", libc::IPPROTO_IP, libc::IP_MINTTL, OptShape::Int),
    plain_opt!(
        "mtu",
        libc::IPPROTO_IP,
        libc::IP_MTU,
        OptShape::Int,
        read_only
    ),
    plain_opt!(
        "multicast_all",
        libc::IPPROTO_IP,
        libc::IP_MULTICAST_ALL,
        OptShape::Bool
    ),
    plain_opt!(
        "multicast_loop",
        libc::IPPROTO_IP,
        libc::IP_MULTICAST_LOOP,
        OptShape::Bool
    ),
    plain_opt!(
        "multicast_ttl",
        libc::IPPROTO_IP,
        libc::IP_MULTICAST_TTL,
        OptShape::Int
    ),
    plain_opt!(
        "nodefrag",
        libc::IPPROTO_IP,
        libc::IP_NODEFRAG,
        OptShape::Bool
    ),
    plain_opt!(
        "pktinfo",
        libc::IPPROTO_IP,
        libc::IP_PKTINFO,
        OptShape::Bool
    ),
    plain_opt!(
        "recverr",
        libc::IPPROTO_IP,
        libc::IP_RECVERR,
        OptShape::Bool
    ),
    plain_opt!(
        "recvopts",
        libc::IPPROTO_IP,
        libc::IP_RECVOPTS,
        OptShape::Bool
    ),
    plain_opt!(
        "recvorigdstaddr",
        libc::IPPROTO_IP,
        libc::IP_RECVORIGDSTADDR,
        OptShape::Bool
    ),
    plain_opt!(
        "recvtos",
        libc::IPPROTO_IP,
        libc::IP_RECVTOS,
        OptShape::Bool
    ),
    plain_opt!(
        "recvttl",
        libc::IPPROTO_IP,
        libc::IP_RECVTTL,
        OptShape::Bool
    ),
    plain_opt!(
        "retopts",
        libc::IPPROTO_IP,
        libc::IP_RETOPTS,
        OptShape::Bool
    ),
    plain_opt!(
        "router_alert",
        libc::IPPROTO_IP,
        libc::IP_ROUTER_ALERT,
        OptShape::Int
    ),
    plain_opt!(
        "transparent",
        libc::IPPROTO_IP,
        libc::IP_TRANSPARENT,
        OptShape::Bool
    ),
    plain_opt!("ttl", libc::IPPROTO_IP, libc::IP_TTL, OptShape::Int),
];

/// `IPPROTO_IPV6` options with a plain value.
///
/// `unicast_hops` and `multicast_hops` are absent: their setter accepts the
/// atom `default` for the route default, which `esock_setopt_hops` decodes and
/// a plain integer codec cannot.
const PLAIN_IPV6_OPTIONS: &[PlainOpt] = &[
    plain_opt!(
        "authhdr",
        libc::IPPROTO_IPV6,
        libc::IPV6_AUTHHDR,
        OptShape::Bool
    ),
    plain_opt!(
        "dstopts",
        libc::IPPROTO_IPV6,
        libc::IPV6_DSTOPTS,
        OptShape::Bool
    ),
    plain_opt!(
        "flowinfo",
        libc::IPPROTO_IPV6,
        libc::IPV6_FLOWINFO,
        OptShape::Bool
    ),
    plain_opt!(
        "hoplimit",
        libc::IPPROTO_IPV6,
        libc::IPV6_HOPLIMIT,
        OptShape::Bool
    ),
    plain_opt!(
        "hopopts",
        libc::IPPROTO_IPV6,
        libc::IPV6_HOPOPTS,
        OptShape::Bool
    ),
    plain_opt!("mtu", libc::IPPROTO_IPV6, libc::IPV6_MTU, OptShape::Int),
    plain_opt!(
        "multicast_if",
        libc::IPPROTO_IPV6,
        libc::IPV6_MULTICAST_IF,
        OptShape::Int
    ),
    plain_opt!(
        "multicast_loop",
        libc::IPPROTO_IPV6,
        libc::IPV6_MULTICAST_LOOP,
        OptShape::Bool
    ),
    plain_opt!(
        "recverr",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVERR,
        OptShape::Bool
    ),
    plain_opt!(
        "recvhoplimit",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVHOPLIMIT,
        OptShape::Bool
    ),
    plain_opt!(
        "recvpktinfo",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVPKTINFO,
        OptShape::Bool
    ),
    plain_opt!(
        "recvtclass",
        libc::IPPROTO_IPV6,
        libc::IPV6_RECVTCLASS,
        OptShape::Bool
    ),
    plain_opt!(
        "router_alert",
        libc::IPPROTO_IPV6,
        libc::IPV6_ROUTER_ALERT,
        OptShape::Int
    ),
    plain_opt!(
        "rthdr",
        libc::IPPROTO_IPV6,
        libc::IPV6_RTHDR,
        OptShape::Bool
    ),
    plain_opt!(
        "tclass",
        libc::IPPROTO_IPV6,
        libc::IPV6_TCLASS,
        OptShape::Int
    ),
    plain_opt!(
        "v6only",
        libc::IPPROTO_IPV6,
        libc::IPV6_V6ONLY,
        OptShape::Bool
    ),
];

/// `IPPROTO_TCP` options with a plain value.
const PLAIN_TCP_OPTIONS: &[PlainOpt] = &[
    plain_opt!(
        "congestion",
        libc::IPPROTO_TCP,
        libc::TCP_CONGESTION,
        OptShape::Str {
            max: TCP_CONGESTION_NAME_MAX + 1,
            strip_nul: true
        }
    ),
    plain_opt!("cork", libc::IPPROTO_TCP, libc::TCP_CORK, OptShape::Bool),
    plain_opt!(
        "keepcnt",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPCNT,
        OptShape::Int
    ),
    plain_opt!(
        "keepidle",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPIDLE,
        OptShape::Int
    ),
    plain_opt!(
        "keepintvl",
        libc::IPPROTO_TCP,
        libc::TCP_KEEPINTVL,
        OptShape::Int
    ),
    plain_opt!("maxseg", libc::IPPROTO_TCP, libc::TCP_MAXSEG, OptShape::Int),
    plain_opt!(
        "nodelay",
        libc::IPPROTO_TCP,
        libc::TCP_NODELAY,
        OptShape::Bool
    ),
    plain_opt!(
        "user_timeout",
        libc::IPPROTO_TCP,
        libc::TCP_USER_TIMEOUT,
        OptShape::Uint
    ),
];

/// `IPPROTO_UDP` options with a plain value.
const PLAIN_UDP_OPTIONS: &[PlainOpt] = &[plain_opt!(
    "cork",
    libc::IPPROTO_UDP,
    libc::UDP_CORK,
    OptShape::Bool
)];

/// `TCP_CA_NAME_MAX`, which `libc` does not export.
///
/// OTP: `ESOCK_OPT_TCP_CONGESTION_NAME_MAX`, defined as `TCP_CA_NAME_MAX`
/// where the header provides it. Linux fixes it at 16 in
/// `include/uapi/linux/tcp.h`.
const TCP_CONGESTION_NAME_MAX: usize = 16;

/// Every option level the modern host serves, and the plain options at each.
///
/// The order is the one `socket:supports(options)` reports, and the same list
/// drives `supports/2` and `is_supported/2`.
const OPTION_LEVELS: &[(&str, &[PlainOpt])] = &[
    ("socket", PLAIN_SOCKET_OPTIONS),
    ("ip", PLAIN_IP_OPTIONS),
    ("ipv6", PLAIN_IPV6_OPTIONS),
    ("tcp", PLAIN_TCP_OPTIONS),
    ("udp", PLAIN_UDP_OPTIONS),
];

/// Options this host serves with a handler of its own because their value has
/// more structure than a boolean, an integer, or a string.
///
/// Kept beside [`OPTION_LEVELS`] rather than inside it so the capability
/// answer stays derived from the implementation: every name here has a real
/// `setopt`/`getopt` arm, and every name in the table has a kernel option.
/// `{ip, tos}` decodes OTP's native, legacy-map, and DSCP-atom forms, and its
/// handler carries the same target guard the constant does.
#[cfg(not(any(
    target_os = "fuchsia",
    target_os = "redox",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "haiku"
)))]
const STRUCTURED_IP_OPTIONS: &[&str] = &[
    "add_membership",
    "add_source_membership",
    "block_source",
    "drop_membership",
    "drop_source_membership",
    "msfilter",
    "mtu_discover",
    "multicast_if",
    "pktoptions",
    "tos",
    "unblock_source",
];
#[cfg(any(
    target_os = "fuchsia",
    target_os = "redox",
    target_os = "solaris",
    target_os = "illumos",
    target_os = "haiku"
))]
const STRUCTURED_IP_OPTIONS: &[&str] = &[
    "add_membership",
    "add_source_membership",
    "block_source",
    "drop_membership",
    "drop_source_membership",
    "msfilter",
    "mtu_discover",
    "multicast_if",
    "pktoptions",
    "unblock_source",
];

const STRUCTURED_OPTIONS: &[(&str, &[&str])] = &[
    ("socket", &["domain", "linger", "protocol", "type"]),
    ("ip", STRUCTURED_IP_OPTIONS),
    (
        "ipv6",
        &[
            "add_membership",
            "addrform",
            "drop_membership",
            "mtu_discover",
            "multicast_hops",
            "unicast_hops",
        ],
    ),
];

/// Look up a plain kernel option by its public level and name.
fn find_plain_option(level: &str, name: &str) -> Option<&'static PlainOpt> {
    OPTION_LEVELS
        .iter()
        .find(|(candidate, _)| *candidate == level)
        .and_then(|(_, options)| {
            options
                .iter()
                .find(|option| option.hosted && option.name == name)
        })
}

/// Every option name this host serves at `level`, in `socket:supports/2` order.
fn supported_option_names(level: &str) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = OPTION_LEVELS
        .iter()
        .find(|(candidate, _)| *candidate == level)
        .map(|(_, options)| {
            options
                .iter()
                .filter(|option| option.hosted && option.advertised)
                .map(|option| option.name)
                .collect()
        })
        .unwrap_or_default();
    if let Some((_, structured)) = STRUCTURED_OPTIONS
        .iter()
        .find(|(candidate, _)| *candidate == level)
    {
        names.extend_from_slice(structured);
    }
    names.sort_unstable();
    names
}

/// Encode a plain option value for `setsockopt(2)`.
///
/// `None` is OTP's `{invalid, value}`: the codecs reject anything their
/// `esock_decode_bool` / `GET_INT` / `GET_UINT` / `GET_STR` counterpart
/// rejects.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn plain_option_payload(shape: OptShape, value: &Term) -> Option<Vec<u8>> {
    match shape {
        OptShape::Bool => Some((otp_bool(value)? as libc::c_int).to_ne_bytes().to_vec()),
        OptShape::Int => Some(socket_option_int(value)?.to_ne_bytes().to_vec()),
        OptShape::Uint => Some(socket_option_uint(value)?.to_ne_bytes().to_vec()),
        // `esock_setopt_str_opt` takes a charlist through `enif_get_string`
        // into a `max`-byte buffer and writes it without its terminating NUL,
        // or a binary truncated at its first NUL and at `max - 1` bytes.
        OptShape::Str { max, .. } => match value.view() {
            ReprView::Binary(bytes) => {
                let end = bytes
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(bytes.len())
                    .min(max.saturating_sub(1));
                Some(bytes[..end].to_vec())
            }
            ReprView::Nil | ReprView::Cons(_, _) => {
                let mut out = Vec::new();
                for element in list_elements(value)? {
                    match element.view() {
                        ReprView::Int(byte) if (0..=255).contains(&byte) => out.push(byte as u8),
                        _ => return None,
                    }
                }
                // `enif_get_string` reports truncation rather than writing a
                // short value, and the binary arm is not reached for a list.
                (out.len() < max).then_some(out)
            }
            _ => None,
        },
    }
}

/// Decode a plain option value read back from `getsockopt(2)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn plain_option_term(shape: OptShape, bytes: &[u8]) -> Term {
    match shape {
        OptShape::Bool => {
            let mut buf = [0u8; size_of::<libc::c_int>()];
            let n = bytes.len().min(buf.len());
            buf[..n].copy_from_slice(&bytes[..n]);
            atom(if libc::c_int::from_ne_bytes(buf) != 0 {
                "true"
            } else {
                "false"
            })
        }
        OptShape::Int | OptShape::Uint => {
            let mut buf = [0u8; size_of::<libc::c_int>()];
            let n = bytes.len().min(buf.len());
            buf[..n].copy_from_slice(&bytes[..n]);
            let raw = libc::c_int::from_ne_bytes(buf);
            if shape == OptShape::Uint {
                Term::from(i64::from(raw as libc::c_uint))
            } else {
                Term::from(i64::from(raw))
            }
        }
        OptShape::Str { strip_nul, .. } => {
            let mut bytes = bytes;
            if strip_nul && bytes.last() == Some(&0) {
                bytes = &bytes[..bytes.len() - 1];
            }
            term_list(bytes.iter().map(|byte| Term::from(i64::from(*byte))))
        }
    }
}

/// What a `setopt` on a table option produced, before the caller names the
/// option and value OTP puts in the error.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum PlainSet {
    /// The write reached `setsockopt(2)`; this is its result.
    Applied(Term),
    /// The codec refused the value: OTP's `{invalid, value}`.
    InvalidValue,
    /// The option has no setter in OTP's table, which is
    /// `{invalid, {socket_option, _}}` rather than a kernel error.
    NotSettable,
}

/// `prim_socket:setopt/3` for an option the table describes.
/// Apply one `IPPROTO_IP` option whose value decoded to a struct.
///
/// OTP: `esock_setopt_level_opt`, which is `setsockopt(2)` with the decoded
/// bytes and the errno as the answer. Every structured IPv4 option lands here
/// once its decoder has run, which is why those decoders yield the payload
/// bytes rather than a typed struct. `msfilter`'s `null` decodes to an empty
/// payload, matching OTP's `NULL`-and-zero-length call, which the kernel
/// refuses with `EINVAL` for being shorter than `IP_MSFILTER_SIZE(0)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn set_structured_ip_option(slot: &Arc<Slot>, sys_opt: libc::c_int, payload: &[u8]) -> Term {
    let state = slot.state.lock().expect("slot");
    match with_host_socket(&state, |socket| {
        crate::raw_sockopt::raw_setsockopt(socket.as_fd(), libc::IPPROTO_IP, sys_opt, payload)
    }) {
        Ok(()) => ok(),
        Err(error) => io_err(&error),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn plain_setopt(slot: &Arc<Slot>, option: &PlainOpt, value: &Term) -> PlainSet {
    if option.access == OptAccess::ReadOnly {
        return PlainSet::NotSettable;
    }
    let Some(payload) = plain_option_payload(option.shape, value) else {
        return PlainSet::InvalidValue;
    };
    let state = slot.state.lock().expect("slot");
    PlainSet::Applied(
        match with_host_socket(&state, |socket| {
            crate::raw_sockopt::raw_setsockopt(
                socket.as_fd(),
                option.sys_level,
                option.sys_opt,
                &payload,
            )
        }) {
            Ok(()) => ok(),
            Err(error) => io_err(&error),
        },
    )
}

/// `prim_socket:getopt/2` for an option the table describes.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn plain_getopt(slot: &Arc<Slot>, option: &PlainOpt) -> Term {
    let size = match option.shape {
        OptShape::Str { max, .. } => max,
        _ => size_of::<libc::c_int>(),
    };
    let state = slot.state.lock().expect("slot");
    match with_host_socket(&state, |socket| {
        crate::raw_sockopt::raw_getsockopt(socket.as_fd(), option.sys_level, option.sys_opt, size)
    }) {
        Ok(bytes) => ok_tuple(plain_option_term(option.shape, &bytes)),
        Err(error) => io_err(&error),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_int(value: &Term) -> Option<i32> {
    match value.view() {
        ReprView::Int(value) => i32::try_from(value).ok(),
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_uint(value: &Term) -> Option<u32> {
    match value.view() {
        ReprView::Int(value) => u32::try_from(value).ok(),
        _ => None,
    }
}

/// Write a `c_int`-valued option to the live descriptor via `setsockopt(2)`.
///
/// Companion to socket2's typed setters for options socket2 0.5 does not
/// expose (notably IPv6 `IPV6_TCLASS`). OTP applies the same options through
/// `esock_setopt_int_opt` -> `setsockopt(2)` in `prim_socket_nif.c`.
fn write_int_sockopt(
    fd: impl std::os::fd::AsFd,
    level: i32,
    optname: i32,
    val: i32,
) -> io::Result<()> {
    crate::raw_sockopt::raw_setsockopt(fd, level, optname, &(val as libc::c_int).to_ne_bytes())
}

/// Read a `c_int`-valued option from the live descriptor via `getsockopt(2)`.
///
/// Companion to [`write_int_sockopt`]; mirrors OTP's `esock_getopt_int_opt`.
fn read_int_sockopt(fd: impl std::os::fd::AsFd, level: i32, optname: i32) -> io::Result<i32> {
    let bytes = crate::raw_sockopt::raw_getsockopt(fd, level, optname, size_of::<libc::c_int>())?;
    let mut buf = [0u8; size_of::<libc::c_int>()];
    let n = bytes.len().min(buf.len());
    buf[..n].copy_from_slice(&bytes[..n]);
    Ok(libc::c_int::from_ne_bytes(buf))
}

/// OTP's `mtu_discover` names and their `IPV6_PMTUDISC_*` values.
const IPV6_MTU_DISCOVER_MODES: &[(&str, i32)] = &[
    ("want", libc::IPV6_PMTUDISC_WANT),
    ("dont", libc::IPV6_PMTUDISC_DONT),
    ("do", libc::IPV6_PMTUDISC_DO),
    ("probe", libc::IPV6_PMTUDISC_PROBE),
];

/// OTP's `mtu_discover` names and their `IP_PMTUDISC_*` values.
///
/// OTP: `decode_ip_pmtudisc` / `encode_ip_pmtudisc` in `prim_socket_nif.c`.
/// The IPv4 and IPv6 constants happen to share their numeric values on Linux,
/// but they are distinct option namespaces, so each level names its own.
const IP_MTU_DISCOVER_MODES: &[(&str, i32)] = &[
    ("want", libc::IP_PMTUDISC_WANT),
    ("dont", libc::IP_PMTUDISC_DONT),
    ("do", libc::IP_PMTUDISC_DO),
    ("probe", libc::IP_PMTUDISC_PROBE),
];

/// Decode an `ip_pmtudisc()` / `ipv6_pmtudisc()` value.
///
/// OTP: `decode_ip_pmtudisc` and `decode_ipv6_pmtudisc` both take *either* a
/// known atom *or* any `int`, so a mode the runtime has no name for can still
/// be written by number, and the kernel decides whether it is valid.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_pmtudisc(modes: &[(&str, i32)], value: &Term) -> Option<i32> {
    match atom_name(value) {
        Some(name) => modes
            .iter()
            .find_map(|(candidate, mode)| (*candidate == name).then_some(*mode)),
        None => socket_option_int(value),
    }
}

/// Encode an `ip_pmtudisc()` / `ipv6_pmtudisc()` value.
///
/// OTP: `encode_ip_pmtudisc` and `encode_ipv6_pmtudisc` name the modes they
/// know and fall back to the raw integer, which is how a host-set
/// `IP_PMTUDISC_INTERFACE` reads back as `4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_pmtudisc_term(modes: &'static [(&'static str, i32)], value: i32) -> Term {
    modes
        .iter()
        .find(|(_, mode)| *mode == value)
        .map_or_else(|| Term::from(i64::from(value)), |(name, _)| atom(name))
}

/// Decode an `ip4_address()` into the four network-order bytes of a
/// `struct in_addr`.
///
/// OTP: `esock_decode_in_addr` takes the atoms `any`, `loopback`, and
/// `broadcast` or a 4-tuple of `0..255`, which is exactly [`parse_v4`]'s
/// accepted set. The address is the payload for `{ip, multicast_if}` and one
/// member of every IPv4 membership request.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn in_addr_bytes(value: &Term) -> Option<[u8; 4]> {
    parse_v4(Some(value)).map(|address| address.octets())
}

/// Decode an `ip_mreq()` map into `struct ip_mreq` bytes.
///
/// OTP: `esock_setopt_in_update_membership` reads the `multiaddr` and
/// `interface` keys, decodes both with `esock_decode_in_addr`, and hands the
/// 8-byte struct to `setsockopt(2)`. A missing key, a non-map, or a member
/// that does not decode is `{invalid, value}` before any syscall.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ip_mreq(value: &Term) -> Option<[u8; 8]> {
    if !matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return None;
    }
    let multiaddr = in_addr_bytes(&map_get(value, "multiaddr")?)?;
    let interface = in_addr_bytes(&map_get(value, "interface")?)?;
    let mut payload = [0u8; 8];
    payload[..4].copy_from_slice(&multiaddr);
    payload[4..].copy_from_slice(&interface);
    Some(payload)
}

/// Decode an `ip_mreq_source()` map into `struct ip_mreq_source` bytes.
///
/// OTP: `esock_setopt_in_update_source` reads `multiaddr`, `interface`, and
/// `sourceaddr`, decodes all three with `esock_decode_in_addr`, and hands the
/// 12-byte struct to `setsockopt(2)`. It serves the four source-filter
/// options, which differ only in the option number.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ip_mreq_source(value: &Term) -> Option<[u8; 12]> {
    if !matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return None;
    }
    let multiaddr = in_addr_bytes(&map_get(value, "multiaddr")?)?;
    let interface = in_addr_bytes(&map_get(value, "interface")?)?;
    let sourceaddr = in_addr_bytes(&map_get(value, "sourceaddr")?)?;
    let mut payload = [0u8; 12];
    payload[..4].copy_from_slice(&multiaddr);
    payload[4..8].copy_from_slice(&interface);
    payload[8..].copy_from_slice(&sourceaddr);
    Some(payload)
}

/// Decode an `ip_msfilter()` value into `struct ip_msfilter` bytes.
///
/// The atom `null` is an empty payload: OTP's `esock_setopt_msfilter` passes
/// `NULL` and length `0` for it, which the kernel refuses with `EINVAL`
/// because the length is below `IP_MSFILTER_SIZE(0)`. Otherwise the value is a
/// map of `multiaddr`, `interface`, `mode`, and `slist`, laid out as
/// `{multiaddr, interface, fmode, numsrc, slist...}` -- the `IP_MSFILTER_SIZE`
/// of the source count, which is 16 bytes plus four per source.
///
/// `fmode` and `numsrc` are host-order `u32`; the addresses are network-order.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ip_msfilter(value: &Term) -> Option<Vec<u8>> {
    if atom_name(value) == Some("null") {
        return Some(Vec::new());
    }
    if !matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return None;
    }
    // OTP decodes the source list first, because its length sizes the
    // allocation; a non-list `slist` is `{invalid, value}` like any other
    // malformed member.
    let sources = list_elements(&map_get(value, "slist")?)?;
    let multiaddr = in_addr_bytes(&map_get(value, "multiaddr")?)?;
    let interface = in_addr_bytes(&map_get(value, "interface")?)?;
    let mode = match atom_name(&map_get(value, "mode")?)? {
        "include" => libc::MCAST_INCLUDE,
        "exclude" => libc::MCAST_EXCLUDE,
        _ => return None,
    };
    let mut payload = Vec::with_capacity(16 + 4 * sources.len());
    payload.extend_from_slice(&multiaddr);
    payload.extend_from_slice(&interface);
    payload.extend_from_slice(&(mode as u32).to_ne_bytes());
    payload.extend_from_slice(&(sources.len() as u32).to_ne_bytes());
    for source in &sources {
        payload.extend_from_slice(&in_addr_bytes(source)?);
    }
    Some(payload)
}

/// Decode an `ipv6_mreq()` map `#{multiaddr := ip6_address(), interface := N}`
/// into a `(group, interface_index)` pair.
///
/// OTP: `esock_setopt_in6_update_membership` reads the `multiaddr` and
/// `interface` map keys, decoding the first as an `in6_addr` and the second
/// as an unsigned interface index (`prim_socket_nif.c`). A missing key, a
/// non-map value, or a malformed member is `{invalid, value}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ipv6_mreq(value: &Term) -> Option<(Ipv6Addr, u32)> {
    if !matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return None;
    }
    let multiaddr_term = map_get(value, "multiaddr")?;
    let multiaddr = parse_v6(Some(&multiaddr_term))?;
    let interface_term = map_get(value, "interface")?;
    let interface = socket_option_uint(&interface_term)?;
    Some((multiaddr, interface))
}

const IP_TOS_DSCP_CODES: &[(&str, i32)] = &[
    ("cs0", 0),
    ("le", 1),
    ("cs1", 8),
    ("af11", 10),
    ("af12", 12),
    ("af13", 14),
    ("cs2", 16),
    ("af21", 18),
    ("af22", 20),
    ("af23", 22),
    ("cs3", 24),
    ("af31", 26),
    ("af32", 28),
    ("af33", 30),
    ("cs4", 32),
    ("af41", 34),
    ("af42", 36),
    ("af43", 38),
    ("cs5", 40),
    ("voice_admit", 44),
    ("nqb", 45),
    ("ef", 46),
    ("cs6", 48),
    ("cs7", 56),
];
const IP_TOS_LEGACY_CODES: &[(&str, i32)] = &[
    ("default", 0),
    ("mincost", 1),
    ("reliability", 2),
    ("throughput", 4),
    ("lowdelay", 8),
];
const IP_TOS_PRECEDENCE_CODES: &[(&str, i32)] = &[
    ("routine", 0),
    ("priority", 8),
    ("immediate", 16),
    ("flash", 24),
    ("flashoverride", 32),
    ("critical_ecp", 40),
    ("internetcontrol", 48),
    ("netcontrol", 56),
];

fn ip_tos_code(codes: &[(&str, i32)], name: &str) -> Option<i32> {
    codes
        .iter()
        .find_map(|(candidate, value)| (*candidate == name).then_some(*value))
}

fn ip_tos_name(codes: &'static [(&'static str, i32)], value: i32) -> Option<&'static str> {
    codes
        .iter()
        .find_map(|(name, candidate)| (*candidate == value).then_some(*name))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ip_tos_with_atom_shorthand(
    value: &Term,
    accept_atom_shorthand: bool,
) -> Option<i32> {
    if let Some(value) = socket_option_int(value) {
        return Some(value);
    }
    if let Some(name) = atom_name(value) {
        if !accept_atom_shorthand {
            return None;
        }
        return ip_tos_code(IP_TOS_LEGACY_CODES, name)
            .filter(|_| name != "default")
            .map(|value| value << 1)
            .or_else(|| ip_tos_code(IP_TOS_DSCP_CODES, name).map(|value| value << 2));
    }
    if !matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return None;
    }

    let precedence = map_get(value, "precedence")?;
    let precedence = socket_option_uint(&precedence)
        .map(|value| value as u8 as i32)
        .or_else(|| {
            atom_name(&precedence).and_then(|name| ip_tos_code(IP_TOS_PRECEDENCE_CODES, name))
        })?;
    let tos = map_get(value, "tos")?;
    let tos = socket_option_uint(&tos)
        .map(|value| value as u8 as i32)
        .or_else(|| atom_name(&tos).and_then(|name| ip_tos_code(IP_TOS_LEGACY_CODES, name)))?;

    // This deliberately follows OTP's pinned `decode_iptos_tos_value`: both
    // fields are shifted and masked after integer/atom decoding. In
    // particular, named precedence constants use the values defined by OTP,
    // even where the mask normalizes them back to `routine` on readback.
    Some(((precedence << 5) & 0xe0) | ((tos << 1) & 0x1e))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ip_tos(value: &Term) -> Option<i32> {
    // Pinned OTP excludes only the top-level legacy/DSCP atom branch on
    // Windows. Native integers and the structured legacy map remain valid.
    socket_option_ip_tos_with_atom_shorthand(value, cfg!(not(windows)))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ip_tos_dscp_term(value: i32) -> Term {
    ip_tos_name(IP_TOS_DSCP_CODES, value)
        .map(atom)
        .unwrap_or_else(|| Term::from(value as i64))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ip_tos_term(value: i32) -> Term {
    let legacy_value = (value & 0x1e) >> 1;
    let legacy = ip_tos_name(IP_TOS_LEGACY_CODES, legacy_value)
        .map(atom)
        .unwrap_or_else(|| Term::from(legacy_value as i64));
    let precedence_value = (value & 0xe0) >> 5;
    let precedence = ip_tos_name(IP_TOS_PRECEDENCE_CODES, precedence_value)
        .map(atom)
        .unwrap_or_else(|| Term::from(precedence_value as i64));
    let tos = Term::map_from_pairs(vec![
        (atom("precedence"), precedence),
        (atom("tos"), legacy),
    ]);
    Term::map_from_pairs(vec![
        (atom("native"), Term::from(value as i64)),
        (atom("tos"), tos),
        (atom("dscp"), ip_tos_dscp_term((value & 0xfc) >> 2)),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_ipv6_hops(value: &Term) -> Option<u32> {
    if atom_name(value) == Some("default") {
        // `IPV6_UNICAST_HOPS` uses the signed C value -1 for the route
        // default. socket2 accepts a `u32` and casts it back to `c_int` at the
        // syscall boundary, so preserve that bit pattern here.
        return Some(u32::MAX);
    }
    socket_option_int(value)
        .filter(|hops| (0..=255).contains(hops))
        .map(|hops| hops as u32)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_linger(value: &Term) -> Option<Option<Duration>> {
    if atom_name(value) == Some("abort") {
        return Some(Some(Duration::ZERO));
    }
    if !matches!(value.view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
        return None;
    }
    let onoff = match map_get(value, "onoff").as_ref().and_then(atom_name) {
        Some("true") => true,
        Some("false") => false,
        _ => return None,
    };
    let seconds = map_get(value, "linger")
        .as_ref()
        .and_then(socket_option_int)
        .filter(|seconds| *seconds >= 0)?;
    Some(onoff.then(|| Duration::from_secs(seconds as u64)))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn socket_option_linger_term(value: Option<Duration>) -> Term {
    Term::map_from_pairs(vec![
        (
            atom("onoff"),
            atom(if value.is_some() { "true" } else { "false" }),
        ),
        (
            atom("linger"),
            Term::from(value.map_or(0, |duration| duration.as_secs() as i64)),
        ),
    ])
}

/// `prim_socket:setopt(SockRef, Option, Value) -> ok | {error, _}`
///
/// `Option` arrives raw as `{Level, Name}`. Supported options are applied to
/// the live host descriptor. Unknown, read-only, and unmodelled options return
/// the same structured `invalid` errors as `prim_socket.erl`; an `ok` result
/// therefore means the option took effect.
///
/// OTP: `prim_socket.erl` `setopt/3` (via `enc_sockopt` + `nif_setopt/5`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "setopt", arity = 3, cost = 5)]
pub fn bif_ps_setopt_3(sref: Term, option: Term, value: Term) -> Result<NativeOutcome, Exception> {
    let returned = |term| Ok(NativeOutcome::Return(term));
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return returned(err_atom("closed")),
    };
    let (level, name) = match option.view() {
        ReprView::Tuple(e) if e.len() == 2 => (atom_name(&e[0]), atom_name(&e[1])),
        _ => {
            return returned(err_invalid(Term::tuple(vec![
                atom("socket_option"),
                option,
            ])));
        }
    };
    let invalid_value = || {
        err_invalid(Term::tuple(vec![
            atom("socket_option"),
            option.clone(),
            value.clone(),
        ]))
    };
    let invalid_option = || err_invalid(Term::tuple(vec![atom("socket_option"), option.clone()]));
    // The declarative table first: every kernel option whose value is a
    // boolean, an integer, or a string is written from one place, so it cannot
    // be hosted without also being reported by `supports/1,2`.
    if let (Some(level), Some(name)) = (level, name)
        && let Some(plain) = find_plain_option(level, name)
    {
        return returned(match plain_setopt(&slot, plain, &value) {
            PlainSet::Applied(result) => result,
            PlainSet::InvalidValue => invalid_value(),
            PlainSet::NotSettable => invalid_option(),
        });
    }
    match (level, name) {
        (Some("otp"), Some("use_registry")) => {
            if atom_name(&value) != Some("true") {
                return returned(invalid_value());
            }
            let activated = !slot.registry.use_registry.swap(true, Ordering::AcqRel);
            if activated {
                notify_socket_registry(
                    &slot.registry.registry_inbox,
                    "add",
                    &slot.registry.socket_ref,
                );
                // `socket:monitor/1` sends its registry request immediately
                // after this call returns. Park for one scheduler turn so the
                // preceding add message is physically in the registry mailbox
                // first, preserving the NIF's send-order contract.
                return trap_io(
                    async { SocketTrapReply::Ok },
                    #[cfg(feature = "term-heap-kernel-migration")]
                    socket_trap_reply_to_term,
                    #[cfg(feature = "term-heap-kernel-migration")]
                    build_socket_trap_reply,
                );
            }
            returned(ok())
        }
        (Some("otp"), Some(name @ ("domain" | "fd"))) => Err(otp_setopt_read_only(name)),
        (
            Some("otp"),
            Some(
                name @ ("debug"
                | "iow"
                | "select_read"
                | "meta"
                | "rcvbuf"
                | "rcvctrlbuf"
                | "sndctrlbuf"
                | "controlling_process"),
            ),
        ) => returned(match otp_setopt(&slot, name, &value) {
            OtpSet::Ok => ok(),
            OtpSet::InvalidValue => invalid_value(),
            OtpSet::NotOwner => err_invalid(atom("not_owner")),
        }),
        #[cfg(not(any(
            target_os = "fuchsia",
            target_os = "redox",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "haiku"
        )))]
        (Some("ip"), Some("tos")) => {
            let Some(value) = socket_option_ip_tos(&value) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.set_tos(value as u32));
            returned(match result {
                Ok(()) => ok(),
                Err(e) => io_err(&e),
            })
        }
        (Some("ipv6"), Some("unicast_hops")) => {
            let Some(value) = socket_option_ipv6_hops(&value) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.set_unicast_hops_v6(value));
            returned(match result {
                Ok(()) => ok(),
                Err(e) => io_err(&e),
            })
        }
        (Some("ipv6"), Some("multicast_hops")) => {
            let Some(value) = socket_option_ipv6_hops(&value) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.set_multicast_hops_v6(value));
            returned(match result {
                Ok(()) => ok(),
                Err(e) => io_err(&e),
            })
        }
        (Some("ipv6"), Some(op @ ("add_membership" | "drop_membership"))) => {
            let Some((group, interface)) = socket_option_ipv6_mreq(&value) else {
                return returned(invalid_value());
            };
            let join = op == "add_membership";
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                if join {
                    socket.join_multicast_v6(&group, interface)
                } else {
                    socket.leave_multicast_v6(&group, interface)
                }
            });
            returned(match result {
                Ok(()) => ok(),
                Err(e) => io_err(&e),
            })
        }
        (Some("ipv6"), Some("mtu_discover")) => {
            let Some(mode) = socket_option_pmtudisc(IPV6_MTU_DISCOVER_MODES, &value) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                write_int_sockopt(&**socket, libc::IPPROTO_IPV6, libc::IPV6_MTU_DISCOVER, mode)
            });
            returned(match result {
                Ok(()) => ok(),
                Err(error) => io_err(&error),
            })
        }
        (Some("ip"), Some("mtu_discover")) => {
            let Some(mode) = socket_option_pmtudisc(IP_MTU_DISCOVER_MODES, &value) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                write_int_sockopt(&**socket, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, mode)
            });
            returned(match result {
                Ok(()) => ok(),
                Err(error) => io_err(&error),
            })
        }
        // The IPv4 memberships and source filters differ only in the option
        // number and the struct their value decodes to, so they share one arm
        // each, as OTP's `esock_setopt_in_update_membership` and
        // `esock_setopt_in_update_source` do.
        (Some("ip"), Some(op @ ("add_membership" | "drop_membership"))) => {
            let Some(payload) = socket_option_ip_mreq(&value) else {
                return returned(invalid_value());
            };
            let sys_opt = if op == "add_membership" {
                libc::IP_ADD_MEMBERSHIP
            } else {
                libc::IP_DROP_MEMBERSHIP
            };
            returned(set_structured_ip_option(&slot, sys_opt, &payload))
        }
        (
            Some("ip"),
            Some(
                op @ ("add_source_membership"
                | "drop_source_membership"
                | "block_source"
                | "unblock_source"),
            ),
        ) => {
            let Some(payload) = socket_option_ip_mreq_source(&value) else {
                return returned(invalid_value());
            };
            let sys_opt = match op {
                "add_source_membership" => libc::IP_ADD_SOURCE_MEMBERSHIP,
                "drop_source_membership" => libc::IP_DROP_SOURCE_MEMBERSHIP,
                "block_source" => libc::IP_BLOCK_SOURCE,
                _ => libc::IP_UNBLOCK_SOURCE,
            };
            returned(set_structured_ip_option(&slot, sys_opt, &payload))
        }
        (Some("ip"), Some("msfilter")) => {
            let Some(payload) = socket_option_ip_msfilter(&value) else {
                return returned(invalid_value());
            };
            returned(set_structured_ip_option(&slot, libc::IP_MSFILTER, &payload))
        }
        (Some("ip"), Some("multicast_if")) => {
            let Some(payload) = in_addr_bytes(&value) else {
                return returned(invalid_value());
            };
            returned(set_structured_ip_option(
                &slot,
                libc::IP_MULTICAST_IF,
                &payload,
            ))
        }
        (Some("ipv6"), Some("addrform")) => {
            // Write-only, and only `inet`: `IPV6_ADDRFORM` demotes a connected
            // v4-mapped IPv6 socket to `AF_INET`. Reading it is
            // `{invalid, {socket_option, _}}` on OTP too.
            let Some(family) = atom_name(&value).and_then(|name| match name {
                "inet" => Some(libc::AF_INET),
                "inet6" => Some(libc::AF_INET6),
                _ => None,
            }) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                write_int_sockopt(&**socket, libc::IPPROTO_IPV6, libc::IPV6_ADDRFORM, family)
            });
            returned(match result {
                Ok(()) => ok(),
                Err(error) => io_err(&error),
            })
        }
        (Some("socket"), Some("linger")) => {
            let Some(linger) = socket_option_linger(&value) else {
                return returned(invalid_value());
            };
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.set_linger(linger));
            returned(match result {
                Ok(()) => ok(),
                Err(e) => io_err(&e),
            })
        }
        (Some(_), Some(_)) => returned(err_invalid(Term::tuple(vec![
            atom("socket_option"),
            option,
        ]))),
        _ => returned(err_invalid(Term::tuple(vec![
            atom("socket_option"),
            option,
        ]))),
    }
}

/// Answer a `getopt` on a descriptor that is already closed.
///
/// Every `otp`-level reader in `esock_getopt_otp` checks `IS_OPEN` first and
/// answers `{error, closed}` -- except `esock_getopt_otp_use_registry`, which
/// reads the flag unconditionally and so keeps answering. DREAM drops a closed
/// slot from the live map, so that one option is served from the retained
/// close-time snapshot.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn closed_getopt(sref: &Term, option: &Term) -> Term {
    let ReprView::Tuple(elements) = option.view() else {
        return err_atom("closed");
    };
    if elements.len() != 2
        || atom_name(&elements[0]) != Some("otp")
        || atom_name(&elements[1]) != Some("use_registry")
    {
        return err_atom("closed");
    }
    let Some(registry) = current_prim_socket_registry() else {
        return err_atom("closed");
    };
    match ref_key_in(&registry, sref).and_then(|key| registry.closed_info(&key)) {
        Some(info) => ok_tuple(atom(if info.use_registry { "true" } else { "false" })),
        None => err_atom("closed"),
    }
}

/// `prim_socket:getopt(SockRef, Option) -> {ok, Value} | {error, _}`
///
/// Handles descriptor metadata plus the host options accepted by
/// [`bif_ps_setopt_3`]. Other options report
/// `{error, {invalid, {socket_option, Option}}}`.
///
/// OTP: `prim_socket.erl` `getopt/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "getopt", arity = 2, cost = 5)]
pub fn bif_ps_getopt_2(sref: Term, option: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(closed_getopt(&sref, &option)),
    };
    let (level, name) = match option.view() {
        ReprView::Tuple(e) if e.len() == 2 => (atom_name(&e[0]), atom_name(&e[1])),
        _ => {
            return Ok(err_invalid(Term::tuple(vec![
                atom("socket_option"),
                option,
            ])));
        }
    };
    // Same table the writer uses, so a name cannot be readable without being
    // writable-or-declared-read-only, or reported without being either.
    if let (Some(level), Some(name)) = (level, name)
        && let Some(plain) = find_plain_option(level, name)
    {
        return Ok(plain_getopt(&slot, plain));
    }
    match (level, name) {
        (Some("otp"), Some("domain")) => {
            let d = match slot.domain {
                SockDomain::Inet => "inet",
                SockDomain::Inet6 => "inet6",
                SockDomain::Local => "local",
            };
            Ok(ok_tuple(atom(d)))
        }
        (Some("otp"), Some("fd")) => {
            // A `#{dup => false}` adoption keeps reporting the caller's own
            // descriptor number, as OTP's `origFD` does; every other socket
            // reports the descriptor it is actually using.
            if let Some(fd) = slot.origin.reported_fd() {
                return Ok(ok_tuple(Term::from(i64::from(fd))));
            }
            let state = slot.state.lock().expect("slot");
            if matches!(&*state, SockState::Closed) {
                return Ok(err_atom("closed"));
            }
            Ok(
                match with_host_socket(&state, |socket| {
                    Ok(std::os::unix::io::AsRawFd::as_raw_fd(&socket.as_fd()))
                }) {
                    Ok(fd) => ok_tuple(Term::from(i64::from(fd))),
                    Err(error) => io_err(&error),
                },
            )
        }
        (Some("socket"), Some("domain")) => Ok(ok_tuple(atom(match slot.domain {
            SockDomain::Inet => "inet",
            SockDomain::Inet6 => "inet6",
            SockDomain::Local => "local",
        }))),
        (Some("ipv6"), Some("mtu_discover")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                read_int_sockopt(&**socket, libc::IPPROTO_IPV6, libc::IPV6_MTU_DISCOVER)
            });
            Ok(match result {
                Ok(value) => ok_tuple(socket_option_pmtudisc_term(IPV6_MTU_DISCOVER_MODES, value)),
                Err(error) => io_err(&error),
            })
        }
        (Some("ip"), Some("mtu_discover")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                read_int_sockopt(&**socket, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER)
            });
            Ok(match result {
                Ok(value) => ok_tuple(socket_option_pmtudisc_term(IP_MTU_DISCOVER_MODES, value)),
                Err(error) => io_err(&error),
            })
        }
        (Some("ip"), Some("multicast_if")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                crate::raw_sockopt::raw_getsockopt(
                    socket.as_fd(),
                    libc::IPPROTO_IP,
                    libc::IP_MULTICAST_IF,
                    size_of::<[u8; 4]>(),
                )
            });
            Ok(match result {
                Ok(bytes) => match <[u8; 4]>::try_from(bytes.as_slice()) {
                    Ok(octets) => ok_tuple(ipv4_octets_term(Ipv4Addr::from(octets))),
                    // `esock_getopt_multicast_if` zeroes its `struct in_addr`
                    // before the call, so a short answer reads as `any`.
                    Err(_) => ok_tuple(ipv4_octets_term(Ipv4Addr::UNSPECIFIED)),
                },
                Err(error) => io_err(&error),
            })
        }
        (Some("ip"), Some("pktoptions")) => {
            let size = slot.recv_ctrl_buffer_size();
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| {
                let mut buffer = vec![0u8; size];
                crate::raw_sockopt::raw_getsockopt_into(
                    socket.as_fd(),
                    libc::IPPROTO_IP,
                    libc::IP_PKTOPTIONS,
                    &mut buffer,
                )?;
                Ok(buffer)
            });
            Ok(match result {
                Ok(buffer) => ok_tuple(term_list(pktoptions_ctrl(&buffer))),
                Err(error) => io_err(&error),
            })
        }
        (Some("otp"), Some("use_registry")) => Ok(ok_tuple(atom(
            if slot.registry.use_registry.load(Ordering::Acquire) {
                "true"
            } else {
                "false"
            },
        ))),
        (
            Some("otp"),
            Some(
                name @ ("debug"
                | "iow"
                | "select_read"
                | "meta"
                | "rcvbuf"
                | "rcvctrlbuf"
                | "sndctrlbuf"
                | "controlling_process"),
            ),
        ) => Ok(otp_getopt(&slot, name)),
        (Some("socket"), Some("type")) => Ok(ok_tuple(atom(slot.typ.name()))),
        (Some("socket"), Some("protocol")) => Ok(ok_tuple(match slot.domain {
            // AF_LOCAL descriptors carry no IP protocol; OTP names that
            // `default` rather than reporting protocol 0 as `ip`.
            SockDomain::Local => atom("default"),
            SockDomain::Inet | SockDomain::Inet6 => protocol_info_term(slot.protocol),
        })),
        #[cfg(not(any(
            target_os = "fuchsia",
            target_os = "redox",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "haiku"
        )))]
        (Some("ip"), Some("tos")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.tos());
            Ok(match result {
                Ok(value) => ok_tuple(socket_option_ip_tos_term(value as i32)),
                Err(e) => io_err(&e),
            })
        }
        (Some("ipv6"), Some("unicast_hops")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.unicast_hops_v6());
            Ok(match result {
                // socket2 exposes the C `int` through `u32`; convert the bit
                // pattern back so a host that retains the route-default -1
                // produces OTP's signed integer rather than 4294967295.
                Ok(value) => ok_tuple(Term::from(value as i32 as i64)),
                Err(e) => io_err(&e),
            })
        }
        (Some("ipv6"), Some("multicast_hops")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.multicast_hops_v6());
            Ok(match result {
                // Same signed-`int` bit-pattern round-trip as `unicast_hops`.
                Ok(value) => ok_tuple(Term::from(value as i32 as i64)),
                Err(e) => io_err(&e),
            })
        }
        (Some("socket"), Some("linger")) => {
            let state = slot.state.lock().expect("slot");
            let result = with_host_socket(&state, |socket| socket.linger());
            Ok(match result {
                Ok(value) => ok_tuple(socket_option_linger_term(value)),
                Err(e) => io_err(&e),
            })
        }
        _ => Ok(err_invalid(Term::tuple(vec![
            atom("socket_option"),
            option,
        ]))),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:cancel/3
// ---------------------------------------------------------------------------

/// `prim_socket:cancel(SockRef, Op, Ref) ->
///      ok | select_sent | not_found | {error, closed}`
///
/// `accept`, `connect`, `send`, `sendfile`, `sendto`, `recv`, and `recvfrom`
/// registrations are
/// cancellable through both the Tokio readiness task and the per-VM
/// native-message ingress. `socket.erl` flushes an already delivered mailbox
/// message after `select_sent`, completing OTP's guarantee that no
/// select/completion/abort notification remains when `socket:cancel/2` returns.
/// Other operation classes retain their existing compatibility shim until their
/// select registrations move onto the same tracked substrate.
///
/// OTP: `prim_socket.erl` `cancel/3` -> `nif_cancel/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "cancel", arity = 3, cost = 3)]
pub fn bif_ps_cancel_3(sref: Term, op: Term, op_ref: Term) -> Result<Term, Exception> {
    let Some(slot) = get_slot(&sref) else {
        return Ok(err_atom("closed"));
    };
    let operation = atom_name(&op);
    if !matches!(
        operation,
        Some(
            "accept"
                | "connect"
                | "recv"
                | "recvfrom"
                | "recvmsg"
                | "recvmmsg"
                | "send"
                | "sendfile"
                | "sendmsg"
                | "sendto"
        )
    ) {
        return Ok(ok());
    }
    let Some(key) = ref_key(&op_ref) else {
        return Err(Exception::badarg());
    };
    let owner = async_bif::owning_pid_attribution();
    let registration = match operation {
        Some("accept") => take_owned_queued_select(
            &slot.accept_queue,
            &slot.pending_accept,
            &key,
            owner.as_ref(),
        ),
        Some("connect") => take_owned_select(&slot.pending_connect, &key, owner.as_ref()),
        Some("recv") => {
            take_owned_queued_select(&slot.read_queue, &slot.pending_recv, &key, owner.as_ref())
        }
        Some("recvfrom") => take_owned_select(&slot.pending_recvfrom, &key, owner.as_ref()),
        Some("recvmsg") => take_owned_select(&slot.pending_recvmsg, &key, owner.as_ref()),
        // `recvmmsg` shares `recvmsg`'s readability registration.
        Some("recvmmsg") => take_owned_select(&slot.pending_recvmsg, &key, owner.as_ref()),
        Some("send") => {
            take_owned_queued_select(&slot.write_queue, &slot.pending_send, &key, owner.as_ref())
        }
        Some("sendfile") => take_owned_select(&slot.pending_send, &key, owner.as_ref()),
        Some("sendmsg") => take_owned_select(&slot.pending_send, &key, owner.as_ref()),
        Some("sendto") => take_owned_select(&slot.pending_send, &key, owner.as_ref()),
        _ => unreachable!("operation filtered above"),
    };
    let result = registration
        .map(|registration| cancel_select_registration(&registration))
        .unwrap_or(CancelSelectResult::NotFound);
    if operation == Some("connect") && result != CancelSelectResult::NotFound {
        reset_cancelled_connect(&slot);
    }
    if operation == Some("sendfile") && result != CancelSelectResult::NotFound {
        clear_active_sendfile(&slot, owner.as_ref());
    }
    Ok(match result {
        CancelSelectResult::Ok => ok(),
        CancelSelectResult::SelectSent => atom("select_sent"),
        CancelSelectResult::NotFound => atom("not_found"),
    })
}

// ---------------------------------------------------------------------------
// prim_socket:sendfile/4,5 -- socket:sendfile (modern socket API)
// ---------------------------------------------------------------------------
//
// OTP's `socket:sendfile(Socket, FileHandle, Offset, Count, Timeout)` streams a
// file over a connected socket. `socket.erl` first calls
// `prim_file:internal_get_nif_resource(FileHandle)` to obtain the file's NIF
// resource, then `prim_socket:sendfile(SockRef, FRef, Offset, Count, SendRef)`.
//
// DREAM's raw `#file_descriptor{}` is not the esock NIF-resource shape OTP's
// `prim_file` expects, so the file crate intercepts
// `internal_get_nif_resource/1` and constructs [`SendfileFileHandle`] -- a
// handle type that lives HERE, in the lower `dreamvm-bif-inet` crate, so
// `dreamvm-bif-file` (which already depends on inet) can build it with no
// dependency cycle. This BIF then reads the file fd from that handle and makes
// one bounded, non-blocking `sendfile(2)` attempt. On backpressure it retains
// the file fd, returns `{select, BytesSent}`, and arms the same write-readiness
// registry as `send`; `socket.erl` either exposes that continuation to a
// nowait caller or drives its blocking/deadline loop. Continuation `/4`
// recovers the intentionally omitted file ref from the socket slot.

/// The file-descriptor handle `prim_file:internal_get_nif_resource/1` hands to
/// `prim_socket:sendfile/5`. It carries a dup of the source file's OS fd so the
/// socket-side `sendfile(2)` can read from it.
pub struct SendfileFileHandle {
    fd: Arc<OwnedFd>,
}

/// Construct the opaque file-fd handle term consumed by `prim_socket:sendfile`.
///
/// Called by `dreamvm-bif-file`'s `prim_file:internal_get_nif_resource/1`. The
/// handle owns the dup'd fd for its lifetime; `sendfile/5` clones the inner
/// `Arc` for the transfer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn make_sendfile_file_handle(fd: OwnedFd) -> Term {
    let res = Resource::new_unregistered(SendfileFileHandle { fd: Arc::new(fd) });
    Term::resource(res.as_resource_ref())
}

/// Recover the dup'd file fd from a `SendfileFileHandle` term, or `None` if the
/// term is not such a handle.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sendfile_file_fd(term: &Term) -> Option<Arc<OwnedFd>> {
    let rref = match term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return None,
    };
    Resource::<SendfileFileHandle>::from_resource_ref(&rref)
        .ok()?
        .with_value(|h| Arc::clone(&h.fd))
        .ok()
}

/// Outcome of one bounded socket-side `sendfile(2)` attempt.
enum SendfileAttempt {
    /// This requested range completed (or the input reached EOF).
    Complete(u64),
    /// Wait for writability and continue after this many bytes.
    Select(u64),
    /// A posix error atom name (e.g. `"epipe"`, `"econnreset"`).
    Failed(&'static str),
}

/// `prim_socket:sendfile(SockRef, FileRef, Offset, Count, SendRef)` -- the start
/// call. Completion returns `{ok, BytesSent}`; backpressure returns
/// `{select, BytesSent}` and retains the input descriptor for continuation
/// `/4`.
///
/// OTP: `erts/preloaded/src/prim_socket.erl` `sendfile/5` -> `nif_sendfile/5`;
/// driven by `lib/kernel/src/socket.erl` `sendfile/5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendfile", arity = 5, cost = 30)]
pub fn bif_ps_sendfile_5(
    sref: Term,
    file_ref: Term,
    offset: Term,
    count: Term,
    send_ref: Term,
) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let Some(handle) = select_handle(&send_ref) else {
        return Err(Exception::badarg());
    };
    let file_fd = match sendfile_file_fd(&file_ref) {
        Some(fd) => fd,
        None => {
            return Ok(NativeOutcome::Return(err_invalid(Term::tuple(vec![
                atom("file_ref"),
                file_ref,
            ]))));
        }
    };

    let (offset, count) = parse_sendfile_range(&offset, &count)?;
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_send, owner.as_ref());
    {
        let active = slot
            .active_sendfile
            .lock()
            .expect("active sendfile poisoned");
        if let Some(active) = active.as_ref() {
            if active.owner == owner {
                return Ok(NativeOutcome::Return(err_invalid(atom("state"))));
            }
            return Ok(NativeOutcome::Return(atom("select")));
        }
    }
    sendfile_attempt(&slot, &sref, &handle, owner, file_fd, offset, count)
}

/// `prim_socket:sendfile(SockRef, Offset, Count, SendRef)` continues the
/// current process's retained sendfile operation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendfile", arity = 4, cost = 30)]
pub fn bif_ps_sendfile_4(
    sref: Term,
    offset: Term,
    count: Term,
    send_ref: Term,
) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let Some(handle) = select_handle(&send_ref) else {
        return Err(Exception::badarg());
    };
    let (offset, count) = parse_sendfile_range(&offset, &count)?;
    let owner = async_bif::owning_pid_attribution();
    retire_owner_select(&slot.pending_send, owner.as_ref());
    let file_fd = {
        let active = slot
            .active_sendfile
            .lock()
            .expect("active sendfile poisoned");
        match active.as_ref() {
            Some(active) if active.owner == owner => Arc::clone(&active.file_fd),
            _ => {
                return Err(Exception::error(Term::tuple(vec![
                    atom("invalid"),
                    atom("state"),
                ])));
            }
        }
    };
    sendfile_attempt(&slot, &sref, &handle, owner, file_fd, offset, count)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_sendfile_range(offset: &Term, count: &Term) -> Result<(u64, u64), Exception> {
    use num_traits::ToPrimitive;

    let offset_value = match offset.view() {
        ReprView::Int(value) => value,
        ReprView::BigInt(value) => value.to_i64().ok_or_else(|| {
            Exception::error(Term::tuple(vec![atom("integer_range"), offset.clone()]))
        })?,
        _ => return Err(Exception::badarg()),
    };
    let count_value = match count.view() {
        ReprView::Int(value) if value >= 0 => value as u64,
        ReprView::BigInt(value) => value.to_u64().ok_or_else(|| {
            Exception::error(Term::tuple(vec![atom("integer_range"), count.clone()]))
        })?,
        ReprView::Int(_) => return Err(Exception::badarg()),
        _ => return Err(Exception::badarg()),
    };
    // Preserve a negative offset through validation; the host reports EINVAL.
    Ok((
        if offset_value < 0 {
            u64::MAX
        } else {
            offset_value as u64
        },
        count_value,
    ))
}

fn clear_active_sendfile(slot: &Slot, owner: Option<&Pid>) {
    let mut active = slot
        .active_sendfile
        .lock()
        .expect("active sendfile poisoned");
    if active
        .as_ref()
        .is_some_and(|active| active.owner.as_ref() == owner)
    {
        *active = None;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sendfile_attempt(
    slot: &Arc<Slot>,
    sref: &Term,
    handle: &Term,
    owner: Option<Pid>,
    file_fd: Arc<OwnedFd>,
    offset: u64,
    count: u64,
) -> Result<NativeOutcome, Exception> {
    let (sock_fd, wr) = {
        let state = slot.state.lock().expect("prim_socket slot poisoned");
        let wr = match &*state {
            SockState::Stream(stream) => Arc::clone(&stream.wr),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("enotconn"))),
        };
        let sock_fd = match with_host_socket(&state, |socket| socket.try_clone()) {
            Ok(socket) => OwnedFd::from(socket),
            Err(error) => return Ok(NativeOutcome::Return(io_err(&error))),
        };
        (sock_fd, wr)
    };
    match try_sendfile_now(sock_fd.as_fd(), file_fd.as_fd(), offset, count) {
        SendfileAttempt::Complete(bytes) => {
            clear_active_sendfile(slot, owner.as_ref());
            Ok(NativeOutcome::Return(ok_tuple(Term::from(bytes as i64))))
        }
        SendfileAttempt::Select(bytes) => {
            *slot
                .active_sendfile
                .lock()
                .expect("active sendfile poisoned") = Some(ActiveSendfile {
                file_fd,
                owner: owner.clone(),
            });
            if let Some(owner) = owner {
                arm_send_ready(slot, sref, handle, owner, wr);
            }
            Ok(NativeOutcome::Return(Term::tuple(vec![
                atom("select"),
                Term::from(bytes as i64),
            ])))
        }
        SendfileAttempt::Failed(reason) => {
            clear_active_sendfile(slot, owner.as_ref());
            Ok(NativeOutcome::Return(err_atom(reason)))
        }
    }
}

/// Perform at most one successful non-blocking syscall. `EINTR` is retried
/// because it transferred no bytes; socket backpressure returns select state.
fn try_sendfile_now(
    sock_fd: std::os::fd::BorrowedFd<'_>,
    file_fd: std::os::fd::BorrowedFd<'_>,
    offset: u64,
    count: u64,
) -> SendfileAttempt {
    if offset == u64::MAX {
        return SendfileAttempt::Failed("einval");
    }
    const CHUNK: u64 = 128 * 1024;
    // The public whole-file form passes Count=0. Snapshotting the regular
    // file's current length lets a single successful syscall identify EOF and
    // return `{ok, N}` immediately for small files instead of inventing an
    // extra continuation solely to probe EOF.
    let remaining = if count == 0 {
        match rustix::fs::fstat(file_fd) {
            Ok(stat) if stat.st_size >= 0 => (stat.st_size as u64).saturating_sub(offset),
            Ok(_) => 0,
            Err(error) => {
                let error: io::Error = error.into();
                return SendfileAttempt::Failed(io_reason(&error));
            }
        }
    } else {
        count
    };
    let want = std::cmp::min(remaining, CHUNK) as usize;
    if want == 0 {
        return SendfileAttempt::Complete(0);
    }
    let mut file_offset = offset;
    loop {
        match rustix::fs::sendfile(sock_fd, file_fd, Some(&mut file_offset), want) {
            Ok(0) => return SendfileAttempt::Complete(0),
            Ok(bytes) if bytes as u64 == remaining => {
                return SendfileAttempt::Complete(bytes as u64);
            }
            Ok(bytes) => return SendfileAttempt::Select(bytes as u64),
            Err(error)
                if error == rustix::io::Errno::AGAIN || error == rustix::io::Errno::WOULDBLOCK =>
            {
                return SendfileAttempt::Select(0);
            }
            Err(error) if error == rustix::io::Errno::INTR => continue,
            Err(error) => {
                let error: io::Error = error.into();
                return SendfileAttempt::Failed(io_reason(&error));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn test_pid(registry: &PrimSocketRegistry, id: u32) -> Pid {
        registry
            .identity_domain
            .mint_pid(id, 0)
            .expect("valid test pid")
    }

    fn opened_ref(result: &Term) -> Term {
        match result.view() {
            ReprView::Tuple(elements) if elements.len() == 2 => elements[1].clone(),
            _ => panic!("expected {{ok, Ref}}, got {result:?}"),
        }
    }

    fn ok_value(result: &Term) -> Term {
        match result.view() {
            ReprView::Tuple(elements)
                if elements.len() == 2 && atom_name(&elements[0]) == Some("ok") =>
            {
                elements[1].clone()
            }
            _ => panic!("expected {{ok, Value}}, got {result:?}"),
        }
    }

    fn returned_term(result: Result<NativeOutcome, Exception>) -> Term {
        match result.expect("BIF outcome") {
            NativeOutcome::Return(term) => term,
            NativeOutcome::Trap(_) => panic!("off-slot option call unexpectedly trapped"),
            other => panic!("off-slot option call returned {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn assert_socket_abort_message(
        message: &dreamvm_resources::PidMessage,
        socket: &Term,
        handle: &Term,
    ) {
        let expected_socket = socket_ref_identity(socket).expect("socket reference");
        let ReprView::Ref(expected_handle) = handle.view() else {
            panic!("select handle is a reference")
        };
        let (payload, token, priority) = message.message.clone().into_parts();
        assert!(matches!(token, StagedToken::Preserve));
        assert!(!priority);
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("socket notification is a destination recipe")
        };
        match recipe.as_ref() {
            OwnedMessageBuildRecipe::SocketSelect {
                socket,
                event: SocketSelectEvent::Abort { handle, reason },
            } => {
                assert_eq!(socket, &expected_socket);
                assert_eq!(handle, expected_handle);
                assert_eq!(reason.as_str(), "closed");
            }
            other => panic!("expected socket abort recipe, got {other:?}"),
        }
    }

    fn open_for_test(
        domain: Term,
        typ: Term,
        protocol: Term,
        opts: Term,
    ) -> Result<Term, Exception> {
        ps_open_4(domain, typ, protocol, opts).map(|(result, _registered)| result)
    }

    fn bound_udp_for_select_test() -> Term {
        let opts = Term::map_from_pairs(vec![(atom("use_registry"), atom("false"))]);
        let socket = opened_ref(
            &open_for_test(atom("inet"), atom("dgram"), atom("udp"), opts)
                .expect("open UDP socket"),
        );
        let bind = Term::map_from_pairs(vec![
            (atom("family"), atom("inet")),
            (atom("addr"), atom("loopback")),
            (atom("port"), Term::from(0i64)),
        ]);
        assert_eq!(
            bif_ps_bind_2_inner(socket.clone(), bind).expect("bind UDP socket"),
            ok()
        );
        socket
    }

    fn listening_socket_for_select_test() -> (Term, SocketAddr) {
        let opts = Term::map_from_pairs(vec![(atom("use_registry"), atom("false"))]);
        let socket = opened_ref(
            &open_for_test(atom("inet"), atom("stream"), atom("tcp"), opts).expect("open listener"),
        );
        let bind = Term::map_from_pairs(vec![
            (atom("family"), atom("inet")),
            (atom("addr"), atom("loopback")),
            (atom("port"), Term::from(0i64)),
        ]);
        assert_eq!(
            bif_ps_bind_2_inner(socket.clone(), bind).expect("bind listener"),
            ok()
        );
        assert_eq!(
            bif_ps_listen_2_inner(socket.clone(), Term::from(8i64)).expect("listen"),
            ok()
        );
        let address = {
            let slot = get_slot(&socket).expect("listener slot");
            let state = slot.state.lock().expect("listener state");
            match &*state {
                SockState::Listener(listener) => listener.local_addr().expect("listener address"),
                _ => panic!("expected listener socket"),
            }
        };
        (socket, address)
    }

    fn stream_socket_for_select_test() -> Term {
        let opts = Term::map_from_pairs(vec![(atom("use_registry"), atom("false"))]);
        opened_ref(
            &open_for_test(atom("inet"), atom("stream"), atom("tcp"), opts)
                .expect("open stream socket"),
        )
    }

    fn connect_return(socket: Term, handle: Term, address: SocketAddr) -> Term {
        returned_term(bif_ps_connect_3_inner(
            socket,
            handle,
            sockaddr_term(&address),
        ))
    }

    fn accept_return(socket: Term, handle: Term) -> Term {
        returned_term(bif_ps_accept_2_inner(socket, handle))
    }

    fn assert_accepted(result: &Term) -> Term {
        assert!(
            matches!(result.view(), ReprView::Tuple(elements)
                if elements.len() == 2
                    && atom_name(&elements[0]) == Some("ok")
                    && matches!(elements[1].view(), ReprView::Ref(_))),
            "expected accepted socket, got {result:?}"
        );
        opened_ref(result)
    }

    fn recvfrom_return(socket: Term, handle: Term) -> Term {
        returned_term(bif_ps_recvfrom_4_inner(
            socket,
            Term::from(4i64),
            Term::nil(),
            handle,
        ))
    }

    fn connected_stream_for_select_test(
        registry: &Arc<PrimSocketRegistry>,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> (Term, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let peer = std::net::TcpStream::connect(listener.local_addr().expect("listener address"))
            .expect("connect peer");
        let accepted = listener.accept().expect("accept stream").0;
        accepted.set_nonblocking(true).expect("nonblocking stream");
        socket2::SockRef::from(&accepted)
            .set_send_buffer_size(4 * 1024)
            .expect("small send buffer");
        let stream = TcpStream::from_std(accepted).expect("tokio stream");
        let socket = register_accepted(
            registry,
            inbox,
            stream,
            SockIdentity {
                domain: SockDomain::Inet,
                typ: SockType::Stream,
                protocol: libc::IPPROTO_TCP,
            },
            Some(owner.clone()),
            false,
        );
        (socket, peer)
    }

    /// Fill the host send buffer until Tokio observes `WouldBlock`, returning
    /// the exact number of bytes the peer can drain to make it writable again.
    fn fill_stream_send_buffer(socket: &Term) -> usize {
        let slot = get_slot(socket).expect("live stream slot");
        let wr = {
            let state = slot.state.lock().expect("slot state");
            match &*state {
                SockState::Stream(stream) => Arc::clone(&stream.wr),
                _ => panic!("expected stream socket"),
            }
        };
        let chunk = [0x5au8; 64 * 1024];
        let mut written = 0;
        for _ in 0..512 {
            match try_write_now(&wr, &chunk, 0) {
                WriteNow::Complete(count) | WriteNow::Partial(count) => {
                    assert!(count > 0, "host reported a zero-byte stream write");
                    written += count;
                }
                WriteNow::WouldBlock => return written,
                WriteNow::Error(error) => panic!("fill send buffer: {error}"),
            }
        }
        panic!("stream send buffer accepted more than 32 MiB without blocking")
    }

    fn send_return(socket: Term, handle: Term) -> Term {
        returned_term(bif_ps_send_4_inner(
            socket,
            Term::binary(b"data".to_vec()),
            Term::nil(),
            handle,
        ))
    }

    fn recv_return(socket: Term, length: usize, handle: Term) -> Term {
        returned_term(bif_ps_recv_4_inner(
            socket,
            Term::from(length as i64),
            Term::nil(),
            handle,
        ))
    }

    fn assert_recv_data(result: &Term, expected: &[u8]) {
        assert!(
            matches!(result.view(), ReprView::Tuple(elements)
                if elements.len() == 2
                    && atom_name(&elements[0]) == Some("ok")
                    && matches!(elements[1].view(), ReprView::Binary(data) if data == expected)),
            "expected receive data {expected:?}, got {result:?}"
        );
    }

    fn assert_blocked_send(result: &Term) {
        assert!(
            matches!(result.view(), ReprView::Tuple(elements)
                if elements.len() == 2
                    && atom_name(&elements[0]) == Some("select")
                    && matches!(elements[1].view(), ReprView::Int(0))),
            "expected {{select, 0}}, got {result:?}"
        );
    }

    /// Receive one datagram on an inet test descriptor.
    async fn test_udp_recv_from(
        socket: &ModernDatagram,
        buf: &mut [u8],
    ) -> io::Result<(usize, SocketAddr)> {
        match socket {
            ModernDatagram::Inet(socket) => socket.recv_from(buf).await,
            ModernDatagram::Unix(_) => panic!("expected an inet UDP descriptor"),
        }
    }

    fn udp_local_addr(socket: &Term) -> SocketAddr {
        let slot = get_slot(socket).expect("live UDP slot");
        let state = slot.state.lock().expect("slot");
        match &*state {
            SockState::Udp(udp) => match udp.local_endpoint() {
                Some(SocketEndpoint::Inet(address)) => address,
                other => panic!("expected a bound inet UDP socket, got {other:?}"),
            },
            _ => panic!("expected bound UDP socket"),
        }
    }

    fn arm_sendto_select_for_test(socket: &Term, handle: &Term, owner: Pid) {
        let slot = get_slot(socket).expect("live UDP slot");
        let udp = {
            let state = slot.state.lock().expect("slot");
            match &*state {
                SockState::Udp(udp) => Arc::clone(udp),
                _ => panic!("expected bound UDP socket"),
            }
        };
        arm_sendto_ready(&slot, socket, handle, owner, udp);
    }

    fn sendto_continuation(address: SocketAddr) -> Term {
        let address = sockaddr_term(&address);
        Term::tuple(vec![address.clone(), address, Term::from(0i64)])
    }

    #[test]
    fn parse_sockaddr_inet_tuple_roundtrips() {
        let m = Term::map_from_pairs(vec![
            (atom("family"), atom("inet")),
            (atom("port"), Term::from(8080i64)),
            (
                atom("addr"),
                Term::tuple(vec![
                    Term::from(127i64),
                    Term::from(0i64),
                    Term::from(0i64),
                    Term::from(1i64),
                ]),
            ),
        ]);
        let sa = parse_sockaddr(&m).expect("parse");
        assert_eq!(sa, "127.0.0.1:8080".parse().unwrap());
    }

    #[test]
    fn parse_sockaddr_any_and_loopback_atoms() {
        let mk = |addr: Term| {
            Term::map_from_pairs(vec![
                (atom("family"), atom("inet")),
                (atom("port"), Term::from(0i64)),
                (atom("addr"), addr),
            ])
        };
        assert_eq!(
            parse_sockaddr(&mk(atom("any"))).unwrap(),
            "0.0.0.0:0".parse().unwrap()
        );
        assert_eq!(
            parse_sockaddr(&mk(atom("loopback"))).unwrap(),
            "127.0.0.1:0".parse().unwrap()
        );
    }

    #[test]
    fn sockaddr_term_builds_family_port_addr() {
        let sa: SocketAddr = "10.0.0.5:9000".parse().unwrap();
        let t = sockaddr_term(&sa);
        assert_eq!(
            map_get(&t, "family").and_then(|f| atom_name(&f).map(str::to_string)),
            Some("inet".to_string())
        );
        assert!(matches!(
            map_get(&t, "port").unwrap().view(),
            ReprView::Int(9000)
        ));
        let addr = map_get(&t, "addr").unwrap();
        match addr.view() {
            ReprView::Tuple(e) => {
                assert_eq!(e.len(), 4);
                assert!(matches!(e[0].view(), ReprView::Int(10)));
                assert!(matches!(e[3].view(), ReprView::Int(5)));
            }
            _ => panic!("addr not a tuple"),
        }
    }

    #[test]
    fn iodata_bytes_flattens_binary() {
        assert_eq!(
            iodata_bytes(&Term::binary(b"abc".to_vec())),
            Some(b"abc".to_vec())
        );
    }

    #[test]
    fn local_sockaddr_encodes_unicode_chardata_without_recursion() {
        let mut path = term_list([Term::from(945i64)]);
        for _ in 0..16_384 {
            path = term_list([path]);
        }
        let address =
            Term::map_from_pairs(vec![(atom("family"), atom("local")), (atom("path"), path)]);
        match parse_socket_endpoint(&address) {
            Ok(SocketEndpoint::Local(bytes)) => assert_eq!(bytes, "α".as_bytes()),
            _ => panic!("deep local chardata did not encode"),
        }
    }

    #[test]
    fn local_sockaddr_validates_path_before_map_keys_and_host_limits() {
        let missing = Term::map_from_pairs(vec![(atom("family"), atom("local"))]);
        match parse_socket_endpoint(&missing) {
            Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
                assert_eq!(error, invalid_local_path(missing));
            }
            _ => panic!("missing local path did not return the structured error"),
        }

        let too_many = term_list((0..256).map(|_| Term::from(b'a' as i64)));
        let oversized = Term::map_from_pairs(vec![
            (atom("family"), atom("local")),
            (atom("path"), too_many),
            (atom("extra"), atom("ignored_until_path_is_valid")),
        ]);
        match parse_socket_endpoint(&oversized) {
            Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
                assert_eq!(error, invalid_local_path(oversized));
            }
            _ => panic!("top-level path cap did not precede key validation"),
        }

        let extra = Term::map_from_pairs(vec![
            (atom("family"), atom("local")),
            (atom("path"), Term::binary(b"ok".to_vec())),
            (atom("extra"), atom("rejected")),
        ]);
        let expected = err_invalid(Term::tuple(vec![
            atom("sockaddr"),
            Term::tuple(vec![atom("keys"), term_list([atom("extra")])]),
            extra.clone(),
        ]));
        match parse_socket_endpoint(&extra) {
            Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
                assert_eq!(error, expected)
            }
            _ => panic!("extra local sockaddr key was accepted"),
        }
    }

    #[test]
    fn local_sockaddr_bignum_characters_are_structured_unicode_errors() {
        use num_bigint::BigInt;

        let positive = BigInt::from(1u8) << 100u32;
        for value in [positive.clone(), -positive] {
            let path = term_list([Term::bigint(value)]);
            let address = Term::map_from_pairs(vec![
                (atom("family"), atom("local")),
                (atom("path"), path.clone()),
            ]);
            let expected = err_invalid(Term::tuple(vec![atom("path"), path]));
            match parse_socket_endpoint(&address) {
                Err(SockaddrParseError::Encode(error) | SockaddrParseError::Host(error)) => {
                    assert_eq!(error, expected)
                }
                _ => panic!("bignum character did not return the Unicode path error"),
            }
        }
    }

    #[test]
    fn ref_key_roundtrips_through_mint() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (t, key) = mint_ref_in(&registry);
        assert_eq!(ref_key_in(&registry, &t), Some(key));
    }

    #[test]
    fn contextless_open_fails_before_host_or_registry_allocation() {
        clear_current_prim_socket_registry();
        let uninstalled = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let before_attempts = HOST_SOCKET_OPEN_ATTEMPTS.with(std::cell::Cell::get);

        let error = ps_open_4(
            atom("inet"),
            atom("stream"),
            atom("tcp"),
            Term::map_from_pairs(Vec::new()),
        )
        .expect_err("contextless prim_socket open must fail closed");

        assert!(
            matches!(error.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "system_limit")
        );
        assert_eq!(
            HOST_SOCKET_OPEN_ATTEMPTS.with(std::cell::Cell::get),
            before_attempts,
            "contextless open reached socket(2)"
        );
        assert_eq!(uninstalled.global_counters().num_sockets, 0);
        assert!(current_prim_socket_registry().is_none());
    }

    #[test]
    fn contextless_lookup_and_info_fail_closed() {
        clear_current_prim_socket_registry();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let handle = Term::reference(domain.mint_ref([71, 0, 0]).expect("valid test ref"));
        let is_system_limit = |error: &Exception| matches!(error.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "system_limit");

        assert!(get_slot(&handle).is_none());
        assert!(is_system_limit(
            &bif_ps_info_1_inner(handle.clone()).unwrap_err()
        ));
        assert!(is_system_limit(&bif_ps_close_1_inner(handle).unwrap_err()));
        assert!(is_system_limit(
            &bif_ps_use_registry_1_inner(atom("true")).unwrap_err()
        ));
    }

    #[test]
    fn exact_visible_external_ref_is_not_a_local_socket_handle() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (local, key) = mint_ref_in(&registry);
        let ReprView::Ref(reference) = local.view() else {
            panic!("socket handle must be a reference");
        };
        let external = Term::reference(dreamvm_term::Ref::external(reference.to_erly()));

        assert_eq!(external, local, "the BEAM-visible reference is exact");
        assert_eq!(ref_key_in(&registry, &local), Some(key));
        assert_eq!(ref_key_in(&registry, &external), None);
    }

    #[test]
    fn ref_key_keeps_the_counter_high_word() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&registry));
        let term_for = |counter| {
            let words = dreamvm_term::ref_counter_words(counter);
            Term::reference(
                registry
                    .identity_domain
                    .mint_ref(words)
                    .expect("valid socket ref"),
            )
        };

        let low = term_for(0);
        let high = term_for(1_u64 << 32);
        assert_ne!(ref_key(&low), ref_key(&high));
        assert_eq!(ref_key(&high), Some([0, 0, 1]));
        clear_current_prim_socket_registry();
    }

    #[test]
    fn operation_queue_withholds_ready_successor_until_fifo_promotion() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        let owner1 = test_pid(&registry, 70);
        let owner2 = test_pid(&registry, 71);
        let (handle1, _) = mint_ref();
        let (handle2, _) = mint_ref();
        let (socket, _) = mint_ref();
        let queue = Mutex::new(OperationQueue::default());
        let pending = Mutex::new(HashMap::new());

        assert!(matches!(
            admit_operation(&queue, &pending, &handle1, owner1.clone()),
            QueueAdmission::Active(_)
        ));
        let second = match admit_operation(&queue, &pending, &handle2, owner2.clone()) {
            QueueAdmission::Waiting(registration) => registration,
            _ => panic!("second requestor must join the FIFO"),
        };
        queue_select_notification(
            &second,
            socket_ref_identity(&socket).expect("test socket is a ref"),
            SelectNotification::Select,
        );
        assert!(
            inbox.drain().is_empty(),
            "queued readiness escaped before head promotion"
        );

        complete_operation(&queue, &pending, Some(&owner1));
        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner2);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(&socket, "select", handle2)
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let state = second.state.lock().expect("select state");
            let SelectRegistrationState::NotificationQueued(queued) = &*state else {
                panic!("promoted readiness must remain cancellation-addressable");
            };
            assert!(messages[0].message.same_publication(queued));
        }

        retire_owner_operation(&queue, &pending, &owner2);
        assert!(pending.lock().expect("pending queue").is_empty());
        assert!(queue.lock().expect("operation queue").current.is_none());
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    /// `recv_terminal` mirrors `socket.erl` `recv_error/2`: the bare
    /// `{error, Reason}` when nothing arrived, and the partial-data shape
    /// `{error, {Reason, Data}}` when bytes preceded the terminal condition.
    #[test]
    fn recv_terminal_shapes_match_socket_erl() {
        assert_eq!(
            recv_terminal("econnreset", Vec::new()),
            err_atom("econnreset")
        );
        assert_eq!(recv_terminal("closed", Vec::new()), err_atom("closed"));
        assert_eq!(
            recv_terminal("closed", b"ab".to_vec()),
            Term::tuple(vec![
                atom("error"),
                Term::tuple(vec![atom("closed"), Term::binary(b"ab".to_vec())]),
            ])
        );
    }

    /// A real peer RST must surface on the modern stream read as the specific
    /// errno atom (`econnreset`), not the bare `closed` DREAM collapsed every
    /// read failure to before this fix. The RST is driven by a plain `socket2`
    /// client with `SO_LINGER 0`: unlike tokio's split write half (which sends a
    /// graceful FIN on drop), a `socket2` socket's abortive close issues a
    /// genuine RST, so `try_read_now`'s `recv(2)` sees `ECONNRESET` and
    /// `io_reason` maps it -- matching OTP's `recv_check_fail` (`{error,
    /// econnreset}`).
    #[test]
    fn try_read_now_maps_peer_reset_to_econnreset() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let addr = listener.local_addr().expect("listener address");

        let client = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .expect("client socket");
        client.connect(&addr.into()).expect("client connect");
        let (accepted, _peer) = listener.accept().expect("accept");
        accepted.set_nonblocking(true).expect("server nonblocking");
        let server = TcpStream::from_std(accepted).expect("tokio server stream");
        let (rd, _wr) = server.into_split();
        let rd = Arc::new(tokio::sync::Mutex::new(ModernReadHalf::Tcp(rd)));

        // Abortive close: SO_LINGER 0 makes close(2) send RST, not FIN.
        client.set_linger(Some(Duration::ZERO)).expect("linger 0");
        drop(client);

        // The RST is near-instant on loopback, but poll a bounded number of
        // times so a slow scheduler cannot flake the test into the pre-RST
        // WouldBlock window.
        let mut last = None;
        for _ in 0..100 {
            let plan = (1, OTP_RECV_BUFFER_SIZE_DEFAULT);
            let buffers = prepare_stream_read(0, plan).expect("receive buffer");
            match try_read_now(&rd, 0, plan, 0, buffers) {
                ReadNow::WouldBlock(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                other => {
                    last = Some(other);
                    break;
                }
            }
        }
        match last {
            Some(ReadNow::Error(reason, partial)) => {
                assert_eq!(
                    reason, "econnreset",
                    "a peer RST must map to econnreset, not a bare closed"
                );
                assert!(partial.is_empty(), "no bytes were sent before the RST");
            }
            Some(ReadNow::Eof(_)) => {
                panic!("peer RST collapsed to EOF/closed instead of econnreset")
            }
            Some(ReadNow::Data(_)) => panic!("unexpected data on a reset connection"),
            _ => panic!("no terminal read result observed within the RST poll window"),
        }
    }

    #[test]
    fn connect_cancel_stops_armed_writability_without_dropping_socket() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 57);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = stream_socket_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            connect_return(
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            atom("select")
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("connect"), handle.clone())
                .expect("cancel connect"),
            ok()
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("connect"), handle).expect("repeat cancel"),
            atom("not_found")
        );
        assert!(matches!(
            &*get_slot(&socket)
                .expect("socket slot")
                .state
                .lock()
                .expect("socket state"),
            SockState::Raw(_)
        ));

        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a connect readiness notification"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn connect_cancel_removes_select_already_queued_and_releases_logical_state() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 58);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = stream_socket_for_select_test();
        let (handle, key) = mint_ref();
        assert_eq!(
            connect_return(
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            atom("select")
        );
        let registration = get_slot(&socket)
            .expect("socket slot")
            .pending_connect
            .lock()
            .expect("pending connect")
            .get(&key)
            .cloned()
            .expect("connect registration");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("connect state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("writability task did not queue connect select");
        });

        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("connect"), handle)
                .expect("cancel queued connect"),
            atom("select_sent")
        );
        assert!(
            inbox.drain().is_empty(),
            "queued connect select survived cancellation"
        );
        assert!(matches!(
            &*get_slot(&socket)
                .expect("socket slot")
                .state
                .lock()
                .expect("socket state"),
            SockState::Raw(_)
        ));

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_connect_and_stops_writability() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 59);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = stream_socket_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            connect_return(
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            atom("select")
        );
        assert_eq!(returned_term(bif_ps_close_1_inner(socket.clone())), ok());

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(&socket, "abort", Term::tuple(vec![handle, atom("closed")]))
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_connect() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 60);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = stream_socket_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            connect_return(
                socket.clone(),
                handle,
                listener.local_addr().expect("listener address")
            ),
            atom("select")
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(get_slot(&socket).is_none());
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a connect lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn accept_cancel_stops_armed_readiness_without_dequeuing_connection() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 53);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let (listener, address) = listening_socket_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            accept_return(listener.clone(), handle.clone()),
            atom("select")
        );
        assert_eq!(
            bif_ps_cancel_3_inner(listener.clone(), atom("accept"), handle.clone())
                .expect("cancel accept"),
            ok()
        );
        assert_eq!(
            bif_ps_cancel_3_inner(listener.clone(), atom("accept"), handle).expect("repeat cancel"),
            atom("not_found")
        );

        let _peer = std::net::TcpStream::connect(address).expect("connect peer");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left an accept readiness notification"
        );
        let accepted = assert_accepted(&accept_return(listener.clone(), atom("zero")));

        let _ = bif_ps_close_1_inner(accepted);
        let _ = bif_ps_close_1_inner(listener);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn accept_cancel_removes_select_already_queued_without_dequeuing_connection() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 54);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let (listener, address) = listening_socket_for_select_test();
        let (handle, key) = mint_ref();
        assert_eq!(
            accept_return(listener.clone(), handle.clone()),
            atom("select")
        );
        let registration = get_slot(&listener)
            .expect("listener slot")
            .pending_accept
            .lock()
            .expect("pending accept")
            .get(&key)
            .cloned()
            .expect("accept registration");
        let _peer = std::net::TcpStream::connect(address).expect("connect peer");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("accept state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("readiness task did not queue accept select");
        });

        assert_eq!(
            bif_ps_cancel_3_inner(listener.clone(), atom("accept"), handle)
                .expect("cancel queued accept"),
            atom("select_sent")
        );
        assert!(
            inbox.drain().is_empty(),
            "queued accept select survived cancellation"
        );
        let accepted = assert_accepted(&accept_return(listener.clone(), atom("zero")));

        let _ = bif_ps_close_1_inner(accepted);
        let _ = bif_ps_close_1_inner(listener);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_listener_aborts_pending_accept_and_stops_readiness() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 55);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, _address) = listening_socket_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            accept_return(listener.clone(), handle.clone()),
            atom("select")
        );
        assert_eq!(returned_term(bif_ps_close_1_inner(listener.clone())), ok());

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(
                &listener,
                "abort",
                Term::tuple(vec![handle, atom("closed")])
            )
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&messages[0], &listener, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_accept() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 56);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, _address) = listening_socket_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(accept_return(listener.clone(), handle), atom("select"));
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(get_slot(&listener).is_none());
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted an accept lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendto_public_entrypoints_preserve_the_continuation_contract() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 61);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(inbox);
        async_bif::set_current_pid(owner);

        let receiver = bound_udp_for_select_test();
        let sender = bound_udp_for_select_test();
        let destination = udp_local_addr(&receiver);
        let receiver_udp = {
            let slot = get_slot(&receiver).expect("receiver slot");
            let state = slot.state.lock().expect("receiver state");
            match &*state {
                SockState::Udp(udp) => match udp.as_ref() {
                    ModernDatagram::Inet(_) => Arc::clone(udp),
                    ModernDatagram::Unix(_) => panic!("expected an inet UDP receiver"),
                },
                _ => panic!("expected UDP receiver"),
            }
        };
        let (first_handle, _) = mint_ref();
        assert_eq!(
            returned_term(bif_ps_sendto_5_inner(
                sender.clone(),
                Term::binary(b"first".to_vec()),
                sockaddr_term(&destination),
                Term::nil(),
                first_handle,
            )),
            ok()
        );
        let mut first = [0u8; 16];
        let (first_len, _) = runtime
            .block_on(test_udp_recv_from(&receiver_udp, &mut first))
            .expect("receive initial sendto");
        assert_eq!(&first[..first_len], b"first");

        let (continuation_handle, _) = mint_ref();
        assert_eq!(
            returned_term(bif_ps_sendto_4_inner(
                sender.clone(),
                Term::binary(b"continued".to_vec()),
                sendto_continuation(destination),
                continuation_handle,
            )),
            ok()
        );
        let mut continued = [0u8; 16];
        let (continued_len, _) = runtime
            .block_on(test_udp_recv_from(&receiver_udp, &mut continued))
            .expect("receive continued sendto");
        assert_eq!(&continued[..continued_len], b"continued");

        let _ = bif_ps_close_1_inner(sender);
        let _ = bif_ps_close_1_inner(receiver);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendto_cancel_wins_before_writability_task_poll() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 62);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = bound_udp_for_select_test();
        let (handle, _) = mint_ref();
        arm_sendto_select_for_test(&socket, &handle, owner);
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("sendto"), handle.clone())
                .expect("cancel sendto"),
            ok()
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("sendto"), handle).expect("repeat cancel"),
            atom("not_found")
        );

        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a late sendto notification"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendto_cancel_removes_writability_already_queued() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 63);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = bound_udp_for_select_test();
        let (handle, key) = mint_ref();
        arm_sendto_select_for_test(&socket, &handle, owner);
        let registration = get_slot(&socket)
            .expect("slot")
            .pending_send
            .lock()
            .expect("pending sendto")
            .get(&key)
            .cloned()
            .expect("sendto registration");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("sendto state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("writability task did not queue sendto select");
        });

        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("sendto"), handle)
                .expect("cancel queued sendto"),
            atom("select_sent")
        );
        assert!(
            inbox.drain().is_empty(),
            "queued sendto select survived cancellation"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_and_owner_cleanup_retire_pending_sendto() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 64);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let closed = bound_udp_for_select_test();
        let (close_handle, _) = mint_ref();
        arm_sendto_select_for_test(&closed, &close_handle, owner.clone());
        assert_eq!(returned_term(bif_ps_close_1_inner(closed.clone())), ok());
        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(
                &closed,
                "abort",
                Term::tuple(vec![close_handle, atom("closed")])
            )
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&messages[0], &closed, &close_handle);

        let cleaned = bound_udp_for_select_test();
        let (cleanup_handle, _) = mint_ref();
        arm_sendto_select_for_test(&cleaned, &cleanup_handle, owner.clone());
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(get_slot(&cleaned).is_none());
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a sendto lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn recvfrom_cancel_stops_armed_readiness_without_consuming_datagram() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 41);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let socket = bound_udp_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            recvfrom_return(socket.clone(), handle.clone()),
            atom("select")
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("recvfrom"), handle.clone())
                .expect("cancel recvfrom"),
            ok()
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("recvfrom"), handle).expect("repeat cancel"),
            atom("not_found")
        );

        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender
            .send_to(b"data", udp_local_addr(&socket))
            .expect("send datagram");
        runtime.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(20)).await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a select notification"
        );

        let received = recvfrom_return(socket.clone(), atom("zero"));
        assert!(
            matches!(received.view(), ReprView::Tuple(elements)
                if atom_name(&elements[0]) == Some("ok")
                    && matches!(elements[1].view(), ReprView::Tuple(source_data)
                        if matches!(source_data[1].view(), ReprView::Binary(data) if data == b"data"))),
            "canceled readiness consumed the next datagram: {received:?}"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn recvfrom_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 42);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let socket = bound_udp_for_select_test();
        let (handle, key) = mint_ref();
        assert_eq!(
            recvfrom_return(socket.clone(), handle.clone()),
            atom("select")
        );
        let registration = get_slot(&socket)
            .expect("slot")
            .pending_recvfrom
            .lock()
            .expect("pending")
            .get(&key)
            .cloned()
            .expect("registration");
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender
            .send_to(b"ping", udp_local_addr(&socket))
            .expect("send datagram");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("readiness task did not queue select");
        });

        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("recvfrom"), handle)
                .expect("cancel queued recvfrom"),
            atom("select_sent")
        );
        assert!(
            inbox.drain().is_empty(),
            "queued select survived cancellation"
        );
        let received = recvfrom_return(socket.clone(), atom("zero"));
        assert!(
            matches!(received.view(), ReprView::Tuple(elements)
                if atom_name(&elements[0]) == Some("ok")),
            "readiness notification consumed the datagram: {received:?}"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_recvfrom_and_stops_readiness() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 43);
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = bound_udp_for_select_test();
        let (handle, _) = mint_ref();
        assert_eq!(
            recvfrom_return(socket.clone(), handle.clone()),
            atom("select")
        );
        assert_eq!(returned_term(bif_ps_close_1_inner(socket.clone())), ok());

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(&socket, "abort", Term::tuple(vec![handle, atom("closed")]))
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn recv_cancel_stops_armed_readiness_without_consuming_stream_data() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 48);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let (handle, _) = mint_ref();
        assert_eq!(
            recv_return(socket.clone(), 4, handle.clone()),
            atom("select")
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("recv"), handle.clone())
                .expect("cancel recv"),
            ok()
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("recv"), handle).expect("repeat cancel"),
            atom("not_found")
        );

        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a receive readiness notification"
        );
        assert_recv_data(&recv_return(socket.clone(), 4, atom("zero")), b"data");

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn recv_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 49);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let (handle, key) = mint_ref();
        assert_eq!(
            recv_return(socket.clone(), 4, handle.clone()),
            atom("select")
        );
        let registration = get_slot(&socket)
            .expect("slot")
            .pending_recv
            .lock()
            .expect("pending recv")
            .get(&key)
            .cloned()
            .expect("recv registration");
        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    &*registration.state.lock().expect("recv state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("readiness task did not queue select");
        });

        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("recv"), handle)
                .expect("cancel queued recv"),
            atom("select_sent")
        );
        assert!(
            inbox.drain().is_empty(),
            "queued receive select survived cancellation"
        );
        assert_recv_data(&recv_return(socket.clone(), 4, atom("zero")), b"data");

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_recv_and_stops_readiness() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 50);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, _peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let (handle, _) = mint_ref();
        assert_eq!(
            recv_return(socket.clone(), 4, handle.clone()),
            atom("select")
        );
        assert_eq!(returned_term(bif_ps_close_1_inner(socket.clone())), ok());

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(&socket, "abort", Term::tuple(vec![handle, atom("closed")]))
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_recv() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 51);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let (handle, _) = mint_ref();
        assert_eq!(recv_return(socket.clone(), 4, handle), atom("select"));
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(get_slot(&socket).is_none());

        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a receive lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn abort_handle_installation_reaps_a_task_cancelled_before_install() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(inbox);
        let owner = test_pid(&registry, 52);
        let (handle, _) = mint_ref();
        let registration = new_select_registration(&handle, owner, true);
        let task = runtime.spawn(std::future::pending::<()>());

        assert_eq!(
            cancel_select_registration(&registration),
            CancelSelectResult::Ok
        );
        install_select_abort(&registration, task.abort_handle());
        runtime.block_on(async {
            assert!(
                task.await
                    .expect_err("cancelled task completed")
                    .is_cancelled(),
                "late-installed task was not reaped"
            );
        });

        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn send_cancel_stops_armed_writability_without_writing_abandoned_data() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 44);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let queued_bytes = fill_stream_send_buffer(&socket);
        let (handle, _) = mint_ref();
        assert_blocked_send(&send_return(socket.clone(), handle.clone()));
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("send"), handle.clone())
                .expect("cancel send"),
            ok()
        );
        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("send"), handle).expect("repeat cancel"),
            atom("not_found")
        );

        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a send readiness notification"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn send_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 45);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let queued_bytes = fill_stream_send_buffer(&socket);
        let (handle, key) = mint_ref();
        assert_blocked_send(&send_return(socket.clone(), handle.clone()));
        let registration = get_slot(&socket)
            .expect("slot")
            .pending_send
            .lock()
            .expect("pending send")
            .get(&key)
            .cloned()
            .expect("send registration");
        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async {
            for _ in 0..100 {
                if matches!(
                    *registration.state.lock().expect("send state"),
                    SelectRegistrationState::NotificationQueued(_)
                ) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            panic!("writability task did not queue select");
        });

        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("send"), handle)
                .expect("cancel queued send"),
            atom("select_sent")
        );
        assert!(
            inbox.drain().is_empty(),
            "queued send select survived cancellation"
        );

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_send_and_stops_writability() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 46);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, _peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        fill_stream_send_buffer(&socket);
        let (handle, _) = mint_ref();
        assert_blocked_send(&send_return(socket.clone(), handle.clone()));
        assert_eq!(returned_term(bif_ps_close_1_inner(socket.clone())), ok());

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            messages[0].msg.as_term(),
            &socket_async_msg(&socket, "abort", Term::tuple(vec![handle, atom("closed")]))
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&messages[0], &socket, &handle);

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn owner_cleanup_silently_retires_pending_send() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 47);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let queued_bytes = fill_stream_send_buffer(&socket);
        let (handle, _) = mint_ref();
        assert_blocked_send(&send_return(socket.clone(), handle));
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(get_slot(&socket).is_none());

        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "owner cleanup emitted a send lifecycle notification"
        );

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn sendfile_cancel_drops_retained_file_and_stops_writability() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 73);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (socket, mut peer) = connected_stream_for_select_test(&registry, &inbox, &owner);
        let queued_bytes = fill_stream_send_buffer(&socket);
        let slot = get_slot(&socket).expect("slot");
        let wr = {
            let state = slot.state.lock().expect("state");
            match &*state {
                SockState::Stream(stream) => Arc::clone(&stream.wr),
                _ => panic!("expected stream"),
            }
        };
        *slot.active_sendfile.lock().expect("active sendfile") = Some(ActiveSendfile {
            file_fd: Arc::new(
                std::fs::File::open("/dev/null")
                    .expect("open /dev/null")
                    .into(),
            ),
            owner: Some(owner.clone()),
        });
        let (handle, _) = mint_ref();
        arm_send_ready(&slot, &socket, &handle, owner, wr);

        assert_eq!(
            bif_ps_cancel_3_inner(socket.clone(), atom("sendfile"), handle)
                .expect("cancel sendfile"),
            ok()
        );
        assert!(
            slot.active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(inbox.drain().is_empty());

        let _ = bif_ps_close_1_inner(socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_and_owner_exit_reclaim_sendfile_continuation_state() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 74);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let install = |socket: &Term| {
            let slot = get_slot(socket).expect("slot");
            let wr = {
                let state = slot.state.lock().expect("state");
                match &*state {
                    SockState::Stream(stream) => Arc::clone(&stream.wr),
                    _ => panic!("expected stream"),
                }
            };
            *slot.active_sendfile.lock().expect("active sendfile") = Some(ActiveSendfile {
                file_fd: Arc::new(
                    std::fs::File::open("/dev/null")
                        .expect("open /dev/null")
                        .into(),
                ),
                owner: Some(owner.clone()),
            });
            let (handle, _) = mint_ref();
            arm_send_ready(&slot, socket, &handle, owner.clone(), wr);
            (slot, handle)
        };

        let (closed_socket, _closed_peer) =
            connected_stream_for_select_test(&registry, &inbox, &owner);
        let _ = fill_stream_send_buffer(&closed_socket);
        let (closed_slot, close_handle) = install(&closed_socket);
        assert_eq!(
            returned_term(bif_ps_close_1_inner(closed_socket.clone())),
            ok()
        );
        assert!(
            closed_slot
                .active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        let close_messages = inbox.drain();
        assert_eq!(close_messages.len(), 1);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            close_messages[0].msg.as_term(),
            &socket_async_msg(
                &closed_socket,
                "abort",
                Term::tuple(vec![close_handle, atom("closed")])
            )
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_socket_abort_message(&close_messages[0], &closed_socket, &close_handle);

        let (owned_socket, _owned_peer) =
            connected_stream_for_select_test(&registry, &inbox, &owner);
        let _ = fill_stream_send_buffer(&owned_socket);
        let (owned_slot, _owner_handle) = install(&owned_socket);
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(get_slot(&owned_socket).is_none());
        assert!(
            owned_slot
                .active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(inbox.drain().is_empty());

        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn open_protocol_encoder_matches_public_prim_socket_terms() {
        assert_eq!(protocol_number(&atom("default")), Ok(0));
        assert_eq!(protocol_number(&atom("ip")), Ok(libc::IPPROTO_IP));
        assert_eq!(protocol_number(&atom("tcp")), Ok(libc::IPPROTO_TCP));
        assert_eq!(protocol_number(&atom("udp")), Ok(libc::IPPROTO_UDP));
        assert_eq!(protocol_number(&Term::from(17i64)), Ok(17));
        assert_eq!(
            protocol_number(&Term::tuple(vec![atom("raw"), Term::from(6i64)])),
            Ok(6)
        );
        assert!(protocol_number(&atom("not_a_protocol")).is_err());
    }

    /// OTP 29.0.5 differential, captured with the `mise.toml`-pinned `erl`:
    /// `reuseaddr`, `keepalive`, `broadcast`, and `tcp:nodelay` each set to
    /// `true` and immediately read back as `{ok,true}`.
    #[test]
    fn modern_socket_boolean_options_reach_the_host_descriptor() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(registry);

        let tcp = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("stream"),
                atom("tcp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open TCP socket"),
        );
        for option in [
            socket_option("socket", "reuseaddr"),
            socket_option("socket", "keepalive"),
            socket_option("tcp", "nodelay"),
        ] {
            assert_eq!(
                returned_term(bif_ps_setopt_3_inner(
                    tcp.clone(),
                    option.clone(),
                    atom("true"),
                )),
                ok()
            );
            assert_eq!(
                bif_ps_getopt_2_inner(tcp.clone(), option).expect("get option"),
                ok_tuple(atom("true"))
            );
        }

        let udp = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("dgram"),
                atom("udp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open UDP socket"),
        );
        let broadcast = socket_option("socket", "broadcast");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                udp.clone(),
                broadcast.clone(),
                atom("true"),
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(udp.clone(), broadcast).expect("get broadcast"),
            ok_tuple(atom("true"))
        );

        // OTP 29.0.5 exposes the host's protocol-specific failures rather than
        // treating a supported option as applicable to every socket type.
        let nodelay = socket_option("tcp", "nodelay");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                udp.clone(),
                nodelay.clone(),
                atom("true"),
            )),
            err_atom("enoprotoopt")
        );
        assert_eq!(
            bif_ps_getopt_2_inner(udp.clone(), nodelay).expect("reject TCP query on UDP"),
            err_atom("enotsup")
        );

        let _ = bif_ps_close_1_inner(tcp);
        let _ = bif_ps_close_1_inner(udp);
        clear_current_prim_socket_registry();
    }

    #[test]
    fn modern_socket_listener_topology_options_reach_the_host_descriptor() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(registry);

        let ipv6 = opened_ref(
            &open_for_test(
                atom("inet6"),
                atom("stream"),
                atom("tcp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open IPv6 TCP socket"),
        );
        let v6only = socket_option("ipv6", "v6only");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv6.clone(),
                v6only.clone(),
                atom("true"),
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(ipv6.clone(), v6only.clone()).expect("get v6only"),
            ok_tuple(atom("true"))
        );

        let invalid = atom("bad");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv6.clone(),
                v6only.clone(),
                invalid.clone(),
            )),
            err_invalid(Term::tuple(vec![
                atom("socket_option"),
                v6only.clone(),
                invalid,
            ]))
        );

        #[cfg(all(
            unix,
            not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
        ))]
        {
            let reuseport = socket_option("socket", "reuseport");
            assert_eq!(
                returned_term(bif_ps_setopt_3_inner(
                    ipv6.clone(),
                    reuseport.clone(),
                    atom("true"),
                )),
                ok()
            );
            assert_eq!(
                bif_ps_getopt_2_inner(ipv6.clone(), reuseport).expect("get reuseport"),
                ok_tuple(atom("true"))
            );
        }

        let ipv4 = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("stream"),
                atom("tcp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open IPv4 TCP socket"),
        );
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv4.clone(),
                v6only.clone(),
                atom("true"),
            )),
            err_atom("enoprotoopt")
        );
        assert_eq!(
            bif_ps_getopt_2_inner(ipv4.clone(), v6only).expect("reject v6only on IPv4"),
            err_atom("enotsup")
        );

        let _ = bif_ps_close_1_inner(ipv6);
        let _ = bif_ps_close_1_inner(ipv4);
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_retains_info_snapshot_reclaimed_on_owner_exit() {
        // A closed handle still answers socket:info/1 with a map (OTP keeps the
        // NIF resource until GC); the retained snapshot is reclaimed when the
        // owning process exits, so it cannot orphan-leak past its owner.
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&registry));
        let owner = test_pid(&registry, 71);
        async_bif::set_current_pid(owner.clone());

        let socket = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("stream"),
                atom("tcp"),
                Term::map_from_pairs(vec![(atom("use_registry"), atom("false"))]),
            )
            .expect("open TCP socket"),
        );
        let key = ref_key(&socket).expect("socket ref key");

        // Live info works; after close, info/1 still returns a map (not badarg)
        // and a snapshot is retained.
        assert!(bif_ps_info_1_inner(socket.clone()).is_ok());
        assert_eq!(returned_term(bif_ps_close_1_inner(socket.clone())), ok());
        assert!(
            bif_ps_info_1_inner(socket.clone()).is_ok(),
            "info/1 on a just-closed handle returns the closed-state map"
        );
        assert!(registry.closed_info(&key).is_some());

        // The owner's exit reclaims the snapshot; info/1 then raises badarg.
        registry.close_owned_by(&owner);
        assert!(registry.closed_info(&key).is_none());
        assert!(
            bif_ps_info_1_inner(socket).is_err(),
            "a reclaimed closed handle is unknown again"
        );

        async_bif::clear_current_pid();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn modern_socket_buffer_and_linger_options_reach_the_host_descriptor() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(registry);
        let socket = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("stream"),
                atom("tcp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open TCP socket"),
        );

        for option in [
            socket_option("socket", "rcvbuf"),
            socket_option("socket", "sndbuf"),
        ] {
            assert_eq!(
                returned_term(bif_ps_setopt_3_inner(
                    socket.clone(),
                    option.clone(),
                    Term::from(4_096i64),
                )),
                ok()
            );
            let readback =
                bif_ps_getopt_2_inner(socket.clone(), option).expect("read buffer option");
            assert!(
                matches!(ok_value(&readback).view(), ReprView::Int(size) if size >= 4_096),
                "the host may normalize the requested buffer upward: {readback:?}"
            );
        }

        let linger = socket_option("socket", "linger");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                linger.clone(),
                atom("abort"),
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), linger.clone()).expect("read abort linger"),
            ok_tuple(socket_option_linger_term(Some(Duration::ZERO)))
        );
        let disabled = Term::map_from_pairs(vec![
            (atom("onoff"), atom("false")),
            (atom("linger"), Term::from(7i64)),
        ]);
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                linger.clone(),
                disabled,
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), linger.clone()).expect("read disabled linger"),
            ok_tuple(socket_option_linger_term(None))
        );

        for value in [atom("bad"), Term::from(i64::MAX)] {
            let option = socket_option("socket", "rcvbuf");
            assert_eq!(
                returned_term(bif_ps_setopt_3_inner(
                    socket.clone(),
                    option.clone(),
                    value.clone(),
                )),
                err_invalid(Term::tuple(vec![atom("socket_option"), option, value,]))
            );
        }
        let bad_linger = Term::map_from_pairs(vec![
            (atom("onoff"), atom("true")),
            (atom("linger"), Term::from(-1i64)),
        ]);
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                linger.clone(),
                bad_linger.clone(),
            )),
            err_invalid(Term::tuple(vec![
                atom("socket_option"),
                linger.clone(),
                bad_linger,
            ]))
        );

        assert_eq!(returned_term(bif_ps_close_1_inner(socket.clone())), ok());
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), linger).expect("closed get"),
            err_atom("closed")
        );
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket,
                socket_option("socket", "sndbuf"),
                Term::from(1_024i64),
            )),
            err_atom("closed")
        );
        clear_current_prim_socket_registry();
    }

    #[test]
    fn modern_socket_packet_lifetime_options_reach_the_host_descriptor() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(registry);

        let ipv4 = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("dgram"),
                atom("udp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open IPv4 UDP socket"),
        );
        let ttl = socket_option("ip", "ttl");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv4.clone(),
                ttl.clone(),
                Term::from(42i64),
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(ipv4.clone(), ttl.clone()).expect("get IPv4 TTL"),
            ok_tuple(Term::from(42i64))
        );
        let bad_ttl = atom("bad");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv4.clone(),
                ttl.clone(),
                bad_ttl.clone(),
            )),
            err_invalid(Term::tuple(vec![atom("socket_option"), ttl, bad_ttl,]))
        );

        let ipv6 = opened_ref(
            &open_for_test(
                atom("inet6"),
                atom("dgram"),
                atom("udp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open IPv6 UDP socket"),
        );
        let hops = socket_option("ipv6", "unicast_hops");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv6.clone(),
                hops.clone(),
                Term::from(37i64),
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(ipv6.clone(), hops.clone()).expect("get IPv6 hops"),
            ok_tuple(Term::from(37i64))
        );
        let out_of_range = Term::from(256i64);
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv6.clone(),
                hops.clone(),
                out_of_range.clone(),
            )),
            err_invalid(Term::tuple(vec![
                atom("socket_option"),
                hops.clone(),
                out_of_range,
            ]))
        );
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                ipv6.clone(),
                hops.clone(),
                atom("default"),
            )),
            ok()
        );

        let _ = bif_ps_close_1_inner(ipv4);
        let _ = bif_ps_close_1_inner(ipv6);
        clear_current_prim_socket_registry();
    }

    #[cfg(not(any(
        target_os = "fuchsia",
        target_os = "redox",
        target_os = "solaris",
        target_os = "illumos",
        target_os = "haiku"
    )))]
    #[test]
    fn modern_socket_ip_tos_forms_reach_the_host_descriptor() {
        assert_eq!(socket_option_ip_tos(&Term::from(184i64)), Some(184));
        for (name, code) in IP_TOS_DSCP_CODES {
            if cfg!(not(windows)) {
                assert_eq!(socket_option_ip_tos(&atom(name)), Some(*code << 2));
            }
            assert_eq!(ip_tos_dscp_term(*code), atom(name));
        }
        for (name, code) in IP_TOS_LEGACY_CODES {
            if cfg!(not(windows)) && *name != "default" {
                assert_eq!(socket_option_ip_tos(&atom(name)), Some(*code << 1));
            }
        }
        assert_eq!(socket_option_ip_tos(&atom("default")), None);
        assert_eq!(
            socket_option_ip_tos(&Term::map_from_pairs(vec![
                (atom("precedence"), atom("priority")),
                (atom("tos"), atom("throughput")),
            ])),
            Some(8)
        );
        assert_eq!(socket_option_ip_tos(&atom("bad")), None);

        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(registry);
        let socket = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("dgram"),
                atom("udp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open IPv4 UDP socket"),
        );
        let tos = socket_option("ip", "tos");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                tos.clone(),
                Term::from(184i64),
            )),
            ok()
        );
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), tos).expect("get IPv4 TOS"),
            ok_tuple(socket_option_ip_tos_term(184))
        );

        let _ = bif_ps_close_1_inner(socket);
        clear_current_prim_socket_registry();
    }

    #[test]
    fn ip_tos_codec_preserves_windows_atom_boundary() {
        let structured = Term::map_from_pairs(vec![
            (atom("precedence"), atom("priority")),
            (atom("tos"), atom("throughput")),
        ]);

        assert_eq!(
            socket_option_ip_tos_with_atom_shorthand(&Term::from(184i64), false),
            Some(184)
        );
        assert_eq!(
            socket_option_ip_tos_with_atom_shorthand(&structured, false),
            Some(8)
        );
        assert_eq!(
            socket_option_ip_tos_with_atom_shorthand(&atom("ef"), false),
            None
        );
        assert_eq!(
            socket_option_ip_tos_with_atom_shorthand(&atom("ef"), true),
            Some(184)
        );
    }

    #[test]
    fn modern_socket_options_stay_in_their_vm_registry() {
        let first = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let second = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&first));
        let socket = opened_ref(
            &open_for_test(
                atom("inet6"),
                atom("dgram"),
                atom("udp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open IPv6 UDP socket"),
        );
        let option = socket_option("ipv6", "v6only");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                option.clone(),
                atom("true"),
            )),
            ok()
        );

        set_current_prim_socket_registry(second);
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), option.clone()).expect("foreign VM get"),
            err_atom("closed")
        );
        set_current_prim_socket_registry(first);
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), option).expect("origin VM get"),
            ok_tuple(atom("true"))
        );

        let _ = bif_ps_close_1_inner(socket);
        clear_current_prim_socket_registry();
    }

    /// OTP 29.0.5 returns these structured `invalid` values. In particular,
    /// an atom-pair is not sufficient reason for `setopt` to report `ok`.
    #[test]
    fn modern_socket_setopt_rejects_read_only_unknown_and_bad_values() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(registry);
        let socket = opened_ref(
            &open_for_test(
                atom("inet"),
                atom("stream"),
                atom("tcp"),
                Term::map_from_pairs(Vec::new()),
            )
            .expect("open TCP socket"),
        );

        for option in [
            socket_option("socket", "type"),
            socket_option("socket", "dream_bogus"),
        ] {
            assert_eq!(
                returned_term(bif_ps_setopt_3_inner(
                    socket.clone(),
                    option.clone(),
                    atom("true"),
                )),
                err_invalid(Term::tuple(vec![atom("socket_option"), option]))
            );
        }

        let option = socket_option("socket", "reuseaddr");
        let value = atom("banana");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                option.clone(),
                value.clone(),
            )),
            err_invalid(Term::tuple(vec![atom("socket_option"), option, value,]))
        );

        let _ = bif_ps_close_1_inner(socket);
        clear_current_prim_socket_registry();
    }

    #[test]
    fn use_registry_activation_is_idempotent_and_emits_one_lifecycle_pair() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        set_current_prim_socket_registry(registry);
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));

        let opts = Term::map_from_pairs(vec![(atom("use_registry"), atom("false"))]);
        let socket = opened_ref(
            &open_for_test(atom("inet"), atom("stream"), atom("tcp"), opts)
                .expect("open hidden socket"),
        );
        assert!(inbox.is_empty(), "disabled open is not registered");
        assert_eq!(
            bif_ps_getopt_2_inner(socket.clone(), socket_option("otp", "use_registry"))
                .expect("get disabled state"),
            ok_tuple(atom("false"))
        );

        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                socket_option("otp", "use_registry"),
                atom("true"),
            )),
            ok()
        );
        assert_eq!(inbox.len(), 1, "activation emits one add");
        assert_eq!(
            returned_term(bif_ps_setopt_3_inner(
                socket.clone(),
                socket_option("otp", "use_registry"),
                atom("true"),
            )),
            ok()
        );
        assert_eq!(inbox.len(), 1, "repeat activation emits no duplicate");

        assert_eq!(returned_term(bif_ps_close_1_inner(socket)), ok());
        assert_eq!(inbox.len(), 2, "close emits the matching delete");
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    /// The table is the capability answer, so nothing may be reachable through
    /// `setopt`/`getopt` without being advertised, and nothing advertised may
    /// be missing an implementation.
    #[test]
    fn every_advertised_option_is_hosted_and_every_hosted_option_is_advertised() {
        for (level, _) in OPTION_LEVELS {
            let advertised = supported_option_names(level);
            let structured: &[&str] = STRUCTURED_OPTIONS
                .iter()
                .find(|(candidate, _)| *candidate == level)
                .map_or(&[], |(_, names)| *names);
            for name in &advertised {
                assert!(
                    find_plain_option(level, name).is_some() || structured.contains(name),
                    "{level}/{name} is advertised with no implementation behind it"
                );
                assert!(
                    is_supported_option_name(level, name),
                    "{level}/{name} is listed but `is_supported/2` denies it"
                );
            }
            for option in OPTION_LEVELS
                .iter()
                .find(|(candidate, _)| *candidate == level)
                .map_or::<&[PlainOpt], _>(&[], |(_, options)| *options)
                .iter()
                .filter(|option| option.hosted && option.advertised)
            {
                assert!(
                    advertised.contains(&option.name),
                    "{level}/{} is hosted but not advertised",
                    option.name
                );
                assert!(
                    !structured.contains(&option.name),
                    "{level}/{} is both a table row and a structured option",
                    option.name
                );
            }
        }
    }

    #[test]
    fn connected_stream_options_do_not_wait_for_a_pending_reader() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("listener address");
        let accept = std::thread::spawn(move || listener.accept().expect("accept").0);
        let client = std::net::TcpStream::connect(address).expect("connect");
        let accepted = accept.join().expect("accept thread");
        accepted.set_nonblocking(true).expect("set nonblocking");
        let state = make_stream_state(TcpStream::from_std(accepted).expect("tokio stream"));

        let SockState::Stream(stream) = &state else {
            unreachable!("make_stream_state always returns Stream")
        };
        let _pending_reader = stream.rd.try_lock().expect("read lock");
        assert!(
            stream.control.is_some(),
            "control descriptor was duplicated"
        );
        with_host_socket(&state, |socket| socket.set_nodelay(true)).expect("set nodelay");
        assert!(
            with_host_socket(&state, |socket| socket.nodelay()).expect("get nodelay"),
            "option state is shared with the live connected stream"
        );

        drop(client);
    }

    #[test]
    fn two_vm_prim_socket_registries_isolate_handles_and_recreation() {
        let vm_a = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let vm_b = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox_a = Arc::new(NativeMessageInbox::new());
        let inbox_b = Arc::new(NativeMessageInbox::new());
        let owner_a = test_pid(&vm_a, 1);
        let owner_b = test_pid(&vm_b, 1);
        async_bif::set_current_pid(owner_a.clone());

        set_current_prim_socket_registry(Arc::clone(&vm_a));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox_a));
        let open_a = open_for_test(
            atom("inet"),
            atom("stream"),
            atom("tcp"),
            Term::map_from_pairs(Vec::new()),
        )
        .expect("VM A open");
        let socket_a = opened_ref(&open_a);
        assert!(get_slot(&socket_a).is_some());
        assert_eq!(inbox_a.len(), 1, "VM A queued its registry add locally");
        assert_eq!(inbox_b.len(), 0);
        assert_eq!(vm_a.global_counters().num_sockets, 1);
        assert_eq!(vm_b.global_counters().num_sockets, 0);

        set_current_prim_socket_registry(Arc::clone(&vm_b));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox_b));
        async_bif::set_current_pid(owner_b.clone());
        assert!(get_slot(&socket_a).is_none());
        let closed = bif_ps_sockname_1_inner(socket_a.clone()).expect("cross-VM sockname");
        assert!(
            matches!(closed.view(), ReprView::Tuple(elements) if atom_name(&elements[1]) == Some("closed"))
        );
        let canceled = bif_ps_cancel_3_inner(socket_a.clone(), atom("recv"), Term::nil())
            .expect("cross-VM cancel");
        assert!(
            matches!(canceled.view(), ReprView::Tuple(elements) if atom_name(&elements[1]) == Some("closed"))
        );
        let open_b = open_for_test(
            atom("inet"),
            atom("stream"),
            atom("tcp"),
            Term::map_from_pairs(Vec::new()),
        )
        .expect("VM B open");
        let socket_b = opened_ref(&open_b);
        assert_eq!(inbox_a.len(), 1);
        assert_eq!(inbox_b.len(), 1, "VM B queued its registry add locally");
        assert_eq!(vm_a.global_counters().num_sockets, 1);
        assert_eq!(vm_b.global_counters().num_sockets, 1);
        assert_ne!(
            ref_key(&socket_a),
            ref_key(&socket_b),
            "socket references use the process-wide canonical counter"
        );

        set_current_prim_socket_registry(Arc::clone(&vm_a));
        assert!(get_slot(&socket_a).is_some());
        assert!(get_slot(&socket_b).is_none());
        assert_eq!(vm_a.close_owned_by(&owner_b), 0);
        assert_eq!(vm_a.close_owned_by(&owner_a), 1);
        assert_eq!(
            inbox_a.len(),
            2,
            "owner cleanup uses the socket's captured VM A inbox"
        );
        assert_eq!(inbox_b.len(), 1);
        assert_eq!(vm_a.global_counters().num_sockets, 0);
        assert_eq!(vm_b.global_counters().num_sockets, 1);

        set_current_prim_socket_registry(Arc::clone(&vm_b));
        assert!(get_slot(&socket_a).is_none());
        assert!(get_slot(&socket_b).is_some());

        clear_current_prim_socket_registry();
        drop(vm_a);
        let recreated_a = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(recreated_a);
        assert!(get_slot(&socket_a).is_none());
        assert!(get_slot(&socket_b).is_none());

        assert_eq!(vm_b.close_owned_by(&owner_a), 0);
        assert_eq!(vm_b.close_owned_by(&owner_b), 1);
        assert_eq!(inbox_b.len(), 2);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn accepted_socket_registration_uses_captured_registry_after_context_clear() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let vm_a = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let vm_b = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("listener address").port();
        let accept = std::thread::spawn(move || listener.accept().expect("accept").0);
        let client = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
        let accepted = accept.join().expect("accept thread");
        accepted
            .set_nonblocking(true)
            .expect("nonblocking accepted");
        let stream = TcpStream::from_std(accepted).expect("tokio accepted stream");
        let registry = Arc::clone(&vm_a);

        clear_current_prim_socket_registry();
        let accepted_ref = runtime
            .block_on(async move {
                tokio::spawn(async move {
                    tokio::task::yield_now().await;
                    OffHeapTerm::detach(&register_accepted(
                        &registry,
                        &native_message_inbox::current_or_fallback(),
                        stream,
                        SockIdentity {
                            domain: SockDomain::Inet,
                            typ: SockType::Stream,
                            protocol: libc::IPPROTO_TCP,
                        },
                        None,
                        true,
                    ))
                })
                .await
                .expect("registration task")
            })
            .into_term();

        set_current_prim_socket_registry(vm_b);
        assert!(get_slot(&accepted_ref).is_none());
        set_current_prim_socket_registry(Arc::clone(&vm_a));
        assert!(get_slot(&accepted_ref).is_some());
        let _ = bif_ps_close_1_inner(accepted_ref);
        drop(client);
        clear_current_prim_socket_registry();
    }
}
