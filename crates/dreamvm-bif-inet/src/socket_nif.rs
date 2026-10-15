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
//! Host-side non-waiting ops (`bind`, `listen`, `shutdown`, scalar `getopt`,
//! endpoint queries, and capability queries) stay synchronous. Arbitrary
//! metadata uses the selected rooted build boundary. Lifecycle transitions
//! queue their registry message before returning an admitted result, matching
//! the native NIF's send-before-return contract without blocking host work.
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
#[cfg(test)]
use std::time::Duration;

use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};

#[cfg(feature = "socket-exit-associations")]
#[path = "socket_exit_associations.rs"]
mod socket_exit_associations;

#[cfg(all(feature = "socket-exit-bench", target_os = "linux"))]
#[path = "socket_exit_perf.rs"]
pub(crate) mod socket_exit_perf;

#[path = "socket_descriptor.rs"]
mod socket_descriptor;

#[path = "socket_meta_selected.rs"]
mod socket_meta_selected;
#[path = "socket_options_selected.rs"]
mod socket_options_selected;
#[path = "socket_recvfrom_selected.rs"]
mod socket_recvfrom_selected;
#[path = "socket_sendfile_selected.rs"]
mod socket_sendfile_selected;
#[path = "socket_sendmmsg_selected.rs"]
mod socket_sendmmsg_selected;
#[path = "socket_setopt_host_selected.rs"]
mod socket_setopt_host_selected;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, LexicalBoundedMapField, NativeBuild,
    NativeBuilt, NativeCall, NativeCallInstallRejection, RegionSetBoundedMapProjection,
    TermIntegerSignMagnitude, TermRef, TermRefListItem, TermRefListVisit, TermRefWalkControl,
    TermRefWalkEdge, TermRefWalkEvent, TermRefWalkVisit,
};

#[cfg(test)]
use dreamvm_resources::OwnedMessagePayload;
use dreamvm_resources::async_bif;
use dreamvm_resources::native_message_inbox::{self, NativeMessageInbox};
use dreamvm_resources::socket_delivery;

use dreamvm_resources::{
    OwnedMessageBuildRecipe, OwnedMessageEnvelope, SocketRegistryAction, SocketSelectEvent,
    StagedToken,
};
use dreamvm_term::Pid;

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

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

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

/// Notify OTP's per-VM `socket_registry` process of a live-handle transition.
///
/// The pinned native implementation sends exactly
/// `{'$socket', add|del, {'$socket', SockRef}}`. DREAM queues that term through
/// the per-VM native-message inbox; the scheduler resolves the registered name
/// against its own process table before mailbox delivery.
fn notify_socket_registry(inbox: &NativeMessageInbox, tag: &str, sref: &dreamvm_term::Ref) {
    let registry = Atom::from_utf8(b"socket_registry").expect("valid registry atom");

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

// ---------------------------------------------------------------------------
// Reference minting / keying
// ---------------------------------------------------------------------------

/// The identity key for a socket: all three words of its node-local reference.
///
/// Word two carries the counter's high 32 bits in OTP's reference layout, so
/// omitting it would allow key reuse after `2^32` issued references.
type RefKey = [u32; 3];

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
    /// The primary I/O descriptor, before splitting the stream. Control-plane
    /// duplicates must not change the descriptor exposed by OTP's fd option.
    primary_fd: i32,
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
    /// Caller-owned ordinal. Dropping this state never closes the descriptor.
    Nonowning {
        descriptor: socket_descriptor::Nonowning,
        connected: bool,
        connecting: bool,
        listening: bool,
    },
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
    #[cfg(feature = "socket-exit-associations")]
    _association: Option<socket_exit_associations::Ticket>,
    handle: dreamvm_term::Ref,
    owner: Pid,
    inbox: Arc<NativeMessageInbox>,
    // Readiness completes off-slot, where the scheduler's VM TLS is absent.
    wake: socket_delivery::SocketDeliveryWaker,
    state: Mutex<SelectRegistrationState>,
    abort: Mutex<Option<AbortHandle>>,
}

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
    key: RefKey,
    registration: Arc<SelectRegistration>,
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

    /// Arbitrary same-VM metadata retained by this exact socket owner.
    meta: Option<dreamvm_term::OwnedTerm>,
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
    /// The descriptor number `{otp, fd}` reports, when it is not the live one.
    fn reported_fd(self) -> Option<i32> {
        match self {
            SocketOrigin::Adopted(fd) => Some(fd),
            SocketOrigin::Created | SocketOrigin::Duplicated(_) => None,
        }
    }
}

struct Slot {
    #[cfg(feature = "socket-exit-associations")]
    exit_associations: OnceLock<socket_exit_associations::Source>,
    #[cfg(feature = "socket-exit-associations")]
    controller_association: Mutex<Option<socket_exit_associations::Ticket>>,
    registry: SocketRegistryEntry,
    primary_fd: i32,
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
    read_selected: AtomicBool,
    write_selected: AtomicBool,
    closing: AtomicBool,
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

impl Drop for Slot {
    fn drop(&mut self) {
        let metadata = self
            .otp
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .meta
            .take();
        let _ = socket_meta_selected::retire(metadata);
    }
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
        use std::os::fd::AsRawFd;
        let primary_fd = match &state {
            SockState::Nonowning { descriptor, .. } => descriptor.0,
            SockState::Raw(socket) => socket.as_raw_fd(),
            SockState::Listener(listener) => listener.as_fd().as_raw_fd(),
            SockState::Stream(stream) => stream.primary_fd,
            SockState::Udp(socket) => socket.as_fd().as_raw_fd(),
            SockState::Connecting(stream) => stream.as_fd().as_raw_fd(),
            SockState::Closed => -1,
        };
        Slot {
            #[cfg(feature = "socket-exit-associations")]
            exit_associations: OnceLock::new(),
            #[cfg(feature = "socket-exit-associations")]
            controller_association: Mutex::new(None),
            registry,
            primary_fd,
            origin: SocketOrigin::Created,
            domain,
            typ,
            protocol,
            owner: Mutex::new(owner),
            otp: Mutex::new(OtpLevel::default()),
            state: Mutex::new(state),
            bound: AtomicBool::new(false),
            read_selected: AtomicBool::new(false),
            write_selected: AtomicBool::new(false),
            closing: AtomicBool::new(false),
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

    #[cfg(feature = "socket-exit-associations")]
    fn prepare_exit_associations(&self, registry: &PrimSocketRegistry) -> Result<(), ()> {
        if self.exit_associations.get().is_some() {
            return Ok(());
        }
        let words = self.registry.socket_ref.ids();
        let source = socket_exit_associations::Source::new(
            Arc::clone(&registry.exit_associations),
            [words[0], words[1], words[2]],
        );
        let controller = self
            .owner()
            .as_ref()
            .map(|owner| source.try_associate(owner))
            .transpose()?;
        // Called only while this slot is unpublished; no competing initializer.
        assert!(self.exit_associations.set(source).is_ok());
        *self
            .controller_association
            .lock()
            .expect("controller association poisoned") = controller;
        Ok(())
    }

    #[cfg(feature = "socket-exit-associations")]
    fn withdraw_controller_association(&self) {
        self.controller_association
            .lock()
            .expect("controller association poisoned")
            .take();
    }

    /// The process that currently controls this descriptor.
    fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("socket owner poisoned").clone()
    }

    /// Buffer plan for a `Length = 0` receive: how many reads, and how large.
    ///
    /// One read of `rBufSz` for a datagram; up to `rNum` of them for a stream,
    /// which is the only shape `recv_check_full_maybe_done` continues.
    fn zero_length_read_plan(&self) -> (u32, usize) {
        let otp = self.otp.lock().expect("socket otp options poisoned");
        (otp.rnum.max(1), otp.rbufsz)
    }
}

/// Counters exposed by OTP's `socket:info/1`. DREAM updates these at the
/// `prim_socket` operation boundary. That preserves the observable successful
/// byte/package/accept counts without coupling the API to Tokio's internal
/// syscall batching.
#[derive(Clone, Default)]
struct SocketCounters {
    sendfile: Option<socket_sendfile_selected::SendfileCounters>,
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
/// OTP keeps the socket's NIF resource and thus its final metadata until
/// the `{'$socket', Ref}` term is garbage-collected. DREAM's ref-keyed registry
/// has no term-GC hook, so scalar closed snapshots remain until the VM registry
/// is dropped. Controller exit cannot reclaim them because another process may
/// retain the socket reference. No descriptor or resource metadata is retained.
///
/// The snapshot is dropped from the live `slots` map, so every other operation
/// still sees the handle as closed (`get_slot` misses -> `{error, closed}`) and
/// `socket:info/0`'s live-descriptor counts are unaffected.
#[derive(Clone)]
struct ClosedInfo {
    domain: SockDomain,
    typ: SockType,
    protocol: i32,
    counters: SocketCounters,
    read_state: u8,
    write_state: u8,
    /// The registry toggle at close time. `esock_getopt_otp_use_registry` is
    /// the one `otp`-level read with no open check, so it still answers after
    /// `close`.
    use_registry: bool,
    /// How the descriptor was created. `esock_socket_info_ctype` reads
    /// `origFD` and `closeOnClose`, neither of which `close` clears, so a
    /// closed adopted socket still reports `fromfd`.
    origin: SocketOrigin,
}

type ProcessLiveness = Arc<dyn Fn(&Pid) -> bool + Send + Sync>;

/// Live modern `socket` resources owned by one VM.
pub struct PrimSocketRegistry {
    #[cfg(feature = "socket-exit-associations")]
    exit_associations: Arc<socket_exit_associations::Associations>,
    identity_domain: dreamvm_term::VmIdentityDomain,
    slots: Mutex<HashMap<RefKey, Arc<Slot>>>,
    /// VM-local PID liveness, bound before selected socket dispatch. A
    /// controller transfer checks this under `slots`, the same lock used by
    /// owner-exit reclamation after the live set begins closing a PID.
    process_liveness: OnceLock<ProcessLiveness>,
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
            #[cfg(feature = "socket-exit-associations")]
            exit_associations: Arc::new(socket_exit_associations::Associations::new(
                identity_domain.clone(),
            )),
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
        #[cfg(feature = "socket-exit-associations")]
        self.exit_associations
            .bind_process_liveness(Arc::clone(&probe));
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
        // Constructed-input unit fixtures enter here directly. Production
        // preparation precedes the accepted result and cannot fail here.
        #[cfg(all(test, feature = "socket-exit-associations"))]
        slot.prepare_exit_associations(self)
            .expect("test socket association preparation");
        #[cfg(feature = "socket-exit-associations")]
        assert!(slot.exit_associations.get().is_some());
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
        let mut slots = self.slots.lock().expect("prim_socket registry poisoned");
        let slot = slots.get(key)?;
        slot.closing.store(true, Ordering::Release);
        self.retain_closed_slot(*key, slot);
        #[cfg(feature = "socket-exit-associations")]
        slot.withdraw_controller_association();
        slots.remove(key)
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
        #[cfg(not(feature = "socket-exit-associations"))]
        let live_slots: Vec<Arc<Slot>> = self
            .slots
            .lock()
            .expect("prim_socket registry poisoned")
            .values()
            .cloned()
            .collect();
        #[cfg(feature = "socket-exit-associations")]
        let live_slots: Vec<Arc<Slot>> = {
            // Release the derived lookup before taking any original owner lock.
            // Without the production liveness handshake, or on allocation
            // refusal, retain the original complete cleanup path.
            let keys = self
                .process_liveness
                .get()
                .map(|_| self.exit_associations.try_keys(owner));
            #[cfg(test)]
            self.exit_associations.after_requestor_snapshot(owner);
            let slots = self.slots.lock().expect("prim_socket registry poisoned");
            match keys {
                Some(Ok(keys)) => keys
                    .into_iter()
                    .filter_map(|key| slots.get(&key).cloned())
                    .collect(),
                None | Some(Err(())) => slots.values().cloned().collect(),
            }
        };
        for slot in &live_slots {
            retire_owner_operation(&slot.accept_queue, &slot.pending_accept, owner);
            retire_owner_operation(&slot.read_queue, &slot.pending_recv, owner);
            retire_writer_for_owner(slot, owner);
            retire_owner_select(&slot.pending_connect, Some(owner));
            retire_owner_select(&slot.pending_recvfrom, Some(owner));
            retire_owner_select(&slot.pending_recvmsg, Some(owner));
        }
        // Select and remove victims under one registry lock. A successful
        // selected controlling-process transfer holds this same lock through
        // owner publication, so an exiting old controller cannot reclaim a
        // socket after it has moved to its new controller.
        let victims: Vec<(RefKey, Arc<Slot>)> = {
            let mut slots = self.slots.lock().expect("prim_socket registry poisoned");
            #[cfg(not(feature = "socket-exit-associations"))]
            let keys: Vec<RefKey> = slots
                .iter()
                .filter_map(|(key, slot)| (slot.owner().as_ref() == Some(owner)).then_some(*key))
                .collect();
            #[cfg(feature = "socket-exit-associations")]
            let keys: Vec<RefKey> = match self
                .process_liveness
                .get()
                .map(|_| self.exit_associations.try_keys(owner))
            {
                // This is a fresh lookup under slots, never the earlier
                // requestor cohort. A controller transfer which observed this
                // target alive must publish before we can take slots.
                Some(Ok(keys)) => keys
                    .into_iter()
                    .filter(|key| {
                        slots
                            .get(key)
                            .is_some_and(|slot| slot.owner().as_ref() == Some(owner))
                    })
                    .collect(),
                None | Some(Err(())) => slots
                    .iter()
                    .filter_map(|(key, slot)| {
                        (slot.owner().as_ref() == Some(owner)).then_some(*key)
                    })
                    .collect(),
            };
            keys.into_iter()
                .filter_map(|key| {
                    let slot = slots.get(&key)?;
                    self.retain_closed_slot(key, slot);
                    #[cfg(feature = "socket-exit-associations")]
                    slot.withdraw_controller_association();
                    slots.remove(&key).map(|slot| (key, slot))
                })
                .collect()
        };
        let mut closed = 0;
        for (_, slot) in victims {
            close_slot_after_controller_exit(&slot);
            closed += 1;
        }
        closed
    }

    /// Preserve the closed identity before descriptor retirement clears state.
    fn retain_closed_slot(&self, key: RefKey, slot: &Slot) {
        let (read_state, write_state) = selected_info_states(slot);
        self.insert_closed(
            key,
            ClosedInfo {
                domain: slot.domain,
                typ: slot.typ,
                protocol: slot.protocol,
                use_registry: slot.registry.use_registry.load(Ordering::Acquire),
                origin: slot.origin,
                counters: slot
                    .counters
                    .lock()
                    .expect("socket counters poisoned")
                    .clone(),
                read_state: read_state | 64,
                write_state: write_state | 64,
            },
        );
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

/// Snapshot the installed registry before a nested scheduler entry.
#[doc(hidden)]
pub fn snapshot_current_prim_socket_registry() -> Option<Arc<PrimSocketRegistry>> {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| current.borrow().clone())
}

fn current_prim_socket_registry() -> Option<Arc<PrimSocketRegistry>> {
    CURRENT_PRIM_SOCKET_REGISTRY.with(|current| current.borrow().clone())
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
                    message.to == registration.owner && message.message.same_publication(&queued)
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

fn new_select_registration_ref(
    handle: dreamvm_term::Ref,
    owner: Pid,
    active: bool,
    #[cfg(feature = "socket-exit-associations")] association: Option<
        socket_exit_associations::Ticket,
    >,
) -> Arc<SelectRegistration> {
    Arc::new(SelectRegistration {
        #[cfg(feature = "socket-exit-associations")]
        _association: association,
        handle,
        owner,
        inbox: native_message_inbox::current_or_fallback(),
        wake: socket_delivery::waker(),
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
    registration.wake.wake();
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
            registration.wake.wake();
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
            registration.wake.wake();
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

fn admit_operation_ref(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
    #[cfg(feature = "socket-exit-associations")] association_source: Option<
        &socket_exit_associations::Source,
    >,
) -> QueueAdmission {
    admit_operation_ref_with_sendfile(
        queue,
        pending,
        key,
        handle,
        owner,
        None,
        #[cfg(feature = "socket-exit-associations")]
        association_source,
    )
}

fn admit_writer_ref(
    slot: &Slot,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
) -> QueueAdmission {
    admit_operation_ref_with_sendfile(
        &slot.write_queue,
        &slot.pending_send,
        key,
        handle,
        owner,
        Some(&slot.active_sendfile),
        #[cfg(feature = "socket-exit-associations")]
        slot.exit_associations.get(),
    )
}

fn admit_operation_ref_with_sendfile(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    key: RefKey,
    handle: dreamvm_term::Ref,
    owner: Pid,
    active_sendfile: Option<&Mutex<Option<ActiveSendfile>>>,
    #[cfg(feature = "socket-exit-associations")] association_source: Option<
        &socket_exit_associations::Source,
    >,
) -> QueueAdmission {
    let mut retired_source = None;
    let mut queue = queue.lock().expect("operation queue poisoned");
    let mut pending = pending.lock().expect("pending select poisoned");
    #[cfg(feature = "socket-exit-associations")]
    let association = match association_source
        .map(|source| source.try_associate_requestor(&owner))
        .transpose()
    {
        Ok(association) => association,
        Err(()) => return QueueAdmission::SystemLimit,
    };
    let admission = if let Some(current) = queue.current {
        if pending
            .get(&current)
            .is_some_and(|registration| registration.owner == owner)
        {
            if let Some(previous) = pending.remove(&current) {
                if let Some(active_sendfile) = active_sendfile {
                    let mut active = active_sendfile.lock().expect("active sendfile poisoned");
                    if active.as_ref().is_some_and(|active| {
                        active.key == current && Arc::ptr_eq(&active.registration, &previous)
                    }) {
                        retired_source = active.take();
                    }
                }
                cancel_select_registration(&previous);
            }
            let registration = new_select_registration_ref(
                handle,
                owner,
                true,
                #[cfg(feature = "socket-exit-associations")]
                association,
            );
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
            let registration = new_select_registration_ref(
                handle,
                owner,
                false,
                #[cfg(feature = "socket-exit-associations")]
                association,
            );
            pending.insert(key, Arc::clone(&registration));
            queue.waiting.push_back(key);
            QueueAdmission::Waiting(registration)
        }
    } else {
        let registration = new_select_registration_ref(
            handle,
            owner,
            true,
            #[cfg(feature = "socket-exit-associations")]
            association,
        );
        pending.insert(key, Arc::clone(&registration));
        queue.current = Some(key);
        QueueAdmission::Active(registration)
    };
    drop(pending);
    drop(queue);
    drop(retired_source);
    admission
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
/// registry lock is held. The caller retains the closed identity first.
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
    retire_owner_operation_with_sendfile(queue, pending, owner, None);
}

fn retire_writer_for_owner(slot: &Slot, owner: &Pid) {
    retire_owner_operation_with_sendfile(
        &slot.write_queue,
        &slot.pending_send,
        owner,
        Some(&slot.active_sendfile),
    );
}

fn retire_owner_operation_with_sendfile(
    queue: &Mutex<OperationQueue>,
    pending: &Mutex<HashMap<RefKey, Arc<SelectRegistration>>>,
    owner: &Pid,
    active_sendfile: Option<&Mutex<Option<ActiveSendfile>>>,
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
    let retired_source = active_sendfile.and_then(|active_sendfile| {
        let mut active = active_sendfile.lock().expect("active sendfile poisoned");
        if active.as_ref().is_some_and(|active| {
            registrations
                .iter()
                .any(|registration| Arc::ptr_eq(registration, &active.registration))
        }) {
            active.take()
        } else {
            None
        }
    });
    if removed_current {
        promote_operation(&mut queue, &pending);
    }
    drop(pending);
    drop(queue);
    drop(retired_source);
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

fn arm_ordinal_ready(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    descriptor: socket_descriptor::Nonowning,
    write: bool,
    connect_slot: Option<Arc<Slot>>,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let readiness = socket_descriptor::Readiness::new(descriptor, write)
        .and_then(tokio::io::unix::AsyncFd::new);
    let readiness = match readiness {
        Ok(readiness) => readiness,
        Err(error) => {
            if let Some(slot) = &connect_slot {
                reset_cancelled_connect(slot);
            }
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = loop {
            let mut guard = match readiness.readable().await {
                Ok(guard) => guard,
                Err(error) => break select_abort_reason(&error),
            };
            match readiness.get_ref().ready() {
                Ok(true) => break SelectNotification::Select,
                Ok(false) => guard.clear_ready(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => break select_abort_reason(&error),
            }
        };
        if matches!(&notification, SelectNotification::Abort(_))
            && let Some(slot) = &connect_slot
        {
            reset_cancelled_connect(slot);
        }
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

#[derive(Clone)]
enum SelectedListener {
    Owned(Arc<ModernListener>),
    Nonowning(socket_descriptor::Nonowning, SockDomain),
}

fn arm_queued_accept_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    listener: SelectedListener,
) {
    let listener = match listener {
        SelectedListener::Owned(listener) => listener,
        SelectedListener::Nonowning(descriptor, _) => {
            arm_ordinal_ready(socket_ref, registration, descriptor, false, None);
            return;
        }
    };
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

fn arm_selected_connect_ready(
    slot: Arc<Slot>,
    registration: Arc<SelectRegistration>,
    readiness_socket: io::Result<socket2::Socket>,
) {
    slot.write_selected.store(true, Ordering::Release);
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

/// A selected reader waits on a duplicate descriptor rather than holding the
/// stream read-half mutex. A FIFO successor can therefore observe readiness
/// early without preventing the active reader's retry from calling `recv(2)`.
fn arm_selected_recv_ready(slot: &Arc<Slot>, registration: Arc<SelectRegistration>) {
    let ordinal = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Nonowning { descriptor, .. } => Some(*descriptor),
            _ => None,
        }
    };
    if let Some(descriptor) = ordinal {
        arm_ordinal_ready(
            slot.registry.socket_ref.clone(),
            registration,
            descriptor,
            false,
            None,
        );
        return;
    }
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
            SockState::Raw(socket) => socket.as_fd().try_clone_to_owned().map(Some),
            SockState::Udp(socket) => socket.as_fd().try_clone_to_owned().map(Some),
            SockState::Listener(listener) => listener.as_fd().try_clone_to_owned().map(Some),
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

enum SelectedWriter {
    Owned(Arc<Mutex<Option<ModernWriteHalf>>>),
    Datagram(Arc<ModernDatagram>),
    Nonowning(socket_descriptor::Nonowning),
}

fn arm_queued_send_ready_ref(
    socket_ref: dreamvm_term::Ref,
    registration: Arc<SelectRegistration>,
    wr: SelectedWriter,
) {
    if let SelectedWriter::Nonowning(descriptor) = &wr {
        arm_ordinal_ready(socket_ref, registration, *descriptor, true, None);
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let readiness_socket = match wr {
        SelectedWriter::Nonowning(descriptor) => {
            arm_ordinal_ready(socket_ref, registration, descriptor, true, None);
            return;
        }
        SelectedWriter::Datagram(socket) => socket.as_fd().try_clone_to_owned(),
        SelectedWriter::Owned(wr) => {
            let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match write.as_ref() {
                Some(half) => half.as_fd().try_clone_to_owned(),
                None => {
                    queue_select_notification(&registration, socket_ref, select_closed());
                    return;
                }
            }
        }
    };
    let readiness_socket = match readiness_socket {
        Ok(socket) => socket,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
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

// ---------------------------------------------------------------------------
// Map / sockaddr parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) enum SocketEndpoint {
    Inet(SocketAddr),
    /// Public path bytes. A leading NUL is Linux's abstract namespace; an
    /// empty binary is the unnamed endpoint.
    Local(Vec<u8>),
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

fn ordinal_endpoint(endpoint: &SocketEndpoint) -> io::Result<socket2::SockAddr> {
    match endpoint {
        SocketEndpoint::Inet(address) => Ok((*address).into()),
        SocketEndpoint::Local(path) => {
            use std::os::unix::ffi::OsStrExt;
            socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(path))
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
    use std::os::fd::AsRawFd;
    let stream = stream.into();
    let primary_fd = stream.as_fd().as_raw_fd();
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
        primary_fd,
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
    let (state, metadata) = {
        let mut state = slot.state.lock().expect("slot");
        let state = std::mem::replace(&mut *state, SockState::Closed);
        let metadata = slot
            .otp
            .lock()
            .expect("socket otp options poisoned")
            .meta
            .take();
        (state, metadata)
    };
    drop_socket_state(state);
    let _ = socket_meta_selected::retire(metadata);
}

/// Return a canceled asynchronous connect to an ordinary open descriptor.
///
/// POSIX cancellation stops the select registration, not the kernel's connect;
/// OTP therefore documents the socket's connection state as uncertain. Moving
/// the descriptor back to `Raw` clears DREAM's logical `connecting` state while
/// retaining the same host socket for close or a same-address retry.
fn reset_cancelled_connect(slot: &Slot) {
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let mut state = slot.state.lock().expect("slot");
    if let SockState::Nonowning { connecting, .. } = &mut *state {
        *connecting = false;
        return;
    }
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
        SockState::Nonowning { .. } => Err(io::ErrorKind::Unsupported.into()),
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

// ---------------------------------------------------------------------------
// prim_socket:bind/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// prim_socket:listen/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// prim_socket:accept/2  (select protocol)
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// prim_socket:send/4  (select protocol)
// ---------------------------------------------------------------------------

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
    try_write_fd(write.as_fd().as_raw_fd(), data, flags)
}

fn selected_try_write_now(wr: &SelectedWriter, data: &[u8], flags: i32) -> WriteNow {
    use std::os::fd::AsRawFd;

    match wr {
        SelectedWriter::Owned(wr) => try_write_now(wr, data, flags),
        SelectedWriter::Datagram(socket) => try_write_fd(socket.as_fd().as_raw_fd(), data, flags),
        SelectedWriter::Nonowning(descriptor) => try_write_fd(descriptor.0, data, flags),
    }
}

fn try_write_fd(fd: i32, data: &[u8], flags: i32) -> WriteNow {
    match nix::sys::socket::send(
        fd,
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

// ---------------------------------------------------------------------------
// prim_socket:recv/4  (select protocol)
// ---------------------------------------------------------------------------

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

/// Message sockets consume one message per recv, even for an empty payload or
/// a short buffer. OTP's stream rNum loop does not apply to this boundary.
fn prepare_message_read(want: usize, default_size: usize) -> Result<PreparedStreamRead, ()> {
    let size = if want == 0 { default_size } else { want };
    if size > isize::MAX as usize {
        return Err(());
    }
    let mut output = Vec::new();
    output.try_reserve_exact(size).map_err(|_| ())?;
    output.resize(size, 0);
    Ok(PreparedStreamRead {
        output,
        scratch: Vec::new(),
    })
}

fn try_message_read(fd: i32, flags: i32, mut buffers: PreparedStreamRead) -> ReadNow {
    let attempt = nix::sys::socket::recv(
        fd,
        &mut buffers.output,
        nix::sys::socket::MsgFlags::from_bits_retain(flags),
    )
    .map_err(nix_io_error);
    match attempt {
        Ok(count) => {
            // MSG_TRUNC may report the original message length. Only the
            // initialized destination bytes belong to the returned binary.
            buffers.output.truncate(count.min(buffers.output.len()));
            ReadNow::Data(buffers.output)
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => ReadNow::WouldBlock(Vec::new()),
        Err(error) => ReadNow::Error(io_reason(&error), Vec::new()),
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
    buffers: PreparedStreamRead,
) -> ReadNow {
    use std::os::fd::AsRawFd;

    let Ok(g) = rd.try_lock() else {
        return ReadNow::WouldBlock(Vec::new());
    };
    try_read_fd(g.as_fd().as_raw_fd(), want, zero_plan, flags, buffers)
}

fn try_read_fd(
    fd: i32,
    want: usize,
    zero_plan: (u32, usize),
    flags: i32,
    mut buffers: PreparedStreamRead,
) -> ReadNow {
    let msg_flags = nix::sys::socket::MsgFlags::from_bits_retain(flags);
    if want == 0 {
        let (reads, size) = zero_plan;
        'reads: for _ in 0..reads {
            let mut remaining = size;
            loop {
                let take = remaining.min(buffers.scratch.len());
                match nix::sys::socket::recv(fd, &mut buffers.scratch[..take], msg_flags)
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
        match nix::sys::socket::recv(fd, &mut buffers.scratch[..take], msg_flags)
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

/// Convert a `nix` errno into a `std::io::Error` (companion to `udp.rs`'s
/// helper of the same purpose; kept local to avoid a cross-module export).
fn nix_io_error(error: nix::errno::Errno) -> io::Error {
    io::Error::from_raw_os_error(error as i32)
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
        // OTP retains CLOSING when finalize_close adds CLOSED. Keep that
        // phase on this descriptor before cancelling its pending operations.
        slot.closing.store(true, Ordering::Release);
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

/// OTP's private shutdown leaf applies a directional half-close to the live
/// descriptor. The public `socket:shutdown/2` and TLS transport wrapper both
/// reach this NIF through the loaded `prim_socket.erl` module.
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
            SockState::Nonowning { descriptor, .. } => Some(descriptor.shutdown(how)),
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

// ---------------------------------------------------------------------------
// prim_socket capability queries
// ---------------------------------------------------------------------------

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

enum SelectedCapabilityName {
    Atom(&'static str),
    Option(&'static str, &'static str),
}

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
                for (level, plain) in OPTION_LEVELS.iter().rev() {
                    let mut options = builder.nil()?;
                    // The private encoding table includes hosted options even
                    // when OTP's public capability query hides them.
                    let mut names: Vec<_> = plain
                        .iter()
                        .filter(|option| option.hosted)
                        .map(|option| option.name)
                        .collect();
                    if let Some((_, structured)) = STRUCTURED_OPTIONS
                        .iter()
                        .find(|(candidate, _)| candidate == level)
                    {
                        names.extend_from_slice(structured);
                    }
                    names.sort_unstable();
                    for name in names.into_iter().rev() {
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

fn selected_socket_install_failure(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn selected_socket_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected prim_socket capability BIF installs at most one terminal")
}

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

fn selected_open_use_registry(args: BifArgs<'_>, default: bool) -> Result<bool, ExceptionSpec> {
    selected_open_bool_option(args, 3, "use_registry", default)
}

fn selected_open_bool_option(
    args: BifArgs<'_>,
    ordinal: usize,
    name: &'static str,
    default: bool,
) -> Result<bool, ExceptionSpec> {
    let option = args.with_term_ref(ordinal, |value| {
        if !matches!(value.class()?, dreamvm_term::LexicalTermClass::Map { .. }) {
            return Ok(None);
        }
        value
            .atom_map_scalar(&Atom::known(name), usize::MAX)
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
    #[cfg(feature = "socket-exit-associations")]
    if slot.prepare_exit_associations(&registry).is_err() {
        return selected_open_result(call, args, "error", "system_limit");
    }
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

/// Adopt a caller descriptor through a fresh owned duplicate. The result must
/// install before the descriptor becomes visible in the VM registry.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_open",
    arity = 2,
    cost = 30,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_open_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let fd = match selected_socket_option_number(args, 0) {
        Ok(Some(fd)) => fd,
        Ok(None) => return selected_socket_integer_range(call, args, 0),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let duplicate = match selected_open_bool_option(args, 1, "dup", true) {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let use_registry = match selected_open_bool_option(
        args,
        1,
        "use_registry",
        registry.default_use_registry.load(Ordering::Acquire),
    ) {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let option = |name| match args.with_term_ref(1, |value| {
        value.atom_map_scalar(&Atom::known(name), usize::MAX)
    }) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    };
    let domain_option = match option("domain") {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let type_option = match option("type") {
        Ok(value) => value,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let protocol_option = match option("protocol") {
        Ok(value) => value
            .and_then(|(_, value)| value)
            .and_then(|value| i32::try_from(value).ok()),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let domain = match socket_descriptor::integer_option(fd, libc::SO_DOMAIN).ok() {
        Some(libc::AF_INET) => Some(SockDomain::Inet),
        Some(libc::AF_INET6) => Some(SockDomain::Inet6),
        Some(libc::AF_UNIX) => Some(SockDomain::Local),
        _ => match domain_option {
            Some((Some(atom), _)) => match atom.as_str() {
                "inet" => Some(SockDomain::Inet),
                "inet6" => Some(SockDomain::Inet6),
                "local" => Some(SockDomain::Local),
                _ => None,
            },
            _ => None,
        },
    };
    let Some(domain) = domain else {
        return selected_open_result(call, args, "invalid", "domain");
    };
    let typ = match socket_descriptor::integer_option(fd, libc::SO_TYPE).ok() {
        Some(libc::SOCK_STREAM) => Some(SockType::Stream),
        Some(libc::SOCK_DGRAM) => Some(SockType::Dgram),
        Some(libc::SOCK_SEQPACKET) => Some(SockType::SeqPacket),
        Some(libc::SOCK_RAW) => Some(SockType::Raw),
        _ => match type_option {
            Some((Some(atom), _)) => match atom.as_str() {
                "stream" => Some(SockType::Stream),
                "dgram" => Some(SockType::Dgram),
                "seqpacket" => Some(SockType::SeqPacket),
                "raw" => Some(SockType::Raw),
                _ => None,
            },
            _ => None,
        },
    };
    let Some(typ) = typ else {
        return selected_open_result(call, args, "invalid", "type");
    };
    let protocol = socket_descriptor::integer_option(fd, libc::SO_PROTOCOL)
        .ok()
        .or(protocol_option)
        .unwrap_or(0);
    let listening = socket_descriptor::integer_option(fd, libc::SO_ACCEPTCONN)
        .ok()
        .is_some_and(|value| value != 0);
    let state = if duplicate {
        let descriptor = match socket_descriptor::duplicate(fd) {
            Ok(descriptor) => descriptor,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        };
        let socket = socket2::Socket::from(descriptor);
        if let Err(error) = socket.set_nonblocking(true) {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        match adopted_socket_state(socket, domain, typ, listening) {
            Ok(state) => state,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        }
    } else {
        let descriptor = socket_descriptor::Nonowning(fd);
        if let Err(error) = descriptor.nonblocking() {
            return selected_open_result(call, args, "error", io_reason(&error));
        }
        let connected = descriptor.address(true).is_ok();
        SockState::Nonowning {
            descriptor,
            connected,
            connecting: false,
            listening,
        }
    };
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    let reference = registry
        .identity_domain
        .mint_ref(words)
        .expect("socket reference words satisfy OTP bounds");
    let owner = async_bif::owning_pid_attribution()
        .filter(|pid| pid.local_parts(&registry.identity_domain).is_some());
    let inbox = native_message_inbox::current_or_fallback();
    let mut slot = Slot::new(
        SocketRegistryEntry::new(reference.clone(), Arc::clone(&inbox), use_registry),
        domain,
        typ,
        protocol,
        owner,
        state,
    );
    slot.origin = if duplicate {
        SocketOrigin::Duplicated(fd)
    } else {
        SocketOrigin::Adopted(fd)
    };
    // OTP open_with_fd restores CONNECTED only. Kernel classification still
    // selects the correct I/O shape, but BOUND/LISTENING are logical history
    // established by this handle's later bind/listen calls.
    #[cfg(feature = "socket-exit-associations")]
    if slot.prepare_exit_associations(&registry).is_err() {
        return selected_open_result(call, args, "error", "system_limit");
    }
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
        registry.insert(words, Arc::new(slot));
        if use_registry {
            notify_socket_registry(&inbox, "add", &reference);
        }
    }
    outcome
}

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

fn selected_listen_host(slot: &Slot, backlog: i32) -> Result<(), &'static str> {
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let mut state = slot.state.lock().expect("slot lock");
    if let SockState::Nonowning {
        descriptor,
        listening,
        ..
    } = &mut *state
    {
        descriptor
            .listen(backlog)
            .map_err(|error| io_reason(&error))?;
        *listening = true;
        slot.listening.store(true, Ordering::Release);
        return Ok(());
    }
    if let SockState::Listener(listener) = &*state {
        socket2::SockRef::from(listener.as_ref())
            .listen(backlog)
            .map_err(|error| io_reason(&error))?;
        slot.listening.store(true, Ordering::Release);
        return Ok(());
    }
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
            SockState::Listener(listener) => SelectedListener::Owned(Arc::clone(listener)),
            SockState::Nonowning {
                descriptor,
                listening: true,
                ..
            } => SelectedListener::Nonowning(*descriptor, slot.domain),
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
            #[cfg(feature = "socket-exit-associations")]
            slot.exit_associations.get(),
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
                slot.read_selected.store(true, Ordering::Release);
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
    let attempt = match &listener {
        SelectedListener::Owned(listener) => try_accept_now(listener),
        SelectedListener::Nonowning(descriptor, domain) => {
            let attempt = descriptor.accept().and_then(|descriptor| {
                let socket = socket2::Socket::from(descriptor);
                match domain {
                    SockDomain::Inet | SockDomain::Inet6 => {
                        TcpStream::from_std(socket.into()).map(ModernStream::Tcp)
                    }
                    SockDomain::Local => {
                        UnixStream::from_std(socket.into()).map(ModernStream::Unix)
                    }
                }
            });
            match attempt {
                Ok(stream) => AcceptNow::Ready(stream),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => AcceptNow::WouldBlock,
                Err(error) => AcceptNow::Error(error),
            }
        }
    };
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
            #[cfg(feature = "socket-exit-associations")]
            if accepted.prepare_exit_associations(&registry).is_err() {
                complete_operation(&slot.accept_queue, &slot.pending_accept, owner.as_ref());
                return selected_open_result(call, args, "error", "system_limit");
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
                slot.read_selected.store(true, Ordering::Release);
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
fn selected_endpoint_ref(value: TermRef<'_>) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    selected_endpoint_ref_with_pair_limit(value, 32)
}

fn selected_endpoint_ref_with_pair_limit(
    value: TermRef<'_>,
    pair_limit: usize,
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    let map = match value.bounded_map_pairs(pair_limit, 8) {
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
    selected_endpoint_pairs(&pairs)
}

fn selected_endpoint_pairs(
    pairs: &[(LexicalBoundedMapField, LexicalBoundedMapField)],
) -> Result<Option<SocketEndpoint>, ExceptionSpec> {
    let field = |name| selected_ioctl_map_value(pairs, name);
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
enum SelectedConnectAddress {
    Single(SocketEndpoint),
    List,
    Invalid,
}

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
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
    let mut state = slot.state.lock().expect("socket slot poisoned");
    if let SockState::Nonowning {
        descriptor,
        connected,
        connecting,
        ..
    } = &mut *state
    {
        if !*connecting {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
        let status =
            socket_descriptor::integer_option(descriptor.0, libc::SO_ERROR).and_then(|error| {
                if error == 0 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(error))
                }
            });
        let outcome = match &status {
            Ok(()) => call
                .return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                }),
            Err(error) => selected_open_result(call, args, "error", io_reason(error)),
        };
        if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
            *connecting = false;
            *connected = status.is_ok();
            drop(state);
            retire_owner_select(&slot.pending_connect, Some(owner));
        }
        return outcome;
    }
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
    #[cfg(feature = "socket-exit-associations")]
    let association = match slot
        .exit_associations
        .get()
        .expect("published socket associations")
        .try_associate_requestor(&owner)
    {
        Ok(association) => Some(association),
        Err(()) => return selected_open_result(call, args, "error", "system_limit"),
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }

    let mut state = slot.state.lock().expect("socket slot poisoned");
    if matches!(
        &*state,
        SockState::Connecting(_)
            | SockState::Nonowning {
                connecting: true,
                ..
            }
    ) {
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
    if let SockState::Nonowning {
        descriptor,
        connected,
        connecting,
        ..
    } = &mut *state
    {
        let descriptor = *descriptor;
        if slot
            .pending_connect
            .lock()
            .expect("pending connect poisoned")
            .try_reserve(1)
            .is_err()
        {
            return selected_open_result(call, args, "error", "system_limit");
        }
        let address = match ordinal_endpoint(&endpoint) {
            Ok(address) => address,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        };
        let in_progress = match descriptor.connect(&address) {
            Ok(()) => false,
            Err(error) if connect_in_progress(&error) && !slot.typ.is_message_oriented() => true,
            Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
        };
        if !in_progress {
            *connected = true;
            return call
                .return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    drop(state);
                    close_slot_state(&slot);
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
        }
        *connecting = true;
        let registration = new_select_registration_ref(
            handle,
            owner.clone(),
            true,
            #[cfg(feature = "socket-exit-associations")]
            association,
        );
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
        arm_ordinal_ready(
            slot.registry.socket_ref.clone(),
            registration,
            descriptor,
            true,
            Some(Arc::clone(&slot)),
        );
        return outcome;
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
    let registration = new_select_registration_ref(
        handle,
        owner.clone(),
        true,
        #[cfg(feature = "socket-exit-associations")]
        association,
    );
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

fn selected_bind_host(slot: &Slot, endpoint: &SocketEndpoint) -> Result<(), &'static str> {
    let _metadata_retirement = socket_meta_selected::ClosedMetadataRetirement(slot);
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
    if let SockState::Nonowning { descriptor, .. } = &*state {
        let address = ordinal_endpoint(endpoint).map_err(|error| io_reason(&error))?;
        descriptor
            .bind(&address)
            .map_err(|error| io_reason(&error))?;
        slot.bound.store(true, Ordering::Release);
        return Ok(());
    }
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
            SockState::Nonowning { descriptor, .. } => descriptor
                .address(true)
                .map_err(|error| io_reason(&error))
                .and_then(|address| endpoint_from_sockaddr(&address).ok_or("einval")),
            _ => Err("enotconn"),
        }
    } else {
        let state = slot.state.lock().expect("slot lock");
        if let SockState::Nonowning { descriptor, .. } = &*state {
            descriptor
                .address(false)
                .map_err(|error| io_reason(&error))
                .and_then(|address| endpoint_from_sockaddr(&address).ok_or("einval"))
        } else {
            drop(state);
            local_addr_of(&slot).ok_or("einval")
        }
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

fn selected_option_projection_failure(
    rejection: RegionSetTermProjectionRejection,
) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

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
    #[cfg(feature = "socket-exit-associations")]
    let mut target_association = if target_alive {
        match slot
            .exit_associations
            .get()
            .expect("published socket associations")
            .try_associate(&target)
        {
            Ok(ticket) => Some(ticket),
            Err(()) => return selected_open_result(call, args, "error", "system_limit"),
        }
    } else {
        None
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) && target_alive {
        *owner = Some(target);
        #[cfg(feature = "socket-exit-associations")]
        {
            // Dropping the old inverse only locks the derived association
            // table; that table never reacquires this registry or owner lock.
            *slot
                .controller_association
                .lock()
                .expect("controller association poisoned") = target_association.take();
        }
    }
    drop(owner);
    drop(state);
    let dead_slot = if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        if target_alive {
            None
        } else {
            registry.retain_closed_slot(key, slot);
            #[cfg(feature = "socket-exit-associations")]
            slot.withdraw_controller_association();
            Some(
                slots
                    .remove(&key)
                    .expect("validated socket must remain under the registry lock"),
            )
        }
    } else {
        None
    };
    drop(slots);
    if let Some(dead_slot) = dead_slot {
        close_slot_after_controller_exit(&dead_slot);
    }
    outcome
}

enum SelectedOptionLevel {
    Otp,
    Native(i32),
    IntegerRange,
}

fn selected_option_level(args: BifArgs<'_>) -> Result<SelectedOptionLevel, ExceptionSpec> {
    match selected_socket_atom_arg(args, 1)? {
        Some(atom) if atom.as_str() == "otp" => Ok(SelectedOptionLevel::Otp),
        Some(atom) if atom.as_str() == "socket" => {
            Ok(SelectedOptionLevel::Native(libc::SOL_SOCKET))
        }
        Some(_) => Err(ExceptionSpec::Badarg),
        None => Ok(match selected_socket_option_number(args, 1)? {
            Some(level) => SelectedOptionLevel::Native(level),
            None => SelectedOptionLevel::IntegerRange,
        }),
    }
}

fn selected_plain_option(level: i32, number: i32) -> Option<&'static PlainOpt> {
    OPTION_LEVELS
        .iter()
        .flat_map(|(_, options)| options.iter())
        .find(|option| option.hosted && option.sys_level == level && option.sys_opt == number)
}

enum SelectedOptionValue {
    Bool(bool),
    Integer(i64),
    String(Vec<u8>),
    Binary(Vec<u8>),
    Atom(&'static str),
    Linger(bool, i32),
    Tos(i32),
    Ipv4([u8; 4]),
}

fn selected_option_string(
    value: TermRef<'_>,
    max: usize,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    if let dreamvm_term::LexicalTermClass::Binary { bit_len } =
        value.class().map_err(selected_option_projection_failure)?
        && bit_len % 8 == 0
    {
        let length = usize::try_from(bit_len / 8)
            .unwrap_or(usize::MAX)
            .min(max.saturating_sub(1));
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        bytes.resize(length, 0);
        if value
            .with_binary_window(0, length, |window| bytes.copy_from_slice(window))
            .map_err(selected_option_projection_failure)?
            .is_none()
        {
            return Err(ExceptionSpec::RustPanic);
        }
        if let Some(nul) = bytes.iter().position(|byte| *byte == 0) {
            bytes.truncate(nul);
        }
        return Ok(Some(bytes));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(max)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    let mut invalid = false;
    let visited = value
        .visit_list(max, |item| {
            let TermRefListItem::Element(element) = item else {
                invalid = true;
                return false;
            };
            let Some(byte) = element
                .as_small()
                .and_then(|value| u8::try_from(value).ok())
            else {
                invalid = true;
                return false;
            };
            bytes.push(byte);
            true
        })
        .map_err(selected_option_projection_failure)?;
    Ok(
        if !invalid && bytes.len() < max && matches!(visited, TermRefListVisit::Proper { .. }) {
            Some(bytes)
        } else {
            None
        },
    )
}

fn selected_option_payload(
    value: TermRef<'_>,
    shape: OptShape,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    let integer = match shape {
        OptShape::Str { max, .. } => return selected_option_string(value, max),
        OptShape::Bool => match value
            .as_atom()
            .map_err(selected_option_projection_failure)?
        {
            Some(atom) if atom.as_str() == "true" => Some(1),
            Some(atom) if atom.as_str() == "false" => Some(0),
            _ => None,
        },
        OptShape::Int | OptShape::Uint => match value
            .integer_sign_magnitude()
            .map_err(selected_option_projection_failure)?
        {
            TermIntegerSignMagnitude::Nonnegative(value) => i64::try_from(value).ok(),
            TermIntegerSignMagnitude::Negative(value) => {
                i64::try_from(value).ok().and_then(i64::checked_neg)
            }
            _ => None,
        },
    };
    let Some(integer) = integer else {
        return Ok(None);
    };
    let encoded = if shape == OptShape::Uint {
        u32::try_from(integer).ok().map(u32::to_ne_bytes)
    } else {
        i32::try_from(integer).ok().map(i32::to_ne_bytes)
    };
    let Some(encoded) = encoded else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(encoded.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    bytes.extend_from_slice(&encoded);
    Ok(Some(bytes))
}

fn selected_plain_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(option) = selected_plain_option(level, number) else {
        return selected_structured_get(call, args, slot, level, number);
    };
    let size = match option.shape {
        OptShape::Str {
            max,
            strip_nul: false,
        } => max + 1,
        OptShape::Str { max, .. } => max,
        _ => std::mem::size_of::<libc::c_int>(),
    };
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    }
    bytes.resize(size, 0);
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let length = match crate::raw_sockopt::raw_getsockopt_into_ordinal(
        slot.primary_fd,
        level,
        number,
        &mut bytes,
    ) {
        Ok(length) => length,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    drop(state);
    let value = match option.shape {
        OptShape::Str { strip_nul, .. } => {
            bytes.truncate(length);
            if strip_nul && bytes.last() == Some(&0) {
                bytes.pop();
            }
            SelectedOptionValue::String(bytes)
        }
        _ => {
            // OTP's scalar helpers initialize a full C int to zero and read
            // it even when the kernel reports fewer bytes (IPv6 ancillary
            // toggles can return an empty value). Keep the initialized tail.
            let Ok(bytes) = <[u8; 4]>::try_from(bytes.as_slice()) else {
                return selected_socket_raise(call, ExceptionSpec::RustPanic);
            };
            match option.shape {
                OptShape::Bool => SelectedOptionValue::Bool(i32::from_ne_bytes(bytes) != 0),
                OptShape::Uint => {
                    SelectedOptionValue::Integer(i64::from(u32::from_ne_bytes(bytes)))
                }
                _ => SelectedOptionValue::Integer(i64::from(i32::from_ne_bytes(bytes))),
            }
        }
    };
    selected_option_return(call, args, value)
}

fn selected_option_return<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: SelectedOptionValue,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let value = match value {
            SelectedOptionValue::Bool(value) => {
                builder.atom(Atom::known(if value { "true" } else { "false" }))?
            }
            SelectedOptionValue::Integer(value) => builder.signed_integer(value)?,
            SelectedOptionValue::Binary(bytes) => builder.binary(bytes)?,
            SelectedOptionValue::Atom(value) => builder.atom(Atom::known(value))?,
            SelectedOptionValue::Ipv4(address) => {
                let a = builder.small(i64::from(address[0]))?;
                let b = builder.small(i64::from(address[1]))?;
                let c = builder.small(i64::from(address[2]))?;
                let d = builder.small(i64::from(address[3]))?;
                builder.tuple(&[a, b, c, d])?
            }
            SelectedOptionValue::Tos(value) => {
                let native = builder.signed_integer(i64::from(value))?;
                let dscp = (value & 0xfc) >> 2;
                let dscp = match ip_tos_name(IP_TOS_DSCP_CODES, dscp) {
                    Some(name) => builder.atom(Atom::known(name))?,
                    None => builder.small(i64::from(dscp))?,
                };
                let precedence = (value & 0xe0) >> 5;
                let precedence = match ip_tos_name(IP_TOS_PRECEDENCE_CODES, precedence) {
                    Some(name) => builder.atom(Atom::known(name))?,
                    None => builder.small(i64::from(precedence))?,
                };
                let tos = (value & 0x1e) >> 1;
                let tos = match ip_tos_name(IP_TOS_LEGACY_CODES, tos) {
                    Some(name) => builder.atom(Atom::known(name))?,
                    None => builder.small(i64::from(tos))?,
                };
                let tos = builder.ordered_atom_map(&[
                    (Atom::known("precedence"), precedence),
                    (Atom::known("tos"), tos),
                ])?;
                builder.ordered_atom_map(&[
                    (Atom::known("dscp"), dscp),
                    (Atom::known("native"), native),
                    (Atom::known("tos"), tos),
                ])?
            }
            SelectedOptionValue::Linger(onoff, seconds) => {
                let onoff = builder.atom(Atom::known(if onoff { "true" } else { "false" }))?;
                let seconds = builder.small(i64::from(seconds))?;
                builder.ordered_atom_map(&[
                    (Atom::known("linger"), seconds),
                    (Atom::known("onoff"), onoff),
                ])?
            }
            SelectedOptionValue::String(bytes) => {
                let mut list = builder.nil()?;
                for byte in bytes.into_iter().rev() {
                    let byte = builder.small(i64::from(byte))?;
                    list = builder.cons(byte, list)?;
                }
                list
            }
        };
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, value])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

fn selected_structured_option(level: i32, number: i32) -> Option<(&'static str, &'static str)> {
    STRUCTURED_OPTIONS.iter().find_map(|(name, options)| {
        let native_level = match *name {
            "socket" => libc::SOL_SOCKET,
            "ip" => libc::IPPROTO_IP,
            "ipv6" => libc::IPPROTO_IPV6,
            _ => return None,
        };
        if native_level != level {
            return None;
        }
        options
            .iter()
            .find(|option| selected_nif_option_number(name, option) == Some(number))
            .map(|option| (*name, *option))
    })
}

fn selected_option_host<T>(
    slot: &Slot,
    operation: impl FnOnce(i32) -> io::Result<T>,
) -> Result<T, &'static str> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return Err("closed");
    }
    operation(slot.primary_fd).map_err(|error| io_reason(&error))
}

fn selected_option_int(fd: i32, level: i32, number: i32) -> io::Result<i32> {
    let mut bytes = [0u8; std::mem::size_of::<libc::c_int>()];
    crate::raw_sockopt::raw_getsockopt_into_ordinal(fd, level, number, &mut bytes)?;
    Ok(i32::from_ne_bytes(bytes))
}

fn selected_structured_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(kind) = selected_structured_option(level, number) else {
        return selected_open_result(call, args, "invalid", "socket_option");
    };
    #[cfg(target_os = "linux")]
    if kind == ("ip", "pktoptions") {
        return selected_pktoptions_get(call, args, slot, level, number);
    }
    let value = if kind == ("socket", "linger") {
        selected_option_host(slot, crate::raw_sockopt::read_linger_ordinal)
            .map(|(onoff, seconds)| SelectedOptionValue::Linger(onoff, seconds))
    } else if kind == ("ip", "multicast_if") {
        selected_option_host(slot, |fd| {
            let mut address = [0u8; 4];
            crate::raw_sockopt::raw_getsockopt_into_ordinal(fd, level, number, &mut address)?;
            Ok(SelectedOptionValue::Ipv4(address))
        })
    } else {
        let supported = matches!(
            kind,
            ("socket", "domain" | "type" | "protocol")
                | ("ip" | "ipv6", "mtu_discover")
                | ("ip", "tos")
                | ("ipv6", "multicast_hops" | "unicast_hops")
        );
        if !supported {
            return selected_open_result(call, args, "invalid", "socket_option");
        }
        selected_option_host(slot, |fd| selected_option_int(fd, level, number)).map(|value| {
            if kind == ("ip", "tos") {
                return SelectedOptionValue::Tos(value);
            }
            let name = match kind {
                ("socket", "domain") => match value {
                    libc::AF_INET => Some("inet"),
                    libc::AF_INET6 => Some("inet6"),
                    libc::AF_UNIX => Some("local"),
                    _ => None,
                },
                ("socket", "type") => match value {
                    libc::SOCK_STREAM => Some("stream"),
                    libc::SOCK_DGRAM => Some("dgram"),
                    libc::SOCK_RAW => Some("raw"),
                    libc::SOCK_SEQPACKET => Some("seqpacket"),
                    _ => None,
                },
                // prim_socket_nif.c::esock_getopt_sock_protocol preserves the
                // AF_LOCAL meaning of SO_PROTOCOL=0 before the BEAM wrapper
                // can interpret zero through its IP protocol name table.
                ("socket", "protocol") if value == 0 && slot.domain == SockDomain::Local => {
                    Some("default")
                }
                ("ip", "mtu_discover") => ip_tos_name(IP_MTU_DISCOVER_MODES, value),
                ("ipv6", "mtu_discover") => ip_tos_name(IPV6_MTU_DISCOVER_MODES, value),
                _ => None,
            };
            name.map(SelectedOptionValue::Atom)
                .unwrap_or(SelectedOptionValue::Integer(i64::from(value)))
        })
    };
    match value {
        Ok(value) => selected_option_return(call, args, value),
        Err(reason) => selected_open_result(call, args, "error", reason),
    }
}

#[cfg(target_os = "linux")]
struct SelectedPacketOption {
    level: i32,
    kind: i32,
    data: std::ops::Range<usize>,
}

#[cfg(target_os = "linux")]
fn selected_pktoptions_get<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: &Slot,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let size = slot
        .otp
        .lock()
        .expect("socket otp options poisoned")
        .rctrlsz;
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    }
    bytes.resize(size, 0);
    let length = match crate::raw_sockopt::raw_getsockopt_into_ordinal(
        slot.primary_fd,
        level,
        number,
        &mut bytes,
    ) {
        Ok(length) => length,
        Err(error) => return selected_open_result(call, args, "error", io_reason(&error)),
    };
    drop(state);
    bytes.truncate(length);
    let mut messages = Vec::new();
    let alignment = std::mem::size_of::<usize>();
    let header_size = std::mem::size_of::<libc::cmsghdr>();
    let data_offset = (header_size + alignment - 1) & !(alignment - 1);
    let mut offset = 0usize;
    while let Some(header) = bytes
        .get(offset..)
        .filter(|header| header.len() >= header_size)
    {
        let Some(length) = header
            .get(..alignment)
            .and_then(|bytes| bytes.try_into().ok())
            .map(usize::from_ne_bytes)
        else {
            break;
        };
        let Some(end) = offset.checked_add(length).filter(|end| *end <= bytes.len()) else {
            break;
        };
        if length < data_offset {
            break;
        }
        let level = i32::from_ne_bytes(
            header[alignment..alignment + 4]
                .try_into()
                .expect("checked Linux cmsghdr"),
        );
        let kind = i32::from_ne_bytes(
            header[alignment + 4..alignment + 8]
                .try_into()
                .expect("checked Linux cmsghdr"),
        );
        if messages.try_reserve(1).is_err() {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        messages.push(SelectedPacketOption {
            level,
            kind,
            data: offset + data_offset..end,
        });
        let Some(next) = end
            .checked_add(alignment - 1)
            .map(|next| next & !(alignment - 1))
        else {
            break;
        };
        offset = next;
    }
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for message in messages.into_iter().rev() {
            let data = &bytes[message.data];
            let level = if message.level == libc::SOL_SOCKET {
                builder.atom(Atom::known("socket"))?
            } else {
                builder.small(i64::from(message.level))?
            };
            let name = selected_pktoption_name(message.level, message.kind);
            let kind = match name {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(message.kind))?,
            };
            let value = selected_pktoption_value(builder, message.level, name, data)?;
            let mut payload = Vec::new();
            payload
                .try_reserve_exact(data.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            payload.extend_from_slice(data);
            let data = builder.binary(payload)?;
            let message = if let Some(value) = value {
                builder.ordered_atom_map(&[
                    (Atom::known("data"), data),
                    (Atom::known("level"), level),
                    (Atom::known("type"), kind),
                    (Atom::known("value"), value),
                ])?
            } else {
                builder.ordered_atom_map(&[
                    (Atom::known("data"), data),
                    (Atom::known("level"), level),
                    (Atom::known("type"), kind),
                ])?
            };
            list = builder.cons(message, list)?;
        }
        let ok = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[ok, list])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

#[cfg(target_os = "linux")]
fn selected_pktoption_name(level: i32, kind: i32) -> Option<&'static str> {
    if level == libc::IPPROTO_IP {
        match kind {
            libc::IP_TOS => Some("tos"),
            libc::IP_TTL => Some("ttl"),
            libc::IP_RECVTTL => Some("recvttl"),
            libc::IP_PKTINFO => Some("pktinfo"),
            libc::IP_ORIGDSTADDR => Some("origdstaddr"),
            libc::IP_RECVTOS => Some("recvtos"),
            libc::IP_RECVERR => Some("recverr"),
            _ => None,
        }
    } else if level == libc::IPPROTO_IPV6 {
        match kind {
            libc::IPV6_PKTINFO => Some("pktinfo"),
            libc::IPV6_HOPLIMIT => Some("hoplimit"),
            libc::IPV6_TCLASS => Some("tclass"),
            libc::IPV6_RECVTCLASS => Some("recvtclass"),
            libc::IPV6_RECVERR => Some("recverr"),
            11 => Some("flowinfo"),
            _ => None,
        }
    } else if level == libc::SOL_SOCKET {
        match kind {
            libc::SCM_CREDENTIALS => Some("credentials"),
            libc::SCM_RIGHTS => Some("rights"),
            libc::SCM_TIMESTAMP => Some("timestamp"),
            libc::SCM_TIMESTAMPNS => Some("timestampns"),
            _ => None,
        }
    } else {
        None
    }
}

// The same ancillary semantic codec serves immediate option replies and
// retained receive results. This interface builds facts only, with no source
// projection or ownership callback authority.
#[cfg(target_os = "linux")]
trait AncillaryBuilder<'build> {
    type Value;
    fn atom(&mut self, atom: Atom) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn signed_integer(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn tuple(&mut self, values: &[Self::Value])
    -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn ordered_atom_map(
        &mut self,
        values: &[(Atom, Self::Value)],
    ) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection>;
    fn endpoint(
        &mut self,
        endpoint: SocketEndpoint,
    ) -> Result<Self::Value, RegionSetTermBuildRejection>;
}
#[cfg(target_os = "linux")]
impl<'build> AncillaryBuilder<'build> for NativeBuild<'_, 'build> {
    type Value = NativeBuilt<'build>;
    fn atom(&mut self, value: Atom) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.atom(value)
    }
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.small(value)
    }
    fn signed_integer(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.signed_integer(value)
    }
    fn tuple(
        &mut self,
        values: &[Self::Value],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.tuple(values)
    }
    fn ordered_atom_map(
        &mut self,
        values: &[(Atom, Self::Value)],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.ordered_atom_map(values)
    }
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.binary(bytes)
    }
    fn endpoint(
        &mut self,
        value: SocketEndpoint,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        selected_endpoint_map(self, value)
    }
}
#[cfg(target_os = "linux")]
impl<'build> AncillaryBuilder<'build> for dreamvm_term::TermBuilder<'build> {
    type Value = dreamvm_term::BuiltTerm<'build>;
    fn atom(&mut self, value: Atom) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.atom(value)
    }
    fn small(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.small(value)
    }
    fn signed_integer(&mut self, value: i64) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.signed_integer(value)
    }
    fn tuple(
        &mut self,
        values: &[Self::Value],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.tuple(values)
    }
    fn ordered_atom_map(
        &mut self,
        values: &[(Atom, Self::Value)],
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.ordered_atom_map(values)
    }
    fn binary(&mut self, bytes: Vec<u8>) -> Result<Self::Value, RegionSetTermBuildRejection> {
        self.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))
    }
    fn endpoint(
        &mut self,
        value: SocketEndpoint,
    ) -> Result<Self::Value, RegionSetTermBuildRejection> {
        match value {
            SocketEndpoint::Inet(SocketAddr::V4(value)) => {
                let octets = value.ip().octets();
                let parts = [
                    self.small(i64::from(octets[0]))?,
                    self.small(i64::from(octets[1]))?,
                    self.small(i64::from(octets[2]))?,
                    self.small(i64::from(octets[3]))?,
                ];
                let address = self.tuple(&parts)?;
                let family = self.atom(Atom::known("inet"))?;
                let port = self.small(i64::from(value.port()))?;
                self.ordered_atom_map(&[
                    (Atom::known("addr"), address),
                    (Atom::known("family"), family),
                    (Atom::known("port"), port),
                ])
            }
            SocketEndpoint::Inet(SocketAddr::V6(value)) => {
                let mut parts = Vec::new();
                parts
                    .try_reserve_exact(8)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for segment in value.ip().segments() {
                    parts.push(self.small(i64::from(segment))?);
                }
                let address = self.tuple(&parts)?;
                let family = self.atom(Atom::known("inet6"))?;
                let port = self.small(i64::from(value.port()))?;
                let flow = self.small(i64::from(value.flowinfo()))?;
                let scope = self.small(i64::from(value.scope_id()))?;
                self.ordered_atom_map(&[
                    (Atom::known("addr"), address),
                    (Atom::known("family"), family),
                    (Atom::known("flowinfo"), flow),
                    (Atom::known("port"), port),
                    (Atom::known("scope_id"), scope),
                ])
            }
            SocketEndpoint::Local(path) => {
                let family = self.atom(Atom::known("local"))?;
                let path = self.binary(dreamvm_term::OwnedBinaryBytes::from_vec(path))?;
                self.ordered_atom_map(&[
                    (Atom::known("family"), family),
                    (Atom::known("path"), path),
                ])
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn selected_pktoption_ipv4<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let a = builder.small(i64::from(bytes[0]))?;
    let b = builder.small(i64::from(bytes[1]))?;
    let c = builder.small(i64::from(bytes[2]))?;
    let d = builder.small(i64::from(bytes[3]))?;
    builder.tuple(&[a, b, c, d])
}

#[cfg(target_os = "linux")]
fn selected_pktoption_value<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    level: i32,
    name: Option<&str>,
    data: &[u8],
) -> Result<Option<B::Value>, RegionSetTermBuildRejection> {
    let value = match (level, name) {
        (libc::IPPROTO_IP, Some("tos" | "recvtos")) if !data.is_empty() => {
            let value = i32::from(data[0]);
            let native = builder.small(i64::from(value))?;
            let dscp = (value & 0xfc) >> 2;
            let dscp = match ip_tos_name(IP_TOS_DSCP_CODES, dscp) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(dscp))?,
            };
            let precedence = (value & 0xe0) >> 5;
            let precedence = match ip_tos_name(IP_TOS_PRECEDENCE_CODES, precedence) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(precedence))?,
            };
            let tos = (value & 0x1e) >> 1;
            let tos = match ip_tos_name(IP_TOS_LEGACY_CODES, tos) {
                Some(name) => builder.atom(Atom::known(name))?,
                None => builder.small(i64::from(tos))?,
            };
            let tos = builder.ordered_atom_map(&[
                (Atom::known("precedence"), precedence),
                (Atom::known("tos"), tos),
            ])?;
            builder.ordered_atom_map(&[
                (Atom::known("dscp"), dscp),
                (Atom::known("native"), native),
                (Atom::known("tos"), tos),
            ])?
        }
        (libc::IPPROTO_IP, Some("recvttl")) if !data.is_empty() => {
            builder.small(i64::from(data[0]))?
        }
        (libc::IPPROTO_IP, Some("ttl"))
        | (libc::IPPROTO_IPV6, Some("hoplimit" | "tclass" | "recvtclass" | "flowinfo"))
            if data.len() >= 4 =>
        {
            builder.small(i64::from(i32::from_ne_bytes(
                data[..4].try_into().expect("checked C int"),
            )))?
        }
        (libc::IPPROTO_IP, Some("pktinfo")) if data.len() >= 12 => {
            let ifindex = builder.signed_integer(i64::from(u32::from_ne_bytes(
                data[..4].try_into().expect("checked pktinfo"),
            )))?;
            let spec_dst = selected_pktoption_ipv4(builder, &data[4..8])?;
            let addr = selected_pktoption_ipv4(builder, &data[8..12])?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("ifindex"), ifindex),
                (Atom::known("spec_dst"), spec_dst),
            ])?
        }
        (libc::IPPROTO_IPV6, Some("pktinfo")) if data.len() >= 20 => {
            let mut segments = Vec::new();
            segments
                .try_reserve_exact(8)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for segment in data[..16].chunks_exact(2) {
                segments
                    .push(builder.small(i64::from(u16::from_be_bytes([segment[0], segment[1]])))?);
            }
            let addr = builder.tuple(&segments)?;
            let ifindex = builder.signed_integer(i64::from(u32::from_ne_bytes(
                data[16..20].try_into().expect("checked pktinfo"),
            )))?;
            builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("ifindex"), ifindex),
            ])?
        }
        (libc::IPPROTO_IP, Some("origdstaddr")) => {
            return selected_pktoption_sockaddr(builder, data).map(Some);
        }
        (libc::IPPROTO_IP | libc::IPPROTO_IPV6, Some("recverr")) if data.len() >= 16 => {
            selected_pktoption_recverr(builder, data)?
        }
        (libc::SOL_SOCKET, Some("timestamp" | "timestampns"))
            if data.len() >= 2 * std::mem::size_of::<libc::c_long>() =>
        {
            let width = std::mem::size_of::<libc::c_long>();
            let seconds =
                libc::c_long::from_ne_bytes(data[..width].try_into().expect("checked time field"));
            let fraction = libc::c_long::from_ne_bytes(
                data[width..2 * width]
                    .try_into()
                    .expect("checked time field"),
            );
            let seconds = builder.signed_integer(seconds as i64)?;
            let fraction = builder.signed_integer(fraction as i64)?;
            let key = if name == Some("timestamp") {
                "usec"
            } else {
                "nsec"
            };
            if name == Some("timestamp") {
                builder.ordered_atom_map(&[
                    (Atom::known("sec"), seconds),
                    (Atom::known(key), fraction),
                ])?
            } else {
                builder.ordered_atom_map(&[
                    (Atom::known(key), fraction),
                    (Atom::known("sec"), seconds),
                ])?
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

#[cfg(target_os = "linux")]
fn selected_pktoption_binary<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    copy.extend_from_slice(bytes);
    builder.binary(copy)
}

#[cfg(target_os = "linux")]
fn selected_pktoption_sockaddr<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    bytes: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    if bytes.len() < 2 {
        return selected_pktoption_binary(builder, bytes);
    }
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]);
    match i32::from(family) {
        libc::AF_INET if bytes.len() >= 16 => {
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let address = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
            builder.endpoint(SocketEndpoint::Inet(SocketAddr::V4(SocketAddrV4::new(
                address, port,
            ))))
        }
        libc::AF_INET6 if bytes.len() >= 28 => {
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let flowinfo = u32::from_ne_bytes(bytes[4..8].try_into().expect("checked sockaddr"));
            let address =
                Ipv6Addr::from(<[u8; 16]>::try_from(&bytes[8..24]).expect("checked sockaddr"));
            let scope = u32::from_ne_bytes(bytes[24..28].try_into().expect("checked sockaddr"));
            builder.endpoint(SocketEndpoint::Inet(SocketAddr::V6(SocketAddrV6::new(
                address, port, flowinfo, scope,
            ))))
        }
        libc::AF_INET | libc::AF_INET6 => {
            let family = builder.atom(Atom::known(if i32::from(family) == libc::AF_INET {
                "inet"
            } else {
                "inet6"
            }))?;
            let addr = selected_pktoption_binary(builder, &bytes[2..])?;
            builder
                .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])
        }
        libc::AF_UNIX => {
            let mut path = &bytes[2..];
            if path.first() != Some(&0) {
                path = &path[..path
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(path.len())];
            }
            let path = selected_pktoption_binary(builder, path)?;
            let family = builder.atom(Atom::known("local"))?;
            builder
                .ordered_atom_map(&[(Atom::known("family"), family), (Atom::known("path"), path)])
        }
        _ => {
            let family = if i32::from(family) == libc::AF_UNSPEC {
                builder.atom(Atom::known("unspec"))?
            } else {
                builder.small(i64::from(family))?
            };
            let addr = selected_pktoption_binary(builder, &bytes[2..])?;
            builder
                .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])
        }
    }
}

#[cfg(target_os = "linux")]
fn selected_pktoption_recverr<'build, B: AncillaryBuilder<'build>>(
    builder: &mut B,
    data: &[u8],
) -> Result<B::Value, RegionSetTermBuildRejection> {
    let errno = u32::from_ne_bytes(data[..4].try_into().expect("checked extended error"));
    let error = builder.atom(Atom::known(io_reason(&io::Error::from_raw_os_error(
        errno as i32,
    ))))?;
    let origin_number = data[4];
    let origin = match origin_number {
        0 => Some("none"),
        1 => Some("local"),
        2 => Some("icmp"),
        3 => Some("icmp6"),
        4 => Some("txstatus"),
        5 => Some("zerocopy"),
        6 => Some("txtime"),
        _ => None,
    };
    let origin = match origin {
        Some(origin) => builder.atom(Atom::known(origin))?,
        None => builder.small(i64::from(origin_number))?,
    };
    let type_number = data[5];
    let code_number = data[6];
    let kind = match (origin_number, type_number) {
        (2, 3) | (3, 1) => Some("dest_unreach"),
        (2, 11) | (3, 3) => Some("time_exceeded"),
        (3, 2) => Some("pkt_toobig"),
        _ => None,
    };
    let code = match (origin_number, type_number, code_number) {
        (2, 3, 0) => Some("net_unreach"),
        (2, 3, 1) => Some("host_unreach"),
        (2, 3, 3) => Some("port_unreach"),
        (2, 3, 4) => Some("frag_needed"),
        (2, 3, 6) => Some("net_unknown"),
        (2, 3, 7) => Some("host_unknown"),
        (3, 1, 0) => Some("noroute"),
        (3, 1, 1) => Some("adm_prohibited"),
        (3, 1, 2) => Some("not_neighbour"),
        (3, 1, 3) => Some("addr_unreach"),
        (3, 1, 4) => Some("port_unreach"),
        (3, 1, 5) => Some("policy_fail"),
        (3, 1, 6) => Some("reject_route"),
        _ => None,
    };
    let kind = match kind {
        Some(kind) => builder.atom(Atom::known(kind))?,
        None => builder.small(i64::from(type_number))?,
    };
    let code = match code {
        Some(code) => builder.atom(Atom::known(code))?,
        None => builder.small(i64::from(code_number))?,
    };
    let info = builder.signed_integer(i64::from(u32::from_ne_bytes(
        data[8..12].try_into().expect("checked extended error"),
    )))?;
    let value = builder.signed_integer(i64::from(u32::from_ne_bytes(
        data[12..16].try_into().expect("checked extended error"),
    )))?;
    if data.len() > 16 {
        let offender = selected_pktoption_sockaddr(builder, &data[16..])?;
        builder.ordered_atom_map(&[
            (Atom::known("code"), code),
            (Atom::known("data"), value),
            (Atom::known("error"), error),
            (Atom::known("info"), info),
            (Atom::known("offender"), offender),
            (Atom::known("origin"), origin),
            (Atom::known("type"), kind),
        ])
    } else {
        builder.ordered_atom_map(&[
            (Atom::known("code"), code),
            (Atom::known("data"), value),
            (Atom::known("error"), error),
            (Atom::known("info"), info),
            (Atom::known("origin"), origin),
            (Atom::known("type"), kind),
        ])
    }
}

fn selected_linger_payload(value: TermRef<'_>) -> Result<Option<(bool, i32)>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "abort")
    {
        return Ok(Some((true, 0)));
    }
    if !matches!(
        value.class().map_err(selected_option_projection_failure)?,
        dreamvm_term::LexicalTermClass::Map { .. }
    ) {
        return Ok(None);
    }
    let onoff = value
        .atom_map_scalar(&Atom::known("onoff"), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let seconds = value
        .atom_map_scalar(&Atom::known("linger"), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let Some((Some(onoff), _)) = onoff else {
        return Ok(None);
    };
    let onoff = match onoff.as_str() {
        "true" => true,
        "false" => false,
        _ => return Ok(None),
    };
    let Some(seconds) = seconds
        .and_then(|(_, seconds)| seconds)
        .and_then(|seconds| i32::try_from(seconds).ok())
    else {
        return Ok(None);
    };
    Ok((seconds >= 0).then_some((onoff, seconds)))
}

fn selected_ipv4_option_address(value: TermRef<'_>) -> Result<Option<[u8; 4]>, ExceptionSpec> {
    if let Some(atom) = value
        .as_atom()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(match atom.as_str() {
            "any" => Some([0, 0, 0, 0]),
            "loopback" => Some([127, 0, 0, 1]),
            "broadcast" => Some([255, 255, 255, 255]),
            _ => None,
        });
    }
    if value
        .tuple_arity()
        .map_err(selected_option_projection_failure)?
        != Some(4)
    {
        return Ok(None);
    }
    let mut address = [0u8; 4];
    for (index, byte) in address.iter_mut().enumerate() {
        let Some(integer) = value
            .with_tuple_element(index, |field| field.integer_sign_magnitude())
            .map_err(selected_option_projection_failure)?
        else {
            return Ok(None);
        };
        let TermIntegerSignMagnitude::Nonnegative(integer) =
            integer.map_err(selected_option_projection_failure)?
        else {
            return Ok(None);
        };
        let Ok(integer) = u8::try_from(integer) else {
            return Ok(None);
        };
        *byte = integer;
    }
    Ok(Some(address))
}

#[cfg(target_os = "linux")]
struct SelectedIpv4Membership {
    multiaddr: [u8; 4],
    interface: [u8; 4],
    sourceaddr: Option<[u8; 4]>,
}

#[cfg(target_os = "linux")]
fn selected_ipv4_membership(
    value: TermRef<'_>,
    source: bool,
) -> Result<Option<SelectedIpv4Membership>, ExceptionSpec> {
    let pairs = match value
        .bounded_map_pairs(usize::MAX, 4)
        .map_err(selected_option_projection_failure)?
    {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let address = |name| -> Option<[u8; 4]> {
        match selected_ioctl_map_value(&pairs, name)? {
            LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
                "any" => Some([0, 0, 0, 0]),
                "loopback" => Some([127, 0, 0, 1]),
                "broadcast" => Some([255, 255, 255, 255]),
                _ => None,
            },
            LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 4 => {
                let mut bytes = [0u8; 4];
                for (byte, part) in bytes.iter_mut().zip(parts.iter()) {
                    *byte = u8::try_from(*part).ok()?;
                }
                Some(bytes)
            }
            _ => None,
        }
    };
    let Some(multiaddr) = address("multiaddr") else {
        return Ok(None);
    };
    let Some(interface) = address("interface") else {
        return Ok(None);
    };
    let sourceaddr = if source {
        let Some(sourceaddr) = address("sourceaddr") else {
            return Ok(None);
        };
        Some(sourceaddr)
    } else {
        None
    };
    Ok(Some(SelectedIpv4Membership {
        multiaddr,
        interface,
        sourceaddr,
    }))
}

#[cfg(target_os = "linux")]
fn selected_ipv6_membership(value: TermRef<'_>) -> Result<Option<[u8; 20]>, ExceptionSpec> {
    let pairs = match value
        .bounded_map_pairs(usize::MAX, 8)
        .map_err(selected_option_projection_failure)?
    {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let mut payload = [0u8; 20];
    match selected_ioctl_map_value(&pairs, "multiaddr") {
        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "any" => {}
        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "loopback" => {
            payload[15] = 1;
        }
        Some(LexicalBoundedMapField::SmallTuple(parts)) if parts.len() == 8 => {
            for (bytes, part) in payload[..16].chunks_exact_mut(2).zip(parts.iter()) {
                let Ok(part) = u16::try_from(*part) else {
                    return Ok(None);
                };
                bytes.copy_from_slice(&part.to_be_bytes());
            }
        }
        _ => return Ok(None),
    }
    let Some(LexicalBoundedMapField::Small(interface)) =
        selected_ioctl_map_value(&pairs, "interface")
    else {
        return Ok(None);
    };
    let Ok(interface) = u32::try_from(*interface) else {
        return Ok(None);
    };
    // Linux ipv6_mreq has the network-order address followed by native u32.
    payload[16..].copy_from_slice(&interface.to_ne_bytes());
    Ok(Some(payload))
}

#[cfg(target_os = "linux")]
enum SelectedIpv4Filter {
    Null,
    Payload(Vec<u8>),
}

#[cfg(target_os = "linux")]
fn selected_ipv4_filter(value: TermRef<'_>) -> Result<Option<SelectedIpv4Filter>, ExceptionSpec> {
    if value
        .as_atom()
        .map_err(selected_option_projection_failure)?
        .is_some_and(|atom| atom.as_str() == "null")
    {
        return Ok(Some(SelectedIpv4Filter::Null));
    }
    let Some(addresses) = selected_ipv4_membership(value, false)? else {
        return Ok(None);
    };
    let mode = value
        .atom_map_scalar(&Atom::known("mode"), usize::MAX)
        .map_err(selected_option_projection_failure)?;
    let mode = match mode.and_then(|(atom, _)| atom).as_ref().map(Atom::as_str) {
        Some("include") => 1u32,
        Some("exclude") => 0u32,
        _ => return Ok(None),
    };
    let mut sources = Vec::new();
    let mut failure = None;
    let outcome = value
        .visit_atom_map_list(&Atom::known("slist"), 4, |field| {
            let address = match field {
                LexicalBoundedMapField::Atom(atom) => match atom.as_str() {
                    "any" => [0, 0, 0, 0],
                    "loopback" => [127, 0, 0, 1],
                    "broadcast" => [255, 255, 255, 255],
                    _ => return false,
                },
                LexicalBoundedMapField::SmallTuple(parts) if parts.len() == 4 => {
                    let mut bytes = [0u8; 4];
                    for (byte, part) in bytes.iter_mut().zip(parts.iter()) {
                        let Ok(part) = u8::try_from(*part) else {
                            return false;
                        };
                        *byte = part;
                    }
                    bytes
                }
                _ => return false,
            };
            if sources.try_reserve(1).is_err() {
                failure = Some(ExceptionSpec::SystemLimit);
                return false;
            }
            sources.push(address);
            true
        })
        .map_err(selected_option_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if !matches!(
        outcome,
        Some(dreamvm_term::RegionSetListVisit::Proper { .. })
    ) {
        return Ok(None);
    }
    let count = u32::try_from(sources.len()).map_err(|_| ExceptionSpec::SystemLimit)?;
    let length = sources
        .len()
        .checked_mul(4)
        .and_then(|length| length.checked_add(16))
        .ok_or(ExceptionSpec::SystemLimit)?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(length)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    payload.extend_from_slice(&addresses.multiaddr);
    payload.extend_from_slice(&addresses.interface);
    payload.extend_from_slice(&mode.to_ne_bytes());
    payload.extend_from_slice(&count.to_ne_bytes());
    for source in sources {
        payload.extend_from_slice(&source);
    }
    Ok(Some(SelectedIpv4Filter::Payload(payload)))
}

fn selected_named_int_payload(
    value: TermRef<'_>,
    kind: (&str, &str),
) -> Result<Option<i32>, ExceptionSpec> {
    if kind == ("ip", "tos")
        && matches!(
            value.class().map_err(selected_option_projection_failure)?,
            dreamvm_term::LexicalTermClass::Map { .. }
        )
    {
        let precedence = value
            .atom_map_scalar(&Atom::known("precedence"), usize::MAX)
            .map_err(selected_option_projection_failure)?;
        let tos = value
            .atom_map_scalar(&Atom::known("tos"), usize::MAX)
            .map_err(selected_option_projection_failure)?;
        let decode = |field: Option<(Option<Atom>, Option<i64>)>, codes: &[(&str, i32)]| {
            let (atom, integer) = field?;
            if let Some(atom) = atom {
                ip_tos_code(codes, atom.as_str())
            } else {
                integer
                    .and_then(|integer| u32::try_from(integer).ok())
                    .map(|integer| i32::from(integer as u8))
            }
        };
        let Some(precedence) = decode(precedence, IP_TOS_PRECEDENCE_CODES) else {
            return Ok(None);
        };
        let Some(tos) = decode(tos, IP_TOS_LEGACY_CODES) else {
            return Ok(None);
        };
        // OTP truncates numeric map fields to unsigned char before masking.
        return Ok(Some(((precedence << 5) & 0xe0) | ((tos << 1) & 0x1e)));
    }
    let atom = value
        .as_atom()
        .map_err(selected_option_projection_failure)?;
    if let Some(atom) = atom {
        return Ok(match kind {
            ("ip", "tos") if !cfg!(windows) => ip_tos_code(IP_TOS_LEGACY_CODES, atom.as_str())
                .filter(|_| atom.as_str() != "default")
                .map(|value| value << 1)
                .or_else(|| ip_tos_code(IP_TOS_DSCP_CODES, atom.as_str()).map(|value| value << 2)),
            ("ip", "mtu_discover") => ip_tos_code(IP_MTU_DISCOVER_MODES, atom.as_str()),
            ("ipv6", "mtu_discover") => ip_tos_code(IPV6_MTU_DISCOVER_MODES, atom.as_str()),
            ("ipv6", "addrform") => match atom.as_str() {
                "inet" => Some(libc::AF_INET),
                "inet6" => Some(libc::AF_INET6),
                "local" => Some(libc::AF_UNIX),
                "unspec" => Some(libc::AF_UNSPEC),
                _ => None,
            },
            ("ipv6", "multicast_hops" | "unicast_hops") if atom.as_str() == "default" => Some(-1),
            _ => None,
        });
    }
    let integer = match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        TermIntegerSignMagnitude::Nonnegative(value) => i32::try_from(value).ok(),
        TermIntegerSignMagnitude::Negative(value) => i64::try_from(value)
            .ok()
            .and_then(i64::checked_neg)
            .and_then(|value| i32::try_from(value).ok()),
        _ => None,
    };
    Ok(integer.filter(|integer| {
        kind.1 != "multicast_hops" && kind.1 != "unicast_hops" || (0..=255).contains(integer)
    }))
}

fn selected_structured_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(kind) = selected_structured_option(level, number) else {
        return selected_open_result(call, args, "invalid", "socket_option");
    };
    if !matches!(
        kind,
        ("socket", "linger")
            | ("ip" | "ipv6", "mtu_discover")
            | ("ipv6", "addrform")
            | ("ip", "tos")
            | ("ip", "multicast_if")
            | ("ip", "msfilter")
            | (
                "ip",
                "add_membership"
                    | "drop_membership"
                    | "add_source_membership"
                    | "drop_source_membership"
                    | "block_source"
                    | "unblock_source"
            )
            | (
                "ipv6",
                "multicast_hops" | "unicast_hops" | "add_membership" | "drop_membership"
            )
    ) {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let result = args.with_term_ref(
        3,
        |value| -> Result<Option<socket_setopt_host_selected::HostSetOption>, ExceptionSpec> {
            #[cfg(target_os = "linux")]
            if kind == ("ip", "msfilter") {
                return Ok(selected_ipv4_filter(value)?
                    .map(socket_setopt_host_selected::HostSetOption::Ipv4Filter));
            }
            #[cfg(target_os = "linux")]
            if matches!(
                kind,
                (
                    "ip",
                    "add_membership"
                        | "drop_membership"
                        | "add_source_membership"
                        | "drop_source_membership"
                        | "block_source"
                        | "unblock_source"
                )
            ) {
                let source = !matches!(kind.1, "add_membership" | "drop_membership");
                return Ok(selected_ipv4_membership(value, source)?.map(|request| {
                    socket_setopt_host_selected::HostSetOption::Ipv4Membership { number, request }
                }));
            }
            #[cfg(target_os = "linux")]
            if matches!(kind, ("ipv6", "add_membership" | "drop_membership")) {
                return Ok(selected_ipv6_membership(value)?.map(|payload| {
                    socket_setopt_host_selected::HostSetOption::Ipv6Membership {
                        level,
                        number,
                        payload,
                    }
                }));
            }
            if kind == ("socket", "linger") {
                Ok(selected_linger_payload(value)?.map(|(onoff, seconds)| {
                    socket_setopt_host_selected::HostSetOption::Linger { onoff, seconds }
                }))
            } else if kind == ("ip", "multicast_if") {
                Ok(selected_ipv4_option_address(value)?.map(|address| {
                    socket_setopt_host_selected::HostSetOption::Ipv4Address {
                        level,
                        number,
                        address,
                    }
                }))
            } else {
                Ok(selected_named_int_payload(value, kind)?.map(|value| {
                    socket_setopt_host_selected::HostSetOption::Integer {
                        level,
                        number,
                        value,
                    }
                }))
            }
        },
    );
    drop(state);
    match result {
        Ok(Ok(Some(operation))) => socket_setopt_host_selected::start(slot, operation),
        Ok(Ok(None)) => selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_socket_raise(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
    }
}

fn selected_native_invalid_value<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let invalid = builder.atom(Atom::known("invalid"))?;
        let value = builder.atom(Atom::known("value"))?;
        let reason = builder.tuple(&[invalid, value])?;
        let error = builder.atom(Atom::known("error"))?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

fn selected_native_payload(value: TermRef<'_>) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    if let Some(binary) = selected_native_binary(value)? {
        return Ok(Some(binary));
    }
    if let Some(integer) = selected_option_payload(value, OptShape::Int)? {
        return Ok(Some(integer));
    }
    selected_option_payload(value, OptShape::Bool)
}

fn selected_native_binary(value: TermRef<'_>) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    if let Some(binary) = value
        .as_binary_bytes()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(Some(binary));
    }
    // OTP's GET_BIN also accepts nested iolists and binary improper tails.
    // Walk under the lexical owner; only initialized bytes leave this call.
    let mut bytes = Vec::new();
    let mut failure = None;
    let mut invalid = false;
    let visit = value
        .walk_selected(|event| {
            let TermRefWalkEvent::Enter { edge, value } = event else {
                return TermRefWalkControl::Skip;
            };
            let binary = value.with_binary_bytes(|part| {
                bytes
                    .try_reserve(part.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.extend_from_slice(part);
                Ok::<(), ExceptionSpec>(())
            });
            match binary {
                Ok(Some(Ok(()))) => return TermRefWalkControl::Skip,
                Ok(Some(Err(error))) => failure = Some(error),
                Err(error) => failure = Some(selected_option_projection_failure(error)),
                Ok(None) => {
                    if value.is_nil() {
                        return TermRefWalkControl::Skip;
                    }
                    if let Some(byte) = value.as_small() {
                        if matches!(edge, TermRefWalkEdge::ListHead)
                            && let Ok(byte) = u8::try_from(byte)
                        {
                            if bytes.try_reserve(1).is_err() {
                                failure = Some(ExceptionSpec::SystemLimit);
                            } else {
                                bytes.push(byte);
                                return TermRefWalkControl::Skip;
                            }
                        } else {
                            invalid = true;
                        }
                    } else {
                        match value.with_cons(|_, _| ()) {
                            Ok(Some(())) => return TermRefWalkControl::ListCell,
                            Ok(None) => invalid = true,
                            Err(error) => failure = Some(selected_option_projection_failure(error)),
                        }
                    }
                }
            }
            TermRefWalkControl::Stop
        })
        .map_err(selected_option_projection_failure)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if invalid || !matches!(visit, TermRefWalkVisit::Complete { .. }) {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn selected_native_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let payload = match args.with_term_ref(3, selected_native_payload) {
        Ok(Ok(Some(payload))) => payload,
        Ok(Ok(None)) => return selected_native_invalid_value(call, args),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    drop(state);
    socket_setopt_host_selected::start(
        slot,
        socket_setopt_host_selected::HostSetOption::Raw {
            level,
            number,
            payload,
        },
    )
}

enum SelectedNativeRead {
    Integer,
    Boolean,
    Binary(Vec<u8>),
}

fn selected_native_read_spec(
    value: TermRef<'_>,
) -> Result<Option<SelectedNativeRead>, ExceptionSpec> {
    if let Some(atom) = value
        .as_atom()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(match atom.as_str() {
            "integer" => Some(SelectedNativeRead::Integer),
            "boolean" => Some(SelectedNativeRead::Boolean),
            _ => None,
        });
    }
    if let Some(binary) = value
        .as_binary_bytes()
        .map_err(selected_option_projection_failure)?
    {
        return Ok(Some(SelectedNativeRead::Binary(binary)));
    }
    let size = match value
        .integer_sign_magnitude()
        .map_err(selected_option_projection_failure)?
    {
        TermIntegerSignMagnitude::Nonnegative(size) => i32::try_from(size).ok(),
        TermIntegerSignMagnitude::Negative(size) => i64::try_from(size)
            .ok()
            .and_then(i64::checked_neg)
            .and_then(|size| i32::try_from(size).ok()),
        _ => None,
    };
    let Some(size) = size else {
        return Ok(None);
    };
    // OTP converts GET_INT to socklen_t and verifies a round trip back to int.
    // Keep that width conversion before the fallible host buffer reservation.
    let native_size = size as libc::socklen_t;
    if native_size as i32 != size {
        return Ok(None);
    }
    let size = usize::try_from(native_size).map_err(|_| ExceptionSpec::SystemLimit)?;
    let mut binary = Vec::new();
    binary
        .try_reserve_exact(size)
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    binary.resize(size, 0);
    Ok(Some(SelectedNativeRead::Binary(binary)))
}

/// OTP's native getter carries a sized or seeded byte buffer, or one scalar
/// codec. Only host bytes are captured across destination construction.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_getopt",
    arity = 5,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_getopt_5_selected<'call>(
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
    let number = match selected_socket_option_number(args, 2) {
        Ok(Some(number)) => number,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let level = match selected_option_level(args) {
        Ok(SelectedOptionLevel::Native(level)) => level,
        Ok(SelectedOptionLevel::IntegerRange) => {
            return selected_socket_integer_range(call, args, 1);
        }
        Ok(SelectedOptionLevel::Otp) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let native = match selected_socket_atom_arg(args, 3) {
        Ok(kind) => kind.is_some_and(|kind| kind.as_str() == "native"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    if !native {
        return selected_plain_get(call, args, &slot, level, number);
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let spec = match args.with_term_ref(4, selected_native_read_spec) {
        Ok(Ok(Some(spec))) => spec,
        Ok(Ok(None)) => return selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let result = match spec {
        SelectedNativeRead::Integer => selected_option_int(slot.primary_fd, level, number)
            .map(|value| SelectedOptionValue::Integer(i64::from(value))),
        SelectedNativeRead::Boolean => selected_option_int(slot.primary_fd, level, number)
            .map(|value| SelectedOptionValue::Bool(value != 0)),
        SelectedNativeRead::Binary(mut binary) => crate::raw_sockopt::raw_getsockopt_into_ordinal(
            slot.primary_fd,
            level,
            number,
            &mut binary,
        )
        .map(|length| {
            binary.truncate(length);
            SelectedOptionValue::Binary(binary)
        }),
    };
    drop(state);
    match result {
        Ok(value) => selected_option_return(call, args, value),
        Err(error) => selected_open_result(call, args, "error", io_reason(&error)),
    }
}

fn selected_plain_set<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    slot: Arc<Slot>,
    level: i32,
    number: i32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(option) = selected_plain_option(level, number) else {
        return selected_structured_set(call, args, slot, level, number);
    };
    if option.access != OptAccess::ReadWrite {
        return selected_open_result(call, args, "invalid", "socket_option");
    }
    let state = slot.state.lock().expect("socket slot poisoned");
    if matches!(&*state, SockState::Closed) {
        return selected_open_result(call, args, "error", "closed");
    }
    let payload = match args.with_term_ref(3, |value| selected_option_payload(value, option.shape))
    {
        Ok(Ok(Some(payload))) => payload,
        Ok(Ok(None)) => return selected_open_result(call, args, "invalid", "value"),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    drop(state);
    socket_setopt_host_selected::start(
        slot,
        socket_setopt_host_selected::HostSetOption::Raw {
            level,
            number,
            payload,
        },
    )
}

/// The OTP wrapper passes the descriptor-local `rcvbuf` option as level
/// `otp`, number 1004, native flag zero. Installing `ok` before mutation
/// keeps a failed result terminal from changing the listener's option state.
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
    socket_options_selected::set(call, args)
}

/// Read the same descriptor-local pair under the owner, then construct
/// `{ok, Size | {Reads, Size}}` in the caller's selected destination.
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
    socket_options_selected::get(call, args)
}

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

struct SelectedSendVector {
    chunks: Vec<Vec<u8>>,
    byte_len: usize,
    has_tail: bool,
}

enum SelectedSendVectorRejection {
    Invalid,
    Exception(ExceptionSpec),
}

/// OTP's `enif_inspect_iovec` examines at most `iov_max` list elements per
/// NIF invocation. `prim_socket:sendv_result/5` retries the remaining list
/// immediately when the inspected prefix was written in full.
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

fn try_writev_now(
    wr: &SelectedWriter,
    vector: &SelectedSendVector,
) -> Result<WriteNow, ExceptionSpec> {
    let mut slices = Vec::new();
    slices
        .try_reserve_exact(vector.chunks.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    slices.extend(vector.chunks.iter().map(|chunk| io::IoSlice::new(chunk)));
    let attempt = match wr {
        SelectedWriter::Owned(wr) => {
            let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(write) = write.as_ref() else {
                return Ok(WriteNow::Error(io::ErrorKind::NotConnected.into()));
            };
            nix::sys::uio::writev(write.as_fd(), &slices).map_err(nix_io_error)
        }
        SelectedWriter::Datagram(socket) => {
            nix::sys::uio::writev(socket.as_fd(), &slices).map_err(nix_io_error)
        }
        SelectedWriter::Nonowning(descriptor) => descriptor.writev(&slices),
    };
    Ok(match attempt {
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
    })
}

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
            SockState::Stream(stream) => SelectedWriter::Owned(Arc::clone(&stream.wr)),
            SockState::Udp(socket) => SelectedWriter::Datagram(Arc::clone(socket)),
            SockState::Nonowning {
                descriptor,
                connecting: true,
                ..
            } => {
                let _ = descriptor;
                return selected_open_result(call, args, "invalid", "state");
            }
            SockState::Nonowning { descriptor, .. } => SelectedWriter::Nonowning(*descriptor),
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
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
        QueueAdmission::Waiting(registration) => {
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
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
                slot.write_selected.store(true, Ordering::Release);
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
                slot.write_selected.store(true, Ordering::Release);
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
            SockState::Stream(stream) => SelectedWriter::Owned(Arc::clone(&stream.wr)),
            SockState::Udp(socket) => SelectedWriter::Datagram(Arc::clone(socket)),
            SockState::Nonowning {
                descriptor,
                connecting: true,
                ..
            } => {
                let _ = descriptor;
                return selected_open_result(call, args, "invalid", "state");
            }
            SockState::Nonowning { descriptor, .. } => SelectedWriter::Nonowning(*descriptor),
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
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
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
            slot.write_selected.store(true, Ordering::Release);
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
    let attempt = selected_try_write_now(&wr, &data, flags);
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
                slot.write_selected.store(true, Ordering::Release);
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
                slot.write_selected.store(true, Ordering::Release);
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

fn selected_sendto_address_arg(
    args: BifArgs<'_>,
) -> Result<Option<socket2::SockAddr>, ExceptionSpec> {
    match args.with_term_ref(2, |value| {
        let projection = value.bounded_map_pairs(usize::MAX, 8)
            .map_err(selected_option_projection_failure)?;
        let pairs = match projection {
            RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
            RegionSetBoundedMapProjection::NotMap => return Ok(None),
            RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
        };
        let family = selected_ioctl_map_value(&pairs, "family");
        let native = match family {
            Some(LexicalBoundedMapField::Small(family)) => match i32::try_from(*family) {
                Ok(family) => Some(family),
                Err(_) => return Ok(None),
            },
            Some(LexicalBoundedMapField::Atom(family)) if family.as_str() == "unspec" => Some(libc::AF_UNSPEC),
            _ => None,
        };
        if let Some(family) = native {
            let Some(bytes) = value.atom_map_iodata(&Atom::known("addr"))
                .map_err(selected_option_projection_failure)? else { return Ok(None); };
            return Ok(crate::raw_sockopt::sendto_native_address(family, &bytes));
        }
        if matches!(family, Some(LexicalBoundedMapField::Atom(family)) if family.as_str() == "local") {
            let Some(path) = value.atom_map_iodata(&Atom::known("path"))
                .map_err(selected_option_projection_failure)? else { return Ok(None); };
            return Ok(crate::raw_sockopt::sendto_local_address(&path));
        }
        match selected_endpoint_ref_with_pair_limit(value, usize::MAX)? {
            Some(SocketEndpoint::Inet(address)) => Ok(Some(address.into())),
            Some(SocketEndpoint::Local(_)) | None => Ok(None),
        }
    }) {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn selected_sendto_invalid_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let invalid = builder.atom(Atom::known("invalid"))?;
        let reason = builder.atom(Atom::known(reason))?;
        let detail = builder.tuple(&[invalid, reason])?;
        let result = builder.tuple(&[error, detail])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Keep the descriptor owner locked across the one synchronous syscall.
/// The readiness task never receives this payload or performs a retry.
fn selected_try_sendto_now(
    slot: &Slot,
    data: &[u8],
    flags: i32,
    address: &socket2::SockAddr,
) -> Result<WriteNow, &'static str> {
    use std::os::fd::AsRawFd;
    let state = slot.state.lock().expect("socket slot poisoned");
    let fd = match &*state {
        SockState::Closed => return Err("closed"),
        SockState::Connecting(_)
        | SockState::Nonowning {
            connecting: true, ..
        } => return Err("state"),
        SockState::Raw(socket) => socket.as_raw_fd(),
        SockState::Udp(socket) => socket.as_fd().as_raw_fd(),
        SockState::Listener(listener) => listener.as_fd().as_raw_fd(),
        SockState::Nonowning { descriptor, .. } => descriptor.0,
        SockState::Stream(stream) => {
            let write = stream
                .wr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(write) = write.as_ref() else {
                return Err("closed");
            };
            return Ok(selected_sendto_attempt(
                crate::raw_sockopt::sendto_ordinal(write.as_fd().as_raw_fd(), data, flags, address),
                data.len(),
            ));
        }
    };
    Ok(selected_sendto_attempt(
        crate::raw_sockopt::sendto_ordinal(fd, data, flags, address),
        data.len(),
    ))
}

fn selected_sendto_attempt(result: io::Result<usize>, length: usize) -> WriteNow {
    match result {
        Ok(written) if written == length => WriteNow::Complete(written),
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

fn arm_queued_sendto_ready_ref(slot: &Slot, registration: Arc<SelectRegistration>) {
    let socket_ref = slot.registry.socket_ref.clone();
    let descriptor = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Nonowning { descriptor, .. } => {
                arm_ordinal_ready(socket_ref, registration, *descriptor, true, None);
                return;
            }
            SockState::Raw(socket) => socket.as_fd().try_clone_to_owned(),
            SockState::Udp(socket) => socket.as_fd().try_clone_to_owned(),
            SockState::Listener(listener) => listener.as_fd().try_clone_to_owned(),
            SockState::Connecting(stream) => stream.as_fd().try_clone_to_owned(),
            SockState::Stream(stream) => {
                let write = stream
                    .wr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match write.as_ref() {
                    Some(write) => write.as_fd().try_clone_to_owned(),
                    None => {
                        queue_select_notification(&registration, socket_ref, select_closed());
                        return;
                    }
                }
            }
            SockState::Closed => {
                queue_select_notification(&registration, socket_ref, select_closed());
                return;
            }
        }
    };
    let descriptor = match descriptor {
        Ok(descriptor) => descriptor,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(descriptor) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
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

/// OTP aborts queued writers after a hard send error instead of promoting one.
fn selected_abort_sendto_queue(slot: &Slot, reason: &'static str) {
    let (current, waiting, mut pending) = {
        let mut queue = slot.write_queue.lock().expect("write queue poisoned");
        let mut pending = slot.pending_send.lock().expect("pending send poisoned");
        (
            queue.current.take(),
            std::mem::take(&mut queue.waiting),
            std::mem::take(&mut *pending),
        )
    };
    let reason = Atom::from_utf8(reason.as_bytes()).expect("host errno name is a valid atom");
    if let Some(registration) = current.and_then(|key| pending.remove(&key)) {
        cancel_select_registration(&registration);
    }
    for key in waiting {
        if let Some(registration) = pending.remove(&key) {
            cancel_select_registration(&registration);
            publish_select_notification(
                &registration,
                slot.registry.socket_ref.clone(),
                SelectNotification::Abort(reason.clone()),
            );
        }
    }
    for (_, registration) in pending {
        cancel_select_registration(&registration);
    }
}

/// Send to the wrapper's encoded destination using the socket's write FIFO.
/// The caller retains its binary and address across a select notification;
/// readiness never sends payload on the caller's behalf.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendto",
    arity = 5,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendto_5_selected<'call>(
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
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle = match selected_select_handle_arg(args, 4) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let data = match args.with_term_ref(1, selected_native_binary) {
        Ok(Ok(Some(data))) => data,
        Ok(Ok(None)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let flags = match selected_socket_option_number(args, 3) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 3),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let address = match selected_sendto_address_arg(args) {
        Ok(Some(address)) => address,
        Ok(None) => return selected_open_result(call, args, "invalid", "sockaddr"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_)
            | SockState::Nonowning {
                connecting: true, ..
            } => {
                return selected_sendto_invalid_error(call, args, "state");
            }
            _ => {}
        }
    }
    if isize::try_from(data.len()).is_err() {
        return selected_sendto_invalid_error(call, args, "data_size");
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    {
        let queue = slot.write_queue.lock().expect("write queue poisoned");
        let pending = slot.pending_send.lock().expect("pending send poisoned");
        if queue.current.is_some_and(|current| {
            pending
                .get(&current)
                .is_some_and(|registration| registration.owner != owner)
        }) && queue.waiting.iter().any(|key| {
            pending
                .get(key)
                .is_some_and(|registration| registration.owner == owner)
        }) {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
    }
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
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
            slot.write_selected.store(true, Ordering::Release);
            arm_queued_sendto_ready_ref(&slot, registration);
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
    let attempt = match selected_try_sendto_now(&slot, &data, flags, &address) {
        Ok(attempt) => attempt,
        Err(reason) => {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            return if reason == "closed" {
                selected_open_result(call, args, "error", "closed")
            } else {
                selected_sendto_invalid_error(call, args, "state")
            };
        }
    };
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
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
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
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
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
            selected_abort_sendto_queue(&slot, io_reason(&error));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

/// Send an inspected binary IOV prefix and encoded control messages.
/// The OTP wrapper retains the original message and unsent IOV across select;
/// readiness only notifies the caller and never owns or retries its payload.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendmsg",
    arity = 5,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendmsg_5_selected<'call>(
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
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle = match selected_select_handle_arg(args, 3) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let is_map = match args.with_term_ref(1, |value| value.class()) {
        Ok(Ok(dreamvm_term::LexicalTermClass::Map { .. })) => true,
        Ok(Ok(_)) => false,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    if !is_map {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_)
            | SockState::Nonowning {
                connecting: true, ..
            } => {
                return selected_sendto_invalid_error(call, args, "state");
            }
            _ => {}
        }
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    {
        let queue = slot.write_queue.lock().expect("write queue poisoned");
        let pending = slot.pending_send.lock().expect("pending send poisoned");
        if queue.current.is_some_and(|current| {
            pending
                .get(&current)
                .is_some_and(|registration| registration.owner != owner)
        }) && queue.waiting.iter().any(|key| {
            pending
                .get(key)
                .is_some_and(|registration| registration.owner == owner)
        }) {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
    }
    let already_current = slot
        .write_queue
        .lock()
        .expect("write queue poisoned")
        .current
        .is_some();
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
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
            slot.write_selected.store(true, Ordering::Release);
            arm_queued_sendto_ready_ref(&slot, registration);
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    // OTP checks competing writers before projecting the payload. A newly
    // admitted position is removed if projection rejects before any syscall;
    // an existing current writer retains its position, as send_check_writer does.
    let mut admission = SelectedSendmsgAdmission {
        slot: &slot,
        owner: &owner,
        release: !already_current,
    };
    let projected_address = match args.with_term_ref(1, |value| value.socket_message_address()) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let address = match projected_address {
        dreamvm_term::LexicalSocketField::Absent => None,
        dreamvm_term::LexicalSocketField::Invalid => {
            return selected_open_result(call, args, "invalid", "addr");
        }
        dreamvm_term::LexicalSocketField::Value(value) => match selected_sendmsg_address(value) {
            Ok(Some(value)) => Some(value),
            Ok(None) => return selected_open_result(call, args, "invalid", "addr"),
            Err(exception) => return selected_socket_raise(call, exception),
        },
    };
    let vector = match selected_sendmsg_vector(args) {
        Ok(vector) if !vector.has_tail || matches!(slot.typ, SockType::Stream) => vector,
        Ok(_) | Err(SelectedSendVectorRejection::Invalid) => {
            return selected_open_result(call, args, "invalid", "iov");
        }
        Err(SelectedSendVectorRejection::Exception(exception)) => {
            return selected_socket_raise(call, exception);
        }
    };
    let projected_controls = match args.with_term_ref(1, |value| value.socket_message_controls()) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let controls = match projected_controls {
        dreamvm_term::LexicalSocketField::Absent => Vec::new(),
        dreamvm_term::LexicalSocketField::Invalid => {
            return selected_open_result(call, args, "invalid", "ctrl");
        }
        dreamvm_term::LexicalSocketField::Value(value) => {
            let capacity = slot.otp.lock().expect("socket options poisoned").wctrlsz;
            match selected_sendmsg_controls(value, capacity) {
                Ok(Some(value)) => value,
                Ok(None) => return selected_open_result(call, args, "invalid", "ctrl"),
                Err(exception) => return selected_socket_raise(call, exception),
            }
        }
    };
    admission.release = false;
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = match selected_try_sendmsg_now(&slot, &vector, flags, address.as_ref(), &controls)
    {
        Ok(attempt) => attempt,
        Err(reason) => {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            return if reason == "closed" {
                selected_open_result(call, args, "error", "closed")
            } else {
                selected_sendto_invalid_error(call, args, "state")
            };
        }
    };
    match attempt {
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            if vector.has_tail {
                call.return_built(args, &[], |builder| {
                    let iov = builder.atom(Atom::known("iov"))?;
                    let written = builder.signed_integer(
                        i64::try_from(written)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                    )?;
                    let result = builder.tuple(&[iov, written])?;
                    builder.select(result)
                })
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
            } else {
                call.return_atom(args, Atom::known("ok"))
                    .unwrap_or_else(|failure| {
                        selected_socket_raise(call, selected_socket_install_failure(failure))
                    })
            }
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_send_partial(call, args, written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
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
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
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
            selected_abort_sendto_queue(&slot, io_reason(&error));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

struct SelectedSendmsgAdmission<'source> {
    slot: &'source Slot,
    owner: &'source Pid,
    release: bool,
}

impl Drop for SelectedSendmsgAdmission<'_> {
    fn drop(&mut self) {
        if self.release {
            complete_operation(
                &self.slot.write_queue,
                &self.slot.pending_send,
                Some(self.owner),
            );
        }
    }
}

fn selected_sendmsg_address(
    address: dreamvm_term::LexicalSocketAddress,
) -> Result<Option<socket2::SockAddr>, ExceptionSpec> {
    let field = |name: &str| {
        address
            .fields
            .iter()
            .find_map(|(key, value)| (key.as_str() == name).then_some(value))
    };
    let native = match field("family") {
        Some(LexicalBoundedMapField::Small(family)) => match i32::try_from(*family) {
            Ok(family) => Some(family),
            Err(_) => return Ok(None),
        },
        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "unspec" => {
            Some(libc::AF_UNSPEC)
        }
        _ => None,
    };
    if let Some(family) = native {
        return Ok(address
            .native_data
            .as_deref()
            .and_then(|bytes| crate::raw_sockopt::sendto_native_address(family, bytes)));
    }
    if matches!(field("family"), Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "local")
    {
        return Ok(address
            .local_path
            .as_deref()
            .and_then(crate::raw_sockopt::sendto_local_address));
    }
    let mut pairs = Vec::new();
    pairs
        .try_reserve_exact(address.fields.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for (key, value) in address.fields {
        pairs.push((LexicalBoundedMapField::Atom(key), value));
    }
    Ok(match selected_endpoint_pairs(&pairs)? {
        Some(SocketEndpoint::Inet(address)) => Some(address.into()),
        _ => None,
    })
}

/// Inspect the prefix that the current syscall can consume. Beyond that
/// prefix OTP skips empty binaries and leaves remaining data to its wrapper.
fn selected_sendmsg_vector(
    args: BifArgs<'_>,
) -> Result<SelectedSendVector, SelectedSendVectorRejection> {
    let limit = usize::try_from(host_iov_max().max(16)).unwrap_or(16);
    let result = args.with_term_ref(4, |value| {
        let mut vector = SelectedSendVector {
            chunks: Vec::new(),
            byte_len: 0,
            has_tail: false,
        };
        let mut count = 0usize;
        let mut inspected_tail_cell = false;
        let mut failure = None;
        let visited = value.visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(item) = item else {
                if inspected_tail_cell {
                    vector.has_tail = true;
                } else {
                    failure = Some(SelectedSendVectorRejection::Invalid);
                }
                return false;
            };
            if count >= limit {
                inspected_tail_cell = true;
            }
            let bytes = match item.as_binary_bytes() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    if count >= limit {
                        vector.has_tail = true;
                    } else {
                        failure = Some(SelectedSendVectorRejection::Invalid);
                    }
                    return false;
                }
                Err(error) => {
                    failure = Some(SelectedSendVectorRejection::Exception(
                        selected_option_projection_failure(error),
                    ));
                    return false;
                }
            };
            if count >= limit {
                if bytes.is_empty() {
                    return true;
                }
                vector.has_tail = true;
                return false;
            }
            count += 1;
            let Some(length) = vector
                .byte_len
                .checked_add(bytes.len())
                .filter(|length| *length <= isize::MAX as usize)
            else {
                failure = Some(SelectedSendVectorRejection::Invalid);
                return false;
            };
            vector.byte_len = length;
            if !bytes.is_empty() {
                if vector.chunks.try_reserve(1).is_err() {
                    failure = Some(SelectedSendVectorRejection::Exception(
                        ExceptionSpec::SystemLimit,
                    ));
                    return false;
                }
                vector.chunks.push(bytes);
            }
            true
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visited {
            Ok(TermRefListVisit::Proper { .. }) => Ok(vector),
            Ok(TermRefListVisit::Stopped { .. }) if vector.has_tail => Ok(vector),
            Ok(TermRefListVisit::Improper { .. }) if inspected_tail_cell => {
                vector.has_tail = true;
                Ok(vector)
            }
            Err(error) => Err(SelectedSendVectorRejection::Exception(
                selected_option_projection_failure(error),
            )),
            _ => Err(SelectedSendVectorRejection::Invalid),
        }
    });
    result.unwrap_or_else(|error| {
        Err(SelectedSendVectorRejection::Exception(match error {
            BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
                ExceptionSpec::SystemLimit
            }
            _ => ExceptionSpec::RustPanic,
        }))
    })
}

fn selected_sendmsg_scalar_int(value: &dreamvm_term::LexicalSocketScalar) -> Option<i32> {
    match value {
        dreamvm_term::LexicalSocketScalar::Integer(value) => i32::try_from(*value).ok(),
        _ => None,
    }
}

fn selected_sendmsg_level(value: &dreamvm_term::LexicalSocketScalar) -> Option<i32> {
    match value {
        dreamvm_term::LexicalSocketScalar::Atom(atom) => match atom.as_str() {
            "socket" => Some(libc::SOL_SOCKET),
            "ip" => Some(libc::IPPROTO_IP),
            "ipv6" => Some(libc::IPPROTO_IPV6),
            _ => None,
        },
        _ => selected_sendmsg_scalar_int(value),
    }
}

fn selected_sendmsg_type(level: i32, value: &dreamvm_term::LexicalSocketScalar) -> Option<i32> {
    if let Some(number) = selected_sendmsg_scalar_int(value) {
        return Some(number);
    }
    let dreamvm_term::LexicalSocketScalar::Atom(atom) = value else {
        return None;
    };
    #[cfg(target_os = "linux")]
    {
        let kinds: &[i32] = if level == libc::SOL_SOCKET {
            &[
                libc::SCM_CREDENTIALS,
                libc::SCM_RIGHTS,
                libc::SCM_TIMESTAMP,
                libc::SCM_TIMESTAMPNS,
            ]
        } else if level == libc::IPPROTO_IP {
            &[
                libc::IP_TOS,
                libc::IP_TTL,
                libc::IP_RECVTTL,
                libc::IP_PKTINFO,
                libc::IP_ORIGDSTADDR,
                libc::IP_RECVTOS,
                libc::IP_RECVERR,
            ]
        } else if level == libc::IPPROTO_IPV6 {
            &[
                libc::IPV6_PKTINFO,
                libc::IPV6_HOPLIMIT,
                libc::IPV6_TCLASS,
                libc::IPV6_RECVTCLASS,
                libc::IPV6_RECVERR,
                11,
            ]
        } else {
            &[]
        };
        kinds
            .iter()
            .copied()
            .find(|kind| selected_pktoption_name(level, *kind) == Some(atom.as_str()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (level, atom);
        None
    }
}

fn selected_sendmsg_controls(
    controls: Vec<dreamvm_term::LexicalSocketControlMessage>,
    capacity: usize,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    use dreamvm_term::{
        LexicalSocketControlData as Data, LexicalSocketControlValue as Value,
        LexicalSocketScalar as Scalar,
    };
    let mut encoded = Vec::new();
    encoded
        .try_reserve_exact(controls.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for control in controls {
        let Some(level) = selected_sendmsg_level(&control.level) else {
            return Ok(None);
        };
        let Some(kind) = selected_sendmsg_type(level, &control.kind) else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        match (control.data, control.value) {
            (Some(Data::Bytes(data)), None) => bytes = data,
            (Some(Data::Scalar(value)), None) => {
                let number = match value {
                    Scalar::Atom(atom) if atom.as_str() == "true" => Some(1),
                    Scalar::Atom(atom) if atom.as_str() == "false" => Some(0),
                    _ => selected_sendmsg_scalar_int(&value),
                };
                let Some(number) = number else {
                    return Ok(None);
                };
                bytes
                    .try_reserve_exact(4)
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.extend_from_slice(&number.to_ne_bytes());
            }
            (None, Some(value)) => {
                let Scalar::Atom(atom) = &control.kind else {
                    return Ok(None);
                };
                let name = atom.as_str();
                if (level == libc::IPPROTO_IP && name == "ttl")
                    || (level == libc::IPPROTO_IPV6 && matches!(name, "hoplimit" | "tclass"))
                {
                    let Value::Scalar(value) = value else {
                        return Ok(None);
                    };
                    let Some(number) = selected_sendmsg_scalar_int(&value) else {
                        return Ok(None);
                    };
                    bytes
                        .try_reserve_exact(4)
                        .map_err(|_| ExceptionSpec::SystemLimit)?;
                    bytes.extend_from_slice(&number.to_ne_bytes());
                } else if level == libc::IPPROTO_IP && name == "tos" {
                    let Some(number) = selected_sendmsg_tos(&value) else {
                        return Ok(None);
                    };
                    bytes
                        .try_reserve_exact(4)
                        .map_err(|_| ExceptionSpec::SystemLimit)?;
                    bytes.extend_from_slice(&number.to_ne_bytes());
                } else if level == libc::SOL_SOCKET && matches!(name, "timestamp" | "timestampns") {
                    let Value::Fields(fields) = value else {
                        return Ok(None);
                    };
                    let integer = |name| {
                        fields.iter().find_map(|(key, value)| match value {
                            Scalar::Integer(value) if key.as_str() == name => Some(*value),
                            _ => None,
                        })
                    };
                    let (Some(seconds), Some(fraction)) = (
                        integer("sec"),
                        integer(if name == "timestamp" { "usec" } else { "nsec" }),
                    ) else {
                        return Ok(None);
                    };
                    bytes = match crate::raw_sockopt::sendmsg_time_payload(
                        seconds,
                        fraction,
                        name == "timestampns",
                    ) {
                        Ok(Some(bytes)) => bytes,
                        Ok(None) => return Ok(None),
                        Err(_) => return Err(ExceptionSpec::SystemLimit),
                    };
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        }
        encoded.push(crate::raw_sockopt::SendControl {
            level,
            kind,
            data: bytes,
        });
    }
    crate::raw_sockopt::sendmsg_control(&encoded, capacity).map_err(|_| ExceptionSpec::SystemLimit)
}

fn selected_sendmsg_tos(value: &dreamvm_term::LexicalSocketControlValue) -> Option<i32> {
    use dreamvm_term::{LexicalSocketControlValue as Value, LexicalSocketScalar as Scalar};
    match value {
        Value::Scalar(Scalar::Integer(value)) => i32::try_from(*value).ok(),
        Value::Scalar(Scalar::Atom(atom)) => ip_tos_code(IP_TOS_LEGACY_CODES, atom.as_str())
            .filter(|_| atom.as_str() != "default")
            .map(|value| value << 1)
            .or_else(|| ip_tos_code(IP_TOS_DSCP_CODES, atom.as_str()).map(|value| value << 2)),
        Value::Fields(fields) => {
            let field = |name| {
                fields
                    .iter()
                    .find_map(|(key, value)| (key.as_str() == name).then_some(value))
            };
            let decode = |value: Option<&Scalar>, codes: &[(&str, i32)]| match value {
                Some(Scalar::Atom(atom)) => ip_tos_code(codes, atom.as_str()),
                Some(Scalar::Integer(value)) => u32::try_from(*value)
                    .ok()
                    .map(|value| i32::from(value as u8)),
                _ => None,
            };
            let precedence = decode(field("precedence"), IP_TOS_PRECEDENCE_CODES)?;
            let tos = decode(field("tos"), IP_TOS_LEGACY_CODES)?;
            Some(((precedence << 5) & 0xe0) | ((tos << 1) & 0x1e))
        }
        _ => None,
    }
}

fn selected_try_sendmsg_now(
    slot: &Slot,
    vector: &SelectedSendVector,
    flags: i32,
    address: Option<&socket2::SockAddr>,
    control: &[u8],
) -> Result<WriteNow, &'static str> {
    use std::os::fd::AsRawFd;
    let state = slot.state.lock().expect("socket slot poisoned");
    let fd = match &*state {
        SockState::Closed => return Err("closed"),
        SockState::Connecting(_)
        | SockState::Nonowning {
            connecting: true, ..
        } => return Err("state"),
        SockState::Raw(socket) => socket.as_raw_fd(),
        SockState::Udp(socket) => socket.as_fd().as_raw_fd(),
        SockState::Listener(listener) => listener.as_fd().as_raw_fd(),
        SockState::Nonowning { descriptor, .. } => descriptor.0,
        SockState::Stream(stream) => {
            let write = stream
                .wr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(write) = write.as_ref() else {
                return Err("closed");
            };
            return Ok(selected_sendto_attempt(
                crate::raw_sockopt::sendmsg_ordinal(
                    write.as_fd().as_raw_fd(),
                    &vector.chunks,
                    flags,
                    address,
                    control,
                ),
                vector.byte_len,
            ));
        }
    };
    Ok(selected_sendto_attempt(
        crate::raw_sockopt::sendmsg_ordinal(fd, &vector.chunks, flags, address, control),
        vector.byte_len,
    ))
}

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

enum SelectedRecvHandle {
    Poll,
    Select {
        reference: dreamvm_term::Ref,
        key: RefKey,
    },
}

fn selected_recv_handle_arg(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<SelectedRecvHandle, ExceptionSpec> {
    selected_recv_handle_arg_at(args, registry, 3)
}

fn selected_recv_handle_arg_at(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
    ordinal: usize,
) -> Result<SelectedRecvHandle, ExceptionSpec> {
    if selected_socket_atom_arg(args, ordinal)?.is_some_and(|atom| atom.as_str() == "zero") {
        return Ok(SelectedRecvHandle::Poll);
    }
    let reference = selected_select_handle_arg(args, ordinal)?.ok_or(ExceptionSpec::Badarg)?;
    let key = selected_socket_select_ref_key(&reference, registry)?;
    Ok(SelectedRecvHandle::Select { reference, key })
}

/// Private OTP receive leaf. A select request retains only its canonical
/// handle and source-free stream owner while the caller waits; bytes returned
/// by the host syscall enter the destination builder as owned binary data.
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
    if matches!(
        slot.typ,
        SockType::Dgram | SockType::Raw | SockType::SeqPacket
    ) {
        return socket_recvfrom_selected::receive_binary(call, args);
    }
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
            SockState::Stream(stream) => Some(Arc::clone(&stream.rd)),
            SockState::Nonowning { .. } | SockState::Udp(_) => None,
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    let zero_plan = slot.zero_length_read_plan();
    let buffers = match if slot.typ.is_message_oriented() {
        prepare_message_read(length, zero_plan.1)
    } else {
        prepare_stream_read(length, zero_plan)
    } {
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
                #[cfg(feature = "socket-exit-associations")]
                slot.exit_associations.get(),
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
                    slot.read_selected.store(true, Ordering::Release);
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
            match &rd {
                Some(rd) => try_read_now(rd, length, zero_plan, flags, buffers),
                None if slot.typ.is_message_oriented() => {
                    try_message_read(slot.primary_fd, flags, buffers)
                }
                None => try_read_fd(slot.primary_fd, length, zero_plan, flags, buffers),
            },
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
                    slot.read_selected.store(true, Ordering::Release);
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
                    slot.read_selected.store(true, Ordering::Release);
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
        "recv" | "recvfrom" | "recvmsg" | "recvmmsg" => take_owned_queued_select(
            &slot.read_queue,
            &slot.pending_recv,
            &handle_key,
            owner.as_ref(),
        ),
        "send" | "sendto" | "sendmsg" | "sendv" | "sendfile" => take_owned_queued_select(
            &slot.write_queue,
            &slot.pending_send,
            &handle_key,
            owner.as_ref(),
        ),
        _ => None,
    };
    let result = registration
        .map(|registration| {
            let source = {
                let mut active = slot
                    .active_sendfile
                    .lock()
                    .expect("active sendfile poisoned");
                if active.as_ref().is_some_and(|active| {
                    active.key == handle_key && Arc::ptr_eq(&active.registration, &registration)
                }) {
                    active.take()
                } else {
                    None
                }
            };
            drop(source);
            cancel_select_registration(&registration)
        })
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

#[derive(Clone, Copy)]
enum SelectedIoctlRequest {
    Known(&'static str, libc::c_ulong),
    Unsupported,
}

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

fn selected_ioctl_fd<T>(
    slot: &Arc<Slot>,
    operation: impl FnOnce(BorrowedFd<'_>) -> io::Result<T>,
    ordinal_operation: impl FnOnce(i32) -> io::Result<T>,
) -> Result<T, &'static str> {
    let state = slot.state.lock().expect("slot");
    if matches!(&*state, SockState::Closed) {
        return Err("closed");
    }
    if let SockState::Nonowning { descriptor, .. } = &*state {
        return ordinal_operation(descriptor.0).map_err(|error| io_reason(&error));
    }
    with_host_socket(&state, |socket| operation(socket.as_fd())).map_err(|error| io_reason(&error))
}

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

fn selected_ioctl_map_value<'a>(
    pairs: &'a [(LexicalBoundedMapField, LexicalBoundedMapField)],
    name: &str,
) -> Option<&'a LexicalBoundedMapField> {
    pairs.iter().find_map(|(key, value)| match key {
        LexicalBoundedMapField::Atom(atom) if atom.as_str() == name => Some(value),
        _ => None,
    })
}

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

// The loaded OTP encoder forwards its structured error as the flags argument.
// Return that exact argument instead of decoding it as a map, which crashes
// pinned OTP. Other malformed private arguments keep their existing rejection.
fn selected_ioctl_encoded_flag_error(args: BifArgs<'_>) -> Result<bool, ExceptionSpec> {
    fn tagged(value: TermRef<'_>, tags: &[&str]) -> Result<bool, RegionSetTermProjectionRejection> {
        if value.tuple_arity()? != Some(2) {
            return Ok(false);
        }
        let Some(tag) = value.with_tuple_element(0, |field| field.as_atom())? else {
            return Ok(false);
        };
        if tag?.is_none_or(|tag| tag.as_str() != tags[0]) {
            return Ok(false);
        }
        if tags.len() == 1 {
            return Ok(true);
        }
        value
            .with_tuple_element(1, |field| tagged(field, &tags[1..]))?
            .unwrap_or(Ok(false))
    }
    match args.with_term_ref(3, |value| {
        tagged(value, &["error", "invalid", "ioctl_flag"])
    }) {
        Ok(Ok(error)) => Ok(error),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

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

enum SelectedIoctlWriteResult {
    Ok,
    Error(&'static str),
    Invalid(&'static str),
}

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
    let result = selected_ioctl_fd(
        &slot,
        |fd| socket_ioctl::selected_ioctl_nullary(fd, name, code),
        |fd| socket_ioctl::selected_ioctl_nullary_ordinal(fd, name, code),
    );
    selected_ioctl_read_terminal(call, args, result)
}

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
        selected_ioctl_fd(
            &slot,
            |fd| socket_ioctl::selected_ioctl_by_index(fd, code, index),
            |fd| socket_ioctl::selected_ioctl_by_index_ordinal(fd, code, index),
        )
    } else {
        let interface = match args.with_term_ref(2, selected_ioctl_interface_name) {
            Ok(Ok(value)) => value,
            Ok(Err(exception)) => return selected_socket_raise(call, exception),
            Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
        };
        selected_ioctl_fd(
            &slot,
            |fd| socket_ioctl::selected_ioctl_by_name(fd, name, code, &interface),
            |fd| socket_ioctl::selected_ioctl_by_name_ordinal(fd, name, code, &interface),
        )
    };
    selected_ioctl_read_terminal(call, args, result)
}

/// OTP's public `prim_socket:ioctl/4` supplies a numeric request and, for
/// `sifflags`, an already encoded numeric-key flag map to this private NIF.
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
        match selected_ioctl_encoded_flag_error(args) {
            Ok(true) => {
                return call.return_argument(args, 3).unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            }
            Ok(false) => {}
            Err(exception) => return selected_socket_raise(call, exception),
        }
        // Pinned OTP reads current flags before it inspects the flag map.
        // The slot lock spans both syscalls and the lexical owner borrow.
        let result = selected_ioctl_fd(
            &slot,
            |fd| {
                socket_ioctl::selected_ioctl_set_flags(fd, code, &interface, || {
                    selected_ioctl_flag_changes(args)
                })
            },
            |fd| {
                socket_ioctl::selected_ioctl_set_flags_ordinal(fd, code, &interface, || {
                    selected_ioctl_flag_changes(args)
                })
            },
        );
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
    let result = selected_ioctl_fd(
        &slot,
        |fd| socket_ioctl::selected_ioctl_set(fd, code, &interface, value),
        |fd| socket_ioctl::selected_ioctl_set_ordinal(fd, code, &interface, value),
    );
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

fn selected_socket_count<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    count: u64,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match i64::try_from(count) {
        Ok(count) => builder.signed_integer(count),
        Err(_) => builder.bigint(num_bigint::BigInt::from(count)),
    }
}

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

// OTP retains SELECTED in each descriptor state after readiness cancellation.
// The remaining state bits derive from this same slot's lifecycle and queues.
fn selected_info_states(slot: &Slot) -> (u8, u8) {
    let state = slot.state.lock().expect("socket slot poisoned");
    let mut read = u8::from(slot.bound.load(Ordering::Acquire));
    let mut write = 0;
    if (matches!(slot.origin, SocketOrigin::Created) && matches!(&*state, SockState::Listener(_)))
        || slot.listening.load(Ordering::Acquire)
    {
        read |= 2;
    }
    if !slot
        .pending_accept
        .lock()
        .expect("pending accept poisoned")
        .is_empty()
    {
        read |= 4;
    }
    if matches!(&*state, SockState::Connecting(_)) {
        write |= 8;
    }
    if matches!(&*state, SockState::Stream(_))
        || matches!(&*state, SockState::Udp(socket)
            if socket2::SockRef::from(socket.as_ref()).peer_addr().is_ok())
    {
        write |= 16;
    }
    if let SockState::Nonowning {
        connected,
        connecting,
        ..
    } = &*state
    {
        if *connecting {
            write |= 8;
        }
        if *connected {
            write |= 16;
        }
    }
    if slot.read_selected.load(Ordering::Acquire) {
        read |= 32;
    }
    if slot.write_selected.load(Ordering::Acquire) {
        write |= 32;
    }
    if slot.closing.load(Ordering::Acquire) {
        read |= 128;
        write |= 128;
    }
    if matches!(&*state, SockState::Closed) {
        read |= 64;
        write |= 64;
    }
    (read, write)
}

fn selected_info_state_list<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bits: u8,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut result = builder.nil()?;
    for (bit, name) in [
        (64, "closed"),
        (128, "closing"),
        (32, "selected"),
        (16, "connected"),
        (8, "connecting"),
        (4, "accepting"),
        (2, "listening"),
        (1, "bound"),
    ] {
        if bits & bit != 0 {
            let value = builder.atom(Atom::known(name))?;
            result = builder.cons(value, result)?;
        }
    }
    Ok(result)
}

/// Inspect one VM-local socket without retaining a resident term.
///
/// OTP's public `prim_socket:info/1` translates the numeric protocol returned
/// by this private leaf. Closed snapshots remain valid until owner cleanup.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_info",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_info_1_selected<'call>(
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
    let (domain, typ, protocol, owner, origin, counters, states, readers, writers, acceptors) =
        if let Some(slot) = registry.get(&key) {
            let states = selected_info_states(&slot);
            let counters = slot
                .counters
                .lock()
                .expect("socket counters poisoned")
                .clone();
            let readers = slot
                .pending_recv
                .lock()
                .expect("pending recv poisoned")
                .len()
                + slot
                    .pending_recvfrom
                    .lock()
                    .expect("pending recvfrom poisoned")
                    .len()
                + slot
                    .pending_recvmsg
                    .lock()
                    .expect("pending recvmsg poisoned")
                    .len();
            let writers = slot
                .pending_send
                .lock()
                .expect("pending send poisoned")
                .len();
            let acceptors = slot
                .pending_accept
                .lock()
                .expect("pending accept poisoned")
                .len();
            (
                slot.domain,
                slot.typ,
                slot.protocol,
                slot.owner(),
                slot.origin,
                counters,
                states,
                readers,
                writers,
                acceptors,
            )
        } else if let Some(closed) = registry.closed_info(&key) {
            (
                closed.domain,
                closed.typ,
                closed.protocol,
                None,
                closed.origin,
                closed.counters,
                (closed.read_state, closed.write_state),
                0,
                0,
                0,
            )
        } else {
            return selected_socket_raise(call, ExceptionSpec::Badarg);
        };
    call.return_built(args, &[], move |builder| {
        let mut count_pairs = Vec::new();
        count_pairs
            .try_reserve_exact(if counters.sendfile.is_some() { 24 } else { 16 })
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (name, count) in [
            ("acc_fails", counters.acc_fails),
            ("acc_success", counters.acc_success),
            ("acc_tries", counters.acc_tries),
            ("acc_waits", counters.acc_waits),
            ("read_byte", counters.read_byte),
            ("read_fails", counters.read_fails),
            ("read_pkg", counters.read_pkg),
            ("read_pkg_max", counters.read_pkg_max),
            ("read_tries", counters.read_tries),
            ("read_waits", counters.read_waits),
            ("write_byte", counters.write_byte),
            ("write_fails", counters.write_fails),
            ("write_pkg", counters.write_pkg),
            ("write_pkg_max", counters.write_pkg_max),
            ("write_tries", counters.write_tries),
            ("write_waits", counters.write_waits),
        ] {
            count_pairs.push((Atom::known(name), selected_socket_count(builder, count)?));
        }
        if let Some(sendfile) = &counters.sendfile {
            for (name, count) in [
                ("sendfile", sendfile.cnt),
                ("sendfile_byte", sendfile.byte),
                ("sendfile_fails", sendfile.fails),
                ("sendfile_max", sendfile.max),
                ("sendfile_pkg", sendfile.pkg),
                ("sendfile_pkg_max", sendfile.pkg_max),
                ("sendfile_tries", sendfile.tries),
                ("sendfile_waits", sendfile.waits),
            ] {
                count_pairs.push((Atom::known(name), selected_socket_count(builder, count)?));
            }
        }
        let counters = builder.ordered_atom_map(&count_pairs)?;
        let ctype = match origin {
            SocketOrigin::Created => builder.atom(Atom::known("normal"))?,
            SocketOrigin::Adopted(_) => builder.atom(Atom::known("fromfd"))?,
            SocketOrigin::Duplicated(fd) => {
                let tag = builder.atom(Atom::known("fromfd"))?;
                let fd = builder.signed_integer(i64::from(fd))?;
                builder.tuple(&[tag, fd])?
            }
        };
        let domain = builder.atom(Atom::known(match domain {
            SockDomain::Inet => "inet",
            SockDomain::Inet6 => "inet6",
            SockDomain::Local => "local",
        }))?;
        let typ = builder.atom(Atom::known(typ.name()))?;
        let protocol = builder.signed_integer(i64::from(protocol))?;
        let owner = match owner {
            Some(owner) => builder.pid(owner)?,
            None => builder.atom(Atom::known("undefined"))?,
        };
        let rstates = selected_info_state_list(builder, states.0)?;
        let wstates = selected_info_state_list(builder, states.1)?;
        let readers = selected_socket_count(builder, readers as u64)?;
        let writers = selected_socket_count(builder, writers as u64)?;
        let acceptors = selected_socket_count(builder, acceptors as u64)?;
        let info = builder.ordered_atom_map(&[
            (Atom::known("counters"), counters),
            (Atom::known("ctype"), ctype),
            (Atom::known("domain"), domain),
            (Atom::known("num_acceptors"), acceptors),
            (Atom::known("num_readers"), readers),
            (Atom::known("num_writers"), writers),
            (Atom::known("owner"), owner),
            (Atom::known("protocol"), protocol),
            (Atom::known("rstates"), rstates),
            (Atom::known("type"), typ),
            (Atom::known("wstates"), wstates),
        ])?;
        builder.select(info)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Set the default registry participation for sockets subsequently opened in
/// this VM. Existing sockets retain their descriptor-local setting.
///
/// OTP: `prim_socket.erl::use_registry/1` and
/// `prim_socket_nif.c::esock_command_use_socket_registry`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "use_registry", arity = 1, cost = 3)]
pub fn bif_ps_use_registry_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let enabled = match selected_socket_atom_arg(args, 0) {
        Ok(Some(value)) if value.as_str() == "true" => true,
        Ok(Some(value)) if value.as_str() == "false" => false,
        Ok(_) => {
            return match args.with_term_ref(0, |value| call.raise_socket_invalid_data(value)) {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(failure)) => {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                }
                Err(_) => selected_socket_raise(call, ExceptionSpec::RustPanic),
            };
        }
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_socket_raise(call, selected_socket_install_failure(failure));
        }
    };
    registry
        .default_use_registry
        .store(enabled, Ordering::Release);
    outcome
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

// ---------------------------------------------------------------------------
// prim_socket:setopt/3, getopt/2
// ---------------------------------------------------------------------------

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
// OTP aliases these constants to DSCP CS values, while applying a five-bit
// precedence shift. Preserve that observable mapping rather than normalizing
// the names to three-bit ordinals (prim_socket_nif.c::decode_iptos_tos_value).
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

// ---------------------------------------------------------------------------
// prim_socket:cancel/3
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    use core::convert::Infallible;
    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
        RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_gc::{ProcessHeap, ProcessTermScope, Rootset};
    use dreamvm_term::{
        ExecutionWord, OwnedTerm, PreparedTermBuildPlan, RegionSetPinnedTerm, TermBuildRootMap,
        VmIdentityRuntimeOwner, atom_registry,
    };

    struct SocketTestArguments<'scope, 'heap> {
        words: &'scope [ExecutionWord],
        scope: std::cell::RefCell<&'scope mut ProcessTermScope<'heap>>,
    }

    impl TermScopeBackend for SocketTestArguments<'_, '_> {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.scope
                .borrow_mut()
                .with_term_ref(word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let get = |index| {
                self.words
                    .get(index)
                    .copied()
                    .ok_or(BifArgAccessRejection::OutOfRange {
                        index,
                        len: self.words.len(),
                    })
            };
            self.scope
                .borrow_mut()
                .with_term_ref_pair(get(left)?, get(right)?, |left, right| {
                    visitor.visit(left, right)
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.scope
                .borrow_mut()
                .with_term_ref(word, |value| {
                    value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
                })
                .map_err(BifArgAccessRejection::Resident)?
                .map_err(BifArgAccessRejection::Projection)
        }
    }

    #[derive(Default)]
    struct SocketTestTerminal {
        build: Option<PreparedTermBuildPlan>,
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for SocketTestTerminal {
        fn retain_pin(
            &mut self,
            _value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            Err(NativeCallBackendRejection::Invariant)
        }
        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }
        fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
            false
        }
        fn install_return_build(
            &mut self,
            arguments: &[usize],
            pins: &[usize],
            plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            if !arguments.is_empty()
                || !pins.is_empty()
                || self.build.is_some()
                || self.exception.is_some()
            {
                return Err(NativeCallBackendRejection::Invariant);
            }
            self.build = Some(plan);
            Ok(())
        }
        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            if value.is_some() || self.build.is_some() || self.exception.is_some() {
                return false;
            }
            self.exception = Some(exception);
            true
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum SocketTestReply {
        Atom(String),
        Boolean(bool),
        Data(Vec<u8>),
        Ref(dreamvm_term::Ref),
        Error(String, Option<Vec<u8>>),
        Exception(ExceptionSpec),
        Info { pairs: usize, owner_undefined: bool },
    }

    struct SocketTestYieldingDestination<'lease> {
        lease: &'lease dreamvm_term::SchedulerTermLease,
        result: Option<OwnedTerm>,
    }
    use dreamvm_error::{
        YieldingBuildTarget, YieldingEquality, YieldingListCell, YieldingMapSnapshotId,
        YieldingMapSnapshotStep, YieldingResumeFailure, YieldingRootId,
    };

    impl dreamvm_error::YieldingResumeDestination for SocketTestYieldingDestination<'_> {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            panic!("zero-root receive result requested a retained-root operation")
        }
        fn install_term_plan(
            &mut self,
            plan: PreparedTermBuildPlan,
            roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(roots.is_empty());
            assert!(matches!(target, YieldingBuildTarget::Return));
            let (value, incident) =
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(self.lease, plan, |atom| {
                    Ok::<_, std::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(
                        &atom,
                    ))
                })
                .unwrap_or_else(|_| panic!("received message graph build failed"));
            assert!(!incident);
            assert!(self.result.replace(value).is_none());
            Ok(())
        }
    }

    struct SocketTestTermDomain {
        domain: dreamvm_term::VmIdentityDomain,
        lease: dreamvm_term::SchedulerTermLease,
        _owner: dreamvm_term::TermDomainOwner,
        _runtime: VmIdentityRuntimeOwner,
    }

    thread_local! {
        // A runtime claims its term domain once. Keep that owner alive across
        // every callback in this test thread, including calls in another VM.
        static SOCKET_TEST_TERM_DOMAINS: std::cell::RefCell<Vec<SocketTestTermDomain>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn selected_socket_test_call(
        registry: &PrimSocketRegistry,
        plans: Vec<PreparedTermBuildPlan>,
        body: impl for<'call> FnOnce(
            &mut NativeCall<'call>,
            BifArgs<'call>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call>,
    ) -> SocketTestReply {
        SOCKET_TEST_TERM_DOMAINS.with(|domains| {
            let mut domains = domains.borrow_mut();
            let index = domains
                .iter()
                .position(|fixture| fixture.domain.same_vm(&registry.identity_domain))
                .unwrap_or_else(|| {
                    let runtime = VmIdentityRuntimeOwner::new(registry.identity_domain.clone());
                    let (owner, lease) =
                        runtime.claim_term_domain_owner().expect("test term domain");
                    let index = domains.len();
                    domains.push(SocketTestTermDomain {
                        domain: registry.identity_domain.clone(),
                        lease,
                        _owner: owner,
                        _runtime: runtime,
                    });
                    index
                });
            selected_socket_test_call_in_domain(&domains[index].lease, plans, body)
        })
    }

    fn selected_socket_test_call_in_domain(
        lease: &dreamvm_term::SchedulerTermLease,
        plans: Vec<PreparedTermBuildPlan>,
        body: impl for<'call> FnOnce(
            &mut NativeCall<'call>,
            BifArgs<'call>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call>,
    ) -> SocketTestReply {
        let mut heap = ProcessHeap::new_in_term_domain(lease).expect("test heap");
        let mut words: Vec<ExecutionWord> = Vec::new();
        for plan in plans {
            let built = heap
                .with_term_scope(|mut scope| {
                    scope
                        .prepare_term_build(
                            lease,
                            plan,
                            TermBuildRootMap::from_complete_inventory_ordinals(
                                words.len(),
                                Box::new([]),
                            )
                            .expect("argument root map"),
                            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                            |admission| {
                                let mut roots = Rootset::with_capacity(words.len());
                                for word in &words {
                                    admission.admit(*word).expect("argument root admission");
                                }
                                roots.extend(words.iter_mut());
                                Ok::<_, Infallible>(roots)
                            },
                        )
                        .expect("argument preparation")
                        .build()
                })
                .expect("argument build");
            let mut word = heap.with_term_scope(|scope| scope.nil());
            built.into_parts().0.publish_into(&mut word);
            words.push(word);
        }
        let mut terminal = SocketTestTerminal::default();
        let yielding = heap.with_term_scope(|mut scope| {
            let brand = NativeCallBrand::new();
            let arguments = SocketTestArguments {
                words: &words,
                scope: std::cell::RefCell::new(&mut scope),
            };
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut call = NativeCall::from_backend(&brand, &mut terminal);
            match body(&mut call, args) {
                dreamvm_bif_traits::NativeOutcome::Return(_)
                | dreamvm_bif_traits::NativeOutcome::Except(_) => None,
                dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start) => Some(start),
                other => panic!("unexpected selected socket outcome: {other:?}"),
            }
        });
        if let Some(exception) = terminal.exception {
            assert!(terminal.build.is_none());
            return SocketTestReply::Exception(exception);
        }
        let mut output = heap.with_term_scope(|scope| scope.nil());
        let owned: OwnedTerm = if let Some(start) = yielding {
            assert!(terminal.build.is_none());
            assert_eq!(
                start.root_seed_count(),
                0,
                "cached receive result has no source roots"
            );
            assert_eq!(start.map_snapshot_seed_count(), 0);
            let mut continuation = start.bind(&[], &[]).expect("cached result admission");
            let mut destination = SocketTestYieldingDestination {
                lease,
                result: None,
            };
            assert!(matches!(
                continuation
                    .resume(&mut dreamvm_error::YieldingResumeContext::new(
                        &mut destination
                    ))
                    .expect("cached result settlement"),
                dreamvm_error::YieldingBifStep::Complete { .. }
            ));
            destination
                .result
                .expect("cached result destination publication")
        } else {
            let plan = terminal.build.expect("selected return build");
            let built = heap
                .with_term_scope(|mut scope| {
                    scope
                        .prepare_term_build(
                            lease,
                            plan,
                            TermBuildRootMap::from_complete_inventory_ordinals(
                                words.len(),
                                Box::new([]),
                            )
                            .expect("result root map"),
                            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                            |admission| {
                                let mut roots = Rootset::with_capacity(words.len());
                                for word in &words {
                                    admission.admit(*word).expect("result root admission");
                                }
                                roots.extend(words.iter_mut());
                                Ok::<_, Infallible>(roots)
                            },
                        )
                        .expect("result preparation")
                        .build()
                })
                .expect("result build");
            built.into_parts().0.publish_into(&mut output);
            heap.with_term_scope(|mut scope| scope.detach_owned_term(lease, output))
                .expect("owned result detach")
        };
        drop(words);
        heap.with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    lease,
                    owned,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .expect("owned result preparation")
                .install(&mut output)
        })
        .expect("owned result install");
        heap.with_term_scope(|mut scope| {
            scope.with_term_ref(output, |value| {
                if let dreamvm_term::LexicalTermClass::Map { pairs } = value.class().unwrap() {
                    let owner = value
                        .atom_map_scalar(&Atom::known("owner"), usize::MAX)
                        .unwrap();
                    let owner_undefined = matches!(owner, Some((Some(atom), _))
                    if atom.as_str() == "undefined");
                    return SocketTestReply::Info {
                        pairs,
                        owner_undefined,
                    };
                }
                if let Some(atom) = value.as_atom().expect("result atom projection") {
                    return SocketTestReply::Atom(atom.as_str().to_owned());
                }
                assert_eq!(value.tuple_arity().expect("result tuple"), Some(2));
                let tag = value
                    .with_tuple_element(0, |tag| tag.as_atom().unwrap().unwrap())
                    .unwrap()
                    .unwrap();
                if tag.as_str() == "error" {
                    return value
                        .with_tuple_element(1, |reason| {
                            if let Some(atom) = reason.as_atom().unwrap() {
                                return SocketTestReply::Error(atom.as_str().to_owned(), None);
                            }
                            assert_eq!(reason.tuple_arity().unwrap(), Some(2));
                            let atom = reason
                                .with_tuple_element(0, |reason| reason.as_atom().unwrap().unwrap())
                                .unwrap()
                                .unwrap();
                            let bytes = reason
                                .with_tuple_element(1, |data| {
                                    data.as_binary_bytes().unwrap().unwrap()
                                })
                                .unwrap()
                                .unwrap();
                            SocketTestReply::Error(atom.as_str().to_owned(), Some(bytes))
                        })
                        .unwrap()
                        .unwrap();
                }
                assert_eq!(tag.as_str(), "ok");
                value
                    .with_tuple_element(1, |data| {
                        if let Some(atom) = data.as_atom().unwrap() {
                            return SocketTestReply::Boolean(match atom.as_str() {
                                "true" => true,
                                "false" => false,
                                _ => panic!("unexpected socket boolean result"),
                            });
                        }
                        if let Some(reference) = data.with_ordinary_ref(Clone::clone).unwrap() {
                            return SocketTestReply::Ref(reference);
                        }
                        SocketTestReply::Data(
                            data.as_binary_bytes().unwrap().expect("result binary"),
                        )
                    })
                    .unwrap()
                    .unwrap()
            })
        })
        .expect("owned result projection")
    }

    fn socket_test_plan(reference: dreamvm_term::Ref) -> PreparedTermBuildPlan {
        PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.reference(reference)?;
            builder.select_result(value)
        })
        .expect("reference plan")
    }

    fn socket_test_atom(name: &'static str) -> PreparedTermBuildPlan {
        PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.atom(Atom::known(name))?;
            builder.select_result(value)
        })
        .expect("atom plan")
    }

    fn selected_test_open(registry: &PrimSocketRegistry, use_registry: bool) -> dreamvm_term::Ref {
        let protocol = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(i64::from(libc::IPPROTO_TCP))?;
            builder.select_result(value)
        })
        .unwrap();
        let options = PreparedTermBuildPlan::build(0, move |builder, _| {
            let enabled = builder.atom(Atom::known(if use_registry { "true" } else { "false" }))?;
            let value = builder.ordered_atom_map(&[(Atom::known("use_registry"), enabled)])?;
            builder.select_result(value)
        })
        .unwrap();
        match selected_socket_test_call(
            registry,
            vec![
                socket_test_atom("inet"),
                socket_test_atom("stream"),
                protocol,
                options,
            ],
            bif_ps_nif_open_4_selected_shim,
        ) {
            SocketTestReply::Ref(reference) => reference,
            other => panic!("selected open did not return a socket reference: {other:?}"),
        }
    }

    fn selected_test_recv(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: Option<dreamvm_term::Ref>,
    ) -> SocketTestReply {
        let length = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(4)?;
            builder.select_result(value)
        })
        .unwrap();
        let flags = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(0)?;
            builder.select_result(value)
        })
        .unwrap();
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                length,
                flags,
                handle.map_or_else(|| socket_test_atom("zero"), socket_test_plan),
            ],
            bif_ps_nif_recv_4_selected_shim,
        )
    }

    fn selected_test_cancel(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        selected_test_cancel_operation(registry, socket, "recv", handle)
    }

    fn selected_test_cancel_operation(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        operation: &'static str,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                socket_test_atom(operation),
                socket_test_plan(handle),
            ],
            bif_ps_nif_cancel_3_selected_shim,
        )
    }

    fn selected_test_send(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        let data = PreparedTermBuildPlan::build(0, |builder, _| {
            let value =
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(b"data".to_vec()))?;
            builder.select_result(value)
        })
        .unwrap();
        let flags = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(0)?;
            builder.select_result(value)
        })
        .unwrap();
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                data,
                flags,
                socket_test_plan(handle),
            ],
            bif_ps_nif_send_4_selected_shim,
        )
    }

    fn selected_fill_stream_send_buffer(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
    ) -> usize {
        let slot = registry
            .get(&selected_test_key(socket))
            .expect("live stream slot");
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

    fn selected_test_abort_message(
        message: &dreamvm_resources::PidMessage,
        socket: &dreamvm_term::Ref,
        handle: &dreamvm_term::Ref,
    ) {
        let (payload, token, priority, _) = message.message.clone().into_parts();
        assert!(matches!(token, StagedToken::Preserve));
        assert!(!priority);
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("socket abort must retain its destination recipe")
        };
        assert!(
            matches!(recipe.as_ref(), OwnedMessageBuildRecipe::SocketSelect {
            socket: actual_socket,
            event: SocketSelectEvent::Abort { handle: actual_handle, reason },
        } if actual_socket == socket && actual_handle == handle && reason.as_str() == "closed")
        );
    }

    fn selected_test_close(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
    ) -> SocketTestReply {
        selected_socket_test_call(
            registry,
            vec![socket_test_plan(socket)],
            bif_ps_nif_close_1_selected_shim,
        )
    }

    fn selected_test_ref(registry: &PrimSocketRegistry) -> (dreamvm_term::Ref, RefKey) {
        let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        (
            registry
                .identity_domain
                .mint_ref(words)
                .expect("fixture reference"),
            words,
        )
    }

    fn selected_test_key(reference: &dreamvm_term::Ref) -> RefKey {
        reference
            .ids()
            .try_into()
            .expect("exact three-word socket reference")
    }

    fn selected_listening_socket(
        registry: &Arc<PrimSocketRegistry>,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> (dreamvm_term::Ref, SocketAddr) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().unwrap();
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let listener = tokio::net::TcpListener::from_std(listener).expect("Tokio listener");
        let (reference, key) = selected_test_ref(registry);
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference.clone(), Arc::clone(inbox), false),
            SockDomain::Inet,
            SockType::Stream,
            libc::IPPROTO_TCP,
            Some(owner.clone()),
            SockState::Listener(Arc::new(ModernListener::Tcp(listener))),
        ));
        slot.bound.store(true, Ordering::Release);
        registry.insert(key, slot);
        (reference, address)
    }

    fn selected_test_accept(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: Option<dreamvm_term::Ref>,
    ) -> SocketTestReply {
        let handle = handle.unwrap_or_else(|| selected_test_ref(registry).0);
        selected_socket_test_call(
            registry,
            vec![socket_test_plan(socket), socket_test_plan(handle)],
            bif_ps_nif_accept_2_selected_shim,
        )
    }

    fn selected_test_connect(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        handle: dreamvm_term::Ref,
        address: SocketAddr,
    ) -> SocketTestReply {
        let endpoint = PreparedTermBuildPlan::build(0, |builder, _| {
            let SocketAddr::V4(address) = address else {
                panic!("IPv4 connect fixture");
            };
            let family = builder.atom(Atom::known("inet"))?;
            let octets = address
                .ip()
                .octets()
                .map(|byte| builder.small(i64::from(byte)))
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            let addr = builder.tuple(&octets)?;
            let port = builder.small(i64::from(address.port()))?;
            let endpoint = builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])?;
            builder.select_result(endpoint)
        })
        .unwrap();
        selected_socket_test_call(
            registry,
            vec![socket_test_plan(socket), socket_test_plan(handle), endpoint],
            bif_ps_nif_connect_3_selected_shim,
        )
    }

    fn selected_test_sendto(
        registry: &PrimSocketRegistry,
        socket: dreamvm_term::Ref,
        bytes: &[u8],
        address: SocketAddr,
        handle: dreamvm_term::Ref,
    ) -> SocketTestReply {
        let bytes = dreamvm_term::OwnedBinaryBytes::from_vec(bytes.to_vec());
        let data = PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.binary(bytes)?;
            builder.select_result(value)
        })
        .expect("sendto payload plan");
        let endpoint = PreparedTermBuildPlan::build(0, |builder, _| {
            let SocketAddr::V4(address) = address else {
                panic!("IPv4 sendto fixture");
            };
            let family = builder.atom(Atom::known("inet"))?;
            let octets = address
                .ip()
                .octets()
                .map(|byte| builder.small(i64::from(byte)))
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?;
            let addr = builder.tuple(&octets)?;
            let port = builder.small(i64::from(address.port()))?;
            let endpoint = builder.ordered_atom_map(&[
                (Atom::known("addr"), addr),
                (Atom::known("family"), family),
                (Atom::known("port"), port),
            ])?;
            builder.select_result(endpoint)
        })
        .expect("encoded sendto address plan");
        let flags = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(0)?;
            builder.select_result(value)
        })
        .expect("encoded sendto flags plan");
        // OTP's initial and continuation wrappers both use this encoded NIF route.
        selected_socket_test_call(
            registry,
            vec![
                socket_test_plan(socket),
                data,
                endpoint,
                flags,
                socket_test_plan(handle),
            ],
            bif_ps_nif_sendto_5_selected_shim,
        )
    }

    fn selected_bound_udp(
        registry: &PrimSocketRegistry,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> dreamvm_term::Ref {
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("UDP socket");
        udp.set_nonblocking(true).expect("nonblocking UDP");
        let udp = UdpSocket::from_std(udp).expect("Tokio UDP");
        let (reference, key) = selected_test_ref(registry);
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference.clone(), Arc::clone(inbox), false),
            SockDomain::Inet,
            SockType::Dgram,
            libc::IPPROTO_UDP,
            Some(owner.clone()),
            SockState::Udp(Arc::new(ModernDatagram::Inet(udp))),
        ));
        slot.bound.store(true, Ordering::Release);
        registry.insert(key, slot);
        reference
    }

    fn selected_arm_sendto(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
        handle: &dreamvm_term::Ref,
        owner: Pid,
    ) {
        let slot = registry
            .get(&selected_test_key(socket))
            .expect("live UDP slot");
        let registration = match admit_operation_ref(
            &slot.write_queue,
            &slot.pending_send,
            selected_test_key(handle),
            handle.clone(),
            owner,
            #[cfg(feature = "socket-exit-associations")]
            slot.exit_associations.get(),
        ) {
            QueueAdmission::Active(registration) => registration,
            _ => panic!("first sendto request must be active"),
        };
        arm_queued_sendto_ready_ref(&slot, registration);
    }

    fn selected_udp_local_addr(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
    ) -> SocketAddr {
        let slot = registry
            .get(&selected_test_key(socket))
            .expect("live UDP slot");
        let state = slot.state.lock().expect("UDP state");
        let SockState::Udp(udp) = &*state else {
            panic!("bound UDP fixture");
        };
        match udp.local_endpoint() {
            Some(SocketEndpoint::Inet(address)) => address,
            _ => panic!("bound IPv4 UDP fixture"),
        }
    }

    fn selected_accepted(reply: SocketTestReply) -> dreamvm_term::Ref {
        match reply {
            SocketTestReply::Ref(reference) => reference,
            other => panic!("expected selected accepted socket, got {other:?}"),
        }
    }

    fn selected_connected_stream(
        registry: &Arc<PrimSocketRegistry>,
        inbox: &Arc<NativeMessageInbox>,
        owner: &Pid,
    ) -> (dreamvm_term::Ref, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let peer = std::net::TcpStream::connect(listener.local_addr().unwrap()).expect("peer");
        let accepted = listener.accept().expect("accept").0;
        accepted.set_nonblocking(true).expect("nonblocking stream");
        socket2::SockRef::from(&accepted)
            .set_send_buffer_size(4 * 1024)
            .expect("small send buffer");
        let stream = TcpStream::from_std(accepted).expect("Tokio stream");
        let (reference, key) = selected_test_ref(registry);
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference.clone(), Arc::clone(inbox), false),
            SockDomain::Inet,
            SockType::Stream,
            libc::IPPROTO_TCP,
            Some(owner.clone()),
            make_stream_state(stream),
        ));
        registry.insert(key, slot);
        (reference, peer)
    }

    fn test_pid(registry: &PrimSocketRegistry, id: u32) -> Pid {
        registry
            .identity_domain
            .mint_pid(id, 0)
            .expect("valid test pid")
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

    #[test]
    fn ref_key_roundtrips_through_mint() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (reference, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_socket_select_ref_key(&reference, &registry),
            Ok(key)
        );
    }

    #[test]
    fn contextless_open_fails_before_host_or_registry_allocation() {
        clear_current_prim_socket_registry();
        let uninstalled = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let before_attempts = HOST_SOCKET_OPEN_ATTEMPTS.with(std::cell::Cell::get);

        let protocol = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(i64::from(libc::IPPROTO_TCP))?;
            builder.select_result(value)
        })
        .expect("TCP protocol plan");
        let options = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.ordered_atom_map(&[])?;
            builder.select_result(value)
        })
        .expect("empty options plan");
        assert_eq!(
            selected_socket_test_call(
                &uninstalled,
                vec![
                    socket_test_atom("inet"),
                    socket_test_atom("stream"),
                    protocol,
                    options
                ],
                bif_ps_nif_open_4_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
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
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let handle = registry
            .identity_domain
            .mint_ref([71, 0, 0])
            .expect("valid test ref");
        assert!(registry.get(&selected_test_key(&handle)).is_none());
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![socket_test_plan(handle.clone())],
                bif_ps_nif_info_1_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
        assert_eq!(
            selected_test_close(&registry, handle),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![socket_test_atom("true")],
                bif_ps_use_registry_1_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::SystemLimit)
        );
    }

    #[test]
    fn exact_visible_external_ref_is_not_a_local_socket_handle() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (local, key) = selected_test_ref(&registry);
        let external = dreamvm_term::Ref::external(local.to_erly());

        assert_eq!(
            external.to_erly(),
            local.to_erly(),
            "the BEAM-visible reference is exact"
        );
        assert_eq!(selected_socket_select_ref_key(&local, &registry), Ok(key));
        assert!(matches!(
            selected_socket_select_ref_key(&external, &registry),
            Err(ExceptionSpec::Badarg)
        ));
    }

    #[test]
    fn ref_key_keeps_the_counter_high_word() {
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&registry));
        let term_for = |counter| {
            let words = dreamvm_term::ref_counter_words(counter);
            registry
                .identity_domain
                .mint_ref(words)
                .expect("valid socket ref")
        };

        let low = term_for(0);
        let high = term_for(1_u64 << 32);
        assert_ne!(
            selected_socket_select_ref_key(&low, &registry),
            selected_socket_select_ref_key(&high, &registry)
        );
        assert_eq!(
            selected_socket_select_ref_key(&high, &registry),
            Ok([0, 0, 1])
        );
        clear_current_prim_socket_registry();
    }

    #[cfg(feature = "socket-exit-associations")]
    mod exit_association_tests {
        include!("socket_exit_associations_tests.rs");
    }

    #[cfg(feature = "socket-exit-associations")]
    #[test]
    fn indexed_exit_retires_noncontroller_and_promotes_exact_fifo_successor() {
        for bind_liveness in [false, true] {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _enter = runtime.enter();
            let registry = Arc::new(PrimSocketRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ));
            if bind_liveness {
                registry.bind_process_liveness(Arc::new(|_| true));
            }
            let inbox = Arc::new(NativeMessageInbox::new());
            native_message_inbox::set_current_inbox(Arc::clone(&inbox));
            let controller = test_pid(&registry, 51);
            let requestor = test_pid(&registry, 52);
            let survivor = test_pid(&registry, 53);
            let socket = selected_bound_udp(&registry, &inbox, &controller);
            let key = selected_test_key(&socket);
            let slot = registry.get(&key).unwrap();
            // With no VM liveness callback, model an unindexed original
            // requestor. The complete scan must still retire it safely.
            let source = bind_liveness.then(|| slot.exit_associations.get().unwrap());
            let (first_handle, first_key) = selected_test_ref(&registry);
            let first = match admit_operation_ref(
                &slot.write_queue,
                &slot.pending_send,
                first_key,
                first_handle,
                requestor.clone(),
                source,
            ) {
                QueueAdmission::Active(registration) => registration,
                _ => panic!("first writer must be current"),
            };
            let (next_handle, next_key) = selected_test_ref(&registry);
            let next = match admit_operation_ref(
                &slot.write_queue,
                &slot.pending_send,
                next_key,
                next_handle,
                survivor.clone(),
                source,
            ) {
                QueueAdmission::Waiting(registration) => registration,
                _ => panic!("second writer must wait"),
            };
            queue_select_notification(&next, socket, SelectNotification::Select);
            assert!(inbox.drain().is_empty());
            assert_eq!(registry.close_owned_by(&requestor), 0);
            assert!(registry.get(&key).is_some());
            assert_eq!(slot.write_queue.lock().unwrap().current, Some(next_key));
            assert!(!slot.pending_send.lock().unwrap().contains_key(&first_key));
            let messages = inbox.drain();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].to, survivor);
            if bind_liveness {
                // Cancellation does not pretend all readiness/recipe Arcs
                // have disappeared. A held original Arc retains a stale key.
                assert_eq!(
                    registry.exit_associations.try_keys(&requestor).unwrap(),
                    vec![key]
                );
            }
            drop(first);
            assert!(
                registry
                    .exit_associations
                    .try_keys(&requestor)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(registry.close_owned_by(&controller), 1);
            assert!(
                registry
                    .exit_associations
                    .try_keys(&controller)
                    .unwrap()
                    .is_empty()
            );
            assert!(registry.get(&key).is_none());
            drop(next);
            assert!(
                registry
                    .exit_associations
                    .try_keys(&survivor)
                    .unwrap()
                    .is_empty()
            );
            native_message_inbox::clear_current_inbox();
        }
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
        let (handle1, key1) = selected_test_ref(&registry);
        let (handle2, key2) = selected_test_ref(&registry);
        let (socket, _) = selected_test_ref(&registry);
        let queue = Mutex::new(OperationQueue::default());
        let pending = Mutex::new(HashMap::new());

        assert!(matches!(
            admit_operation_ref(
                &queue,
                &pending,
                key1,
                handle1,
                owner1.clone(),
                #[cfg(feature = "socket-exit-associations")]
                None,
            ),
            QueueAdmission::Active(_)
        ));
        let second = match admit_operation_ref(
            &queue,
            &pending,
            key2,
            handle2,
            owner2.clone(),
            #[cfg(feature = "socket-exit-associations")]
            None,
        ) {
            QueueAdmission::Waiting(registration) => registration,
            _ => panic!("second requestor must join the FIFO"),
        };
        queue_select_notification(&second, socket, SelectNotification::Select);
        assert!(
            inbox.drain().is_empty(),
            "queued readiness escaped before head promotion"
        );

        complete_operation(&queue, &pending, Some(&owner1));
        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner2);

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

    /// The selected receive terminal mirrors `socket.erl` `recv_error/2`: the bare
    /// `{error, Reason}` when nothing arrived, and the partial-data shape
    /// `{error, {Reason, Data}}` when bytes preceded the terminal condition.
    #[test]
    fn recv_terminal_shapes_match_socket_erl() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        assert_eq!(
            selected_socket_test_call(&registry, Vec::new(), |call, args| selected_recv_error(
                call,
                args,
                "econnreset",
                Vec::new()
            )),
            SocketTestReply::Error("econnreset".into(), None)
        );
        assert_eq!(
            selected_socket_test_call(&registry, Vec::new(), |call, args| selected_recv_error(
                call,
                args,
                "closed",
                Vec::new()
            )),
            SocketTestReply::Error("closed".into(), None)
        );
        assert_eq!(
            selected_socket_test_call(&registry, Vec::new(), |call, args| selected_recv_error(
                call,
                args,
                "closed",
                b"ab".to_vec()
            )),
            SocketTestReply::Error("closed".into(), Some(b"ab".to_vec()))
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "connect", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "connect", handle),
            SocketTestReply::Atom("not_found".into())
        );
        assert!(matches!(
            &*registry
                .get(&selected_test_key(&socket))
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

        let _ = selected_test_close(&registry, socket);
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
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
            selected_test_cancel_operation(&registry, socket.clone(), "connect", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued connect select survived cancellation"
        );
        assert!(matches!(
            &*registry
                .get(&selected_test_key(&socket))
                .expect("socket slot")
                .state
                .lock()
                .expect("socket state"),
            SockState::Raw(_)
        ));

        let _ = selected_test_close(&registry, socket);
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let socket = selected_test_open(&registry, false);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle.clone(),
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &socket, &handle);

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
        let socket = selected_test_open(&registry, false);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_connect(
                &registry,
                socket.clone(),
                handle,
                listener.local_addr().expect("listener address")
            ),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&socket)).is_none());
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, listener.clone(), "accept", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, listener.clone(), "accept", handle),
            SocketTestReply::Atom("not_found".into())
        );

        let _peer = std::net::TcpStream::connect(address).expect("connect peer");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left an accept readiness notification"
        );
        let accepted = selected_accepted(selected_test_accept(&registry, listener.clone(), None));

        assert_eq!(
            registry.get(&selected_test_key(&accepted)).unwrap().owner(),
            Some(owner.clone())
        );
        let foreign_vm = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&foreign_vm));
        assert!(selected_socket_select_ref_key(&accepted, &foreign_vm).is_err());
        clear_current_prim_socket_registry();
        assert_eq!(
            registry.close_owned_by(&owner),
            2,
            "captured registry cleans up both listener and accepted descriptor after context clear"
        );
        assert!(registry.get(&selected_test_key(&accepted)).is_none());
        assert!(registry.get(&selected_test_key(&listener)).is_none());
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&listener))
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
            selected_test_cancel_operation(&registry, listener.clone(), "accept", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued accept select survived cancellation"
        );
        let accepted = selected_accepted(selected_test_accept(&registry, listener.clone(), None));

        let _ = selected_test_close(&registry, accepted);
        let _ = selected_test_close(&registry, listener);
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let (listener, _address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, listener.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &listener, &handle);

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

        let (listener, _address) = selected_listening_socket(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_accept(&registry, listener.clone(), Some(handle)),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&listener)).is_none());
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
    fn sendto_initial_and_continuation_leaf_preserve_payload_and_source() {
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let receiver = selected_bound_udp(&registry, &inbox, &owner);
        let sender = selected_bound_udp(&registry, &inbox, &owner);
        let destination = selected_udp_local_addr(&registry, &receiver);
        let receiver_udp = {
            let slot = registry
                .get(&selected_test_key(&receiver))
                .expect("receiver slot");
            let state = slot.state.lock().expect("receiver state");
            match &*state {
                SockState::Udp(udp) => match udp.as_ref() {
                    ModernDatagram::Inet(_) => Arc::clone(udp),
                    ModernDatagram::Unix(_) => panic!("expected an inet UDP receiver"),
                },
                _ => panic!("expected UDP receiver"),
            }
        };
        let (first_handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_sendto(
                &registry,
                sender.clone(),
                b"first",
                destination,
                first_handle
            ),
            SocketTestReply::Atom("ok".into())
        );
        let mut first = [0u8; 16];
        let (first_len, first_source) = runtime
            .block_on(test_udp_recv_from(&receiver_udp, &mut first))
            .expect("receive initial sendto");
        assert_eq!(&first[..first_len], b"first");
        assert_eq!(first_source, selected_udp_local_addr(&registry, &sender));

        let (continuation_handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_sendto(
                &registry,
                sender.clone(),
                b"continued",
                destination,
                continuation_handle
            ),
            SocketTestReply::Atom("ok".into())
        );
        let mut continued = [0u8; 16];
        let (continued_len, continued_source) = runtime
            .block_on(test_udp_recv_from(&receiver_udp, &mut continued))
            .expect("receive continued sendto");
        assert_eq!(&continued[..continued_len], b"continued");
        assert_eq!(continued_source, first_source);

        assert_eq!(
            selected_test_close(&registry, sender),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_close(&registry, receiver),
            SocketTestReply::Atom("ok".into())
        );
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &socket, &handle, owner);
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendto", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendto", handle),
            SocketTestReply::Atom("not_found".into())
        );

        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a late sendto notification"
        );

        let _ = selected_test_close(&registry, socket);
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &socket, &handle, owner);
        let registration = registry
            .get(&selected_test_key(&socket))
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
            selected_test_cancel_operation(&registry, socket.clone(), "sendto", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued sendto select survived cancellation"
        );

        let _ = selected_test_close(&registry, socket);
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

        let closed = selected_bound_udp(&registry, &inbox, &owner);
        let (close_handle, _) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &closed, &close_handle, owner.clone());
        assert_eq!(
            selected_test_close(&registry, closed.clone()),
            SocketTestReply::Atom("ok".into())
        );
        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &closed, &close_handle);

        let cleaned = selected_bound_udp(&registry, &inbox, &owner);
        let (cleanup_handle, _) = selected_test_ref(&registry);
        selected_arm_sendto(&registry, &cleaned, &cleanup_handle, owner.clone());
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&cleaned)).is_none());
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
    fn datagram_recv_cancel_stops_armed_readiness_without_consuming_datagram() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 41);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("not_found".into())
        );

        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender
            .send_to(b"data", selected_udp_local_addr(&registry, &socket))
            .expect("send datagram");
        runtime.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(20)).await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a select notification"
        );

        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"data".to_vec()),
            "canceled readiness consumed the next datagram"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn datagram_recv_cancel_removes_select_already_queued_in_native_ingress() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 42);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
            .expect("slot")
            .pending_recv
            .lock()
            .expect("pending")
            .get(&key)
            .cloned()
            .expect("registration");
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("sender");
        sender
            .send_to(b"ping", selected_udp_local_addr(&registry, &socket))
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
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued select survived cancellation"
        );
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"ping".to_vec()),
            "readiness notification consumed the datagram"
        );

        let _ = selected_test_close(&registry, socket);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn closing_socket_aborts_pending_datagram_recv_and_stops_readiness() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let inbox = Arc::new(NativeMessageInbox::new());
        let owner = test_pid(&registry, 43);
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        async_bif::set_current_pid(owner.clone());

        let socket = selected_bound_udp(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &socket, &handle);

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

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("not_found".into())
        );

        peer.write_all(b"data").expect("send stream data");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a receive readiness notification"
        );
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"data".to_vec())
        );

        let _ = selected_test_close(&registry, socket);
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

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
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
            selected_test_cancel(&registry, socket.clone(), handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued receive select survived cancellation"
        );
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), None),
            SocketTestReply::Data(b"data".to_vec())
        );

        let _ = selected_test_close(&registry, socket);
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

        let (socket, _peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle.clone())),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        let (payload, token, priority, _) = messages[0].message.clone().into_parts();
        assert!(matches!(token, StagedToken::Preserve));
        assert!(!priority);
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("socket abort must retain its destination recipe")
        };
        assert!(
            matches!(recipe.as_ref(), OwnedMessageBuildRecipe::SocketSelect {
            socket: actual_socket,
            event: SocketSelectEvent::Abort { handle: actual_handle, reason },
        } if actual_socket == &socket && actual_handle == &handle && reason.as_str() == "closed")
        );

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

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_recv(&registry, socket.clone(), Some(handle)),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&socket)).is_none());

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
        let (handle, _) = selected_test_ref(&registry);
        let registration = new_select_registration_ref(
            handle,
            owner,
            true,
            #[cfg(feature = "socket-exit-associations")]
            None,
        );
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

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "send", handle.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "send", handle),
            SocketTestReply::Atom("not_found".into())
        );

        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(
            inbox.drain().is_empty(),
            "cancel left a send readiness notification"
        );

        let _ = selected_test_close(&registry, socket);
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

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, key) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("select".into())
        );
        let registration = registry
            .get(&selected_test_key(&socket))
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
            selected_test_cancel_operation(&registry, socket.clone(), "send", handle),
            SocketTestReply::Atom("select_sent".into())
        );
        assert!(
            inbox.drain().is_empty(),
            "queued send select survived cancellation"
        );

        let _ = selected_test_close(&registry, socket);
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

        let (socket, _peer) = selected_connected_stream(&registry, &inbox, &owner);
        selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle.clone()),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );

        let messages = inbox.drain();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to, owner);

        selected_test_abort_message(&messages[0], &socket, &handle);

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

        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (handle, _) = selected_test_ref(&registry);
        assert_eq!(
            selected_test_send(&registry, socket.clone(), handle),
            SocketTestReply::Atom("select".into())
        );
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&socket)).is_none());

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

    fn selected_install_sendfile_for_test(
        registry: &PrimSocketRegistry,
        socket: &dreamvm_term::Ref,
        owner: &Pid,
    ) -> (Arc<Slot>, dreamvm_term::Ref, std::sync::Weak<OwnedFd>) {
        let slot = registry.get(&selected_test_key(socket)).expect("slot");
        let (handle, key) = selected_test_ref(registry);
        let registration = match admit_writer_ref(&slot, key, handle.clone(), owner.clone()) {
            QueueAdmission::Active(registration) => registration,
            _ => panic!("fixture writer must be admitted"),
        };
        let file = Arc::new(std::fs::File::open("/dev/null").expect("file").into());
        let weak = Arc::downgrade(&file);
        *slot.active_sendfile.lock().expect("active sendfile") = Some(ActiveSendfile {
            file_fd: file,
            owner: Some(owner.clone()),
            key,
            registration: Arc::clone(&registration),
        });
        arm_queued_sendto_ready_ref(&slot, registration);
        (slot, handle, weak)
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
        let (socket, mut peer) = selected_connected_stream(&registry, &inbox, &owner);
        let queued_bytes = selected_fill_stream_send_buffer(&registry, &socket);
        let (slot, handle, file) = selected_install_sendfile_for_test(&registry, &socket, &owner);
        assert_eq!(
            selected_test_cancel_operation(&registry, socket.clone(), "sendfile", handle),
            SocketTestReply::Atom("ok".into())
        );
        assert!(
            slot.active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(
            file.upgrade().is_none(),
            "cancel must retire the actual source duplicate"
        );
        let mut drained = vec![0; queued_bytes];
        peer.read_exact(&mut drained).expect("drain queued bytes");
        runtime.block_on(async { tokio::task::yield_now().await });
        assert!(inbox.drain().is_empty());
        let _ = selected_test_close(&registry, socket);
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
        let (closed_socket, _closed_peer) = selected_connected_stream(&registry, &inbox, &owner);
        let _ = selected_fill_stream_send_buffer(&registry, &closed_socket);
        let (closed_slot, close_handle, closed_file) =
            selected_install_sendfile_for_test(&registry, &closed_socket, &owner);
        assert_eq!(
            selected_test_close(&registry, closed_socket.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert!(
            closed_slot
                .active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(
            closed_file.upgrade().is_none(),
            "close must retire the actual duplicate"
        );
        let close_messages = inbox.drain();
        assert_eq!(close_messages.len(), 1);
        selected_test_abort_message(&close_messages[0], &closed_socket, &close_handle);
        let (owned_socket, _owned_peer) = selected_connected_stream(&registry, &inbox, &owner);
        let _ = selected_fill_stream_send_buffer(&registry, &owned_socket);
        let (owned_slot, _owner_handle, owned_file) =
            selected_install_sendfile_for_test(&registry, &owned_socket, &owner);
        assert_eq!(registry.close_owned_by(&owner), 1);
        assert!(registry.get(&selected_test_key(&owned_socket)).is_none());
        assert!(
            owned_slot
                .active_sendfile
                .lock()
                .expect("active sendfile")
                .is_none()
        );
        assert!(
            owned_file.upgrade().is_none(),
            "owner exit must retire the actual duplicate"
        );
        assert!(inbox.drain().is_empty());
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }

    #[test]
    fn close_retains_info_identity_after_owner_exit_without_retaining_live_slot() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let registry = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&registry));
        let inbox = Arc::new(NativeMessageInbox::new());
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));
        let owner = test_pid(&registry, 71);
        async_bif::set_current_pid(owner.clone());
        let socket = selected_test_open(&registry, false);
        let key = selected_test_key(&socket);
        let live_slot = Arc::downgrade(&registry.get(&key).expect("live socket slot"));
        let info = |socket| {
            selected_socket_test_call(
                &registry,
                vec![socket_test_plan(socket)],
                bif_ps_nif_info_1_selected_shim,
            )
        };
        assert_eq!(
            info(socket.clone()),
            SocketTestReply::Info {
                pairs: 11,
                owner_undefined: false
            }
        );
        assert_eq!(
            selected_test_close(&registry, socket.clone()),
            SocketTestReply::Atom("ok".into())
        );
        assert_eq!(
            info(socket.clone()),
            SocketTestReply::Info {
                pairs: 11,
                owner_undefined: true
            },
            "info/1 on a just-closed handle returns the closed-state map"
        );
        assert!(registry.closed_info(&key).is_some());
        assert!(registry.get(&key).is_none());
        assert!(
            live_slot.upgrade().is_none(),
            "closed identity does not retain the live socket"
        );
        registry.close_owned_by(&owner);
        assert!(registry.closed_info(&key).is_some());
        assert!(registry.get(&key).is_none());
        assert!(live_slot.upgrade().is_none());
        assert_eq!(
            info(socket),
            SocketTestReply::Info {
                pairs: 11,
                owner_undefined: true
            },
            "owner exit preserves the closed handle's scalar identity"
        );
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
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
    fn ip_tos_codec_preserves_windows_atom_boundary() {
        let registry = PrimSocketRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let numeric = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(184)?;
            builder.select_result(value)
        })
        .expect("numeric TOS plan");
        let structured = PreparedTermBuildPlan::build(0, |builder, _| {
            let precedence = builder.atom(Atom::known("priority"))?;
            let tos = builder.atom(Atom::known("throughput"))?;
            let value = builder.ordered_atom_map(&[
                (Atom::known("precedence"), precedence),
                (Atom::known("tos"), tos),
            ])?;
            builder.select_result(value)
        })
        .expect("structured TOS plan");
        // prim_socket_nif.c shifts priority (the CS1 value 8) by five,
        // then masks it to zero; throughput contributes the native value 8.
        for (plan, expected) in [
            (numeric, Some(184)),
            (structured, Some(8)),
            (
                socket_test_atom("ef"),
                if cfg!(windows) { None } else { Some(184) },
            ),
        ] {
            assert_eq!(
                selected_socket_test_call(&registry, vec![plan], |call, args| {
                    assert_eq!(
                        args.with_term_ref(0, |value| selected_named_int_payload(
                            value,
                            ("ip", "tos")
                        ))
                        .unwrap()
                        .unwrap(),
                        expected
                    );
                    call.return_atom(args, Atom::known("ok"))
                        .expect("TOS test terminal")
                }),
                SocketTestReply::Atom("ok".into())
            );
        }
    }

    #[test]
    fn modern_socket_options_stay_in_their_vm_registry() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let _enter = runtime.enter();
        let first = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        let second = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&first));
        let integer = |number| {
            PreparedTermBuildPlan::build(0, move |builder, _| {
                let value = builder.small(number)?;
                builder.select_result(value)
            })
            .expect("integer option plan")
        };
        let options = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.ordered_atom_map(&[])?;
            builder.select_result(value)
        })
        .expect("open options plan");
        let socket = selected_accepted(selected_socket_test_call(
            &first,
            vec![
                socket_test_atom("inet6"),
                socket_test_atom("dgram"),
                integer(i64::from(libc::IPPROTO_UDP)),
                options,
            ],
            bif_ps_nif_open_4_selected_shim,
        ));
        let level = || integer(i64::from(libc::IPPROTO_IPV6));
        let option = || integer(i64::from(libc::IPV6_V6ONLY));
        assert_eq!(
            selected_socket_test_call(
                &first,
                vec![
                    socket_test_plan(socket.clone()),
                    level(),
                    option(),
                    socket_test_atom("true"),
                    integer(0)
                ],
                bif_ps_nif_setopt_5_selected_shim
            ),
            SocketTestReply::Atom("ok".into())
        );

        set_current_prim_socket_registry(second);
        assert_eq!(
            selected_socket_test_call(
                &first,
                vec![socket_test_plan(socket.clone()), level(), option()],
                bif_ps_nif_getopt_3_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::Badarg)
        );
        set_current_prim_socket_registry(Arc::clone(&first));
        assert_eq!(
            selected_socket_test_call(
                &first,
                vec![socket_test_plan(socket.clone()), level(), option()],
                bif_ps_nif_getopt_3_selected_shim
            ),
            SocketTestReply::Boolean(true)
        );

        assert_eq!(
            selected_test_close(&first, socket),
            SocketTestReply::Atom("ok".into())
        );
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
        set_current_prim_socket_registry(Arc::clone(&registry));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox));

        let socket = selected_test_open(&registry, false);
        assert!(inbox.is_empty(), "disabled open is not registered");
        let option = || {
            PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(1010)?;
                builder.select_result(value)
            })
            .expect("registry option plan")
        };
        let native = || {
            PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(0)?;
                builder.select_result(value)
            })
            .expect("native flag plan")
        };
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket.clone()),
                    socket_test_atom("otp"),
                    option()
                ],
                bif_ps_nif_getopt_3_selected_shim
            ),
            SocketTestReply::Boolean(false)
        );

        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket.clone()),
                    socket_test_atom("otp"),
                    option(),
                    socket_test_atom("true"),
                    native()
                ],
                bif_ps_nif_setopt_5_selected_shim
            ),
            SocketTestReply::Atom("ok".to_owned())
        );
        assert_eq!(inbox.len(), 1, "activation emits one add");
        assert_eq!(
            selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket.clone()),
                    socket_test_atom("otp"),
                    option(),
                    socket_test_atom("true"),
                    native()
                ],
                bif_ps_nif_setopt_5_selected_shim
            ),
            SocketTestReply::Atom("ok".to_owned())
        );
        assert_eq!(inbox.len(), 1, "repeat activation emits no duplicate");

        assert_eq!(
            selected_test_close(&registry, socket),
            SocketTestReply::Atom("ok".to_owned())
        );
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
                .find(|(candidate, _)| *candidate == *level)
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
                .find(|(candidate, _)| *candidate == *level)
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
        let socket_a = selected_test_open(&vm_a, true);
        assert!(
            selected_socket_select_ref_key(&socket_a, &vm_a).is_ok()
                && vm_a.get(&selected_test_key(&socket_a)).is_some()
        );
        assert_eq!(inbox_a.len(), 1, "VM A queued its registry add locally");
        assert_eq!(inbox_b.len(), 0);
        assert_eq!(vm_a.global_counters().num_sockets, 1);
        assert_eq!(vm_b.global_counters().num_sockets, 0);

        set_current_prim_socket_registry(Arc::clone(&vm_b));
        native_message_inbox::set_current_inbox(Arc::clone(&inbox_b));
        async_bif::set_current_pid(owner_b.clone());
        assert!(selected_socket_select_ref_key(&socket_a, &vm_b).is_err());
        let foreign = dreamvm_term::Ref::external(socket_a.to_erly());
        assert_eq!(
            selected_socket_test_call(
                &vm_b,
                vec![socket_test_plan(foreign.clone())],
                bif_ps_nif_sockname_1_selected_shim
            ),
            SocketTestReply::Exception(ExceptionSpec::Badarg)
        );
        let (cancel_handle, _) = selected_test_ref(&vm_b);
        assert_eq!(
            selected_test_cancel(&vm_b, foreign, cancel_handle),
            SocketTestReply::Exception(ExceptionSpec::Badarg)
        );
        let socket_b = selected_test_open(&vm_b, true);
        assert_eq!(inbox_a.len(), 1);
        assert_eq!(inbox_b.len(), 1, "VM B queued its registry add locally");
        assert_eq!(vm_a.global_counters().num_sockets, 1);
        assert_eq!(vm_b.global_counters().num_sockets, 1);
        assert_ne!(
            selected_test_key(&socket_a),
            selected_test_key(&socket_b),
            "socket references use the process-wide canonical counter"
        );

        set_current_prim_socket_registry(Arc::clone(&vm_a));
        assert!(vm_a.get(&selected_test_key(&socket_a)).is_some());
        assert!(selected_socket_select_ref_key(&socket_b, &vm_a).is_err());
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
        assert!(selected_socket_select_ref_key(&socket_a, &vm_b).is_err());
        assert!(vm_b.get(&selected_test_key(&socket_b)).is_some());

        clear_current_prim_socket_registry();
        drop(vm_a);
        let recreated_a = Arc::new(PrimSocketRegistry::new(
            dreamvm_term::VmIdentityDomain::new(),
        ));
        set_current_prim_socket_registry(Arc::clone(&recreated_a));
        assert!(selected_socket_select_ref_key(&socket_a, &recreated_a).is_err());
        assert!(selected_socket_select_ref_key(&socket_b, &recreated_a).is_err());

        assert_eq!(vm_b.close_owned_by(&owner_a), 0);
        assert_eq!(vm_b.close_owned_by(&owner_b), 1);
        assert_eq!(inbox_b.len(), 2);
        async_bif::clear_current_pid();
        native_message_inbox::clear_current_inbox();
        clear_current_prim_socket_registry();
    }
}
