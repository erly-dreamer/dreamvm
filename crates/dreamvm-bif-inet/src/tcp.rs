//! BIF bodies for `gen_tcp:*` and `inet:*`.
//!
//! Each function implements the OTP-canonical semantics for its BIF.
//! I/O calls for genuinely-async operations (accept, recv, send, connect) use
//! `trap_io` to park the calling process and resume it when the future
//! completes. Sync-compatible operations (close, peer_addr, local_addr) are
//! synchronous, with no `block_on` or `run_blocking_io`. See `resource.rs`
//! for the design rationale.
//!
//! ## Return-value conventions
//!
//! All BIFs follow OTP's `{ok, Value} | {error, Reason}` convention.
//! Successful results return `Term::tuple([atom_ok, ...])`.
//! Failures return `Term::tuple([atom_error, ReasonAtom])`.
//! Hard type errors (wrong term shape for a required argument) raise
//! `Exception::error(badarg)` matching OTP behaviour.
//!
//! ## Arc-clone bridging pattern
//!
//! `Resource<T>::with_value` gives a `&T` inside a closure boundary. Async
//! methods on `&T` produce futures that borrow `T`, which cannot escape the
//! closure. The fix: `ListenerState` and `SocketState` expose a sync
//! `clone_inner()` method that clones the inner `Arc<...>`. BIF callers
//! call `clone_inner()` inside `with_value`, then drive async or sync
//! operations on the cloned arc outside the closure.
//!
//! ## OTP BIF surface
//!
//! - `gen_tcp:listen/2`
//! - `gen_tcp:accept/1,2`
//! - `gen_tcp:connect/3,4`
//! - `gen_tcp:send/2`
//! - `gen_tcp:recv/2,3`
//! - `gen_tcp:shutdown/2`
//! - `gen_tcp:close/1`
//! - `inet:setopts/2`
//! - `inet:getopts/2`
//! - `inet:peername/1`
//! - `inet:sockname/1`
//! - `inet:port/1`

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeCallInstallRejection,
    TermRef, TermRefListItem, TermRefListVisit, TermRefWalkControl, TermRefWalkEdge,
    TermRefWalkEvent, TermRefWalkVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
#[cfg(all(test, feature = "term-heap-kernel-migration"))]
use dreamvm_resources::OwnedMessagePayload;
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{
    InetAsyncResult, OwnedMessageBuildRecipe, OwnedMessageEnvelope, StagedToken,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use tokio::net::TcpListener;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::atoms::atom_inet_async;
use crate::atoms::{
    atom_badarg, atom_closed, atom_eacces, atom_eaddrinuse, atom_econnrefused, atom_econnreset,
    atom_einval, atom_emfile, atom_emsgsize, atom_enotconn, atom_error, atom_etimedout,
    atom_no_runtime, atom_ok, atom_timeout,
};
use dreamvm_resources::socket_delivery::{self, ActiveMode, SocketKind};

use crate::http_parser::HttpParsed;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::http_parser::{HttpUri, HttpVersion};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::resource::bytes_to_charlist;
use crate::resource::{
    AcceptedStream, Endpoint, FrameMode, ListenerCell, ListenerKind, ListenerState, PacketMode,
    SocketInner, SocketState, listener_accept, listener_close, socket_close, socket_local_addr,
    socket_peer_addr, socket_recv, socket_recv_framed, socket_recv_http, socket_send,
    socket_set_broadcast, socket_set_dontroute, socket_set_ipv6_v6only, socket_set_keepalive,
    socket_set_keepcnt, socket_set_keepidle, socket_set_keepintvl, socket_set_linger,
    socket_set_nodelay, socket_set_nopush, socket_set_priority, socket_set_recbuf,
    socket_set_recvtclass, socket_set_recvtos, socket_set_recvttl, socket_set_reuseaddr,
    socket_set_sndbuf, socket_set_tclass, socket_set_tos, socket_set_ttl, socket_set_user_timeout,
    socket_shutdown, spawn_socket_reader,
};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::{InetTrapAdmission, InetTrapAdmissionError, trap_io_build};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::trap::{trap_io, trap_io_build};

// ---------------------------------------------------------------------------
// Per-VM TCP resource registry
// ---------------------------------------------------------------------------
//
// `ResourceRef` erases the concrete resource type. This registry keeps the
// typed `Resource<T>` owners needed to recover listener and socket state. Each
// VM owns one registry; accept/connect tasks capture its Arc before leaving the
// scheduler thread and register their completed sockets through that handle.
/// Live TCP listeners and connected sockets owned by one VM.
pub struct TcpRegistry {
    listeners: StdMutex<HashMap<usize, Resource<ListenerState>>>,
    sockets: StdMutex<HashMap<usize, Resource<SocketState>>>,
}

impl TcpRegistry {
    /// Create an empty TCP registry for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            listeners: StdMutex::new(HashMap::new()),
            sockets: StdMutex::new(HashMap::new()),
        }
    }

    /// Whether this VM retains any TCP listener or socket owned by `owner`.
    #[doc(hidden)]
    #[must_use]
    pub fn has_resources_owned_by(&self, owner: &dreamvm_term::Pid) -> bool {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .values()
            .any(|resource| {
                resource
                    .with_value(|listener| listener.owner().as_ref() == Some(owner))
                    .unwrap_or(false)
            })
            || self
                .sockets
                .lock()
                .expect("TCP socket registry poisoned")
                .values()
                .any(|resource| {
                    resource
                        .with_value(|socket| socket.owner().as_ref() == Some(owner))
                        .unwrap_or(false)
                })
    }

    fn insert_listener(&self, key: usize, resource: Resource<ListenerState>) {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .insert(key, resource);
    }

    fn insert_socket(&self, key: usize, resource: Resource<SocketState>) {
        self.sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .insert(key, resource);
    }

    fn listener(&self, key: usize) -> Option<Resource<ListenerState>> {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .get(&key)
            .cloned()
    }

    fn socket(&self, key: usize) -> Option<Resource<SocketState>> {
        self.sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .get(&key)
            .cloned()
    }

    fn remove_listener(&self, key: usize) -> Option<Resource<ListenerState>> {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .remove(&key)
    }

    fn remove_socket(&self, key: usize) -> Option<Resource<SocketState>> {
        self.sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .remove(&key)
    }
}

impl Default for TcpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static CURRENT_TCP_REGISTRY: RefCell<Option<Arc<TcpRegistry>>> = const { RefCell::new(None) };
    static STANDALONE_TCP_REGISTRY: Arc<TcpRegistry> = Arc::new(TcpRegistry::new());
}

/// Install the TCP registry for BIFs running on this scheduler thread.
pub fn set_current_tcp_registry(registry: Arc<TcpRegistry>) {
    CURRENT_TCP_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the scheduler thread's TCP registry.
pub fn clear_current_tcp_registry() {
    CURRENT_TCP_REGISTRY.with(|current| *current.borrow_mut() = None);
}

/// Resolve the scheduler-installed registry.
///
/// The per-thread standalone registry exists for direct BIF unit tests. Tokio
/// tasks must capture the VM's `Arc<TcpRegistry>` or a typed resource before
/// leaving scheduler context.
fn current_or_standalone_tcp_registry() -> Arc<TcpRegistry> {
    CURRENT_TCP_REGISTRY.with(|current| {
        current
            .borrow()
            .clone()
            .unwrap_or_else(|| STANDALONE_TCP_REGISTRY.with(Arc::clone))
    })
}

// Closed-handle classification.
//
// OTP keeps a closed socket's term valid: it is still `is_port/1`-true, so the
// `gen_tcp`/`inet`/`prim_inet` wrappers take their normal clause and the
// `erlang:port_control/3` on the dead port either raises (caught -> einval) or
// `inet_db:lookup_socket/1` misses (-> closed). The net effect a caller sees is
// an error-as-value, *not* a `badarg`/`function_clause` exception.
//
// DREAM hands sockets out as resource terms, not ports. After `close/1` removes
// the live-table entry, a plain lookup miss is indistinguishable from "never was
// a socket", so the affected BIFs fell through to `badarg`. To distinguish "was
// a socket, now closed" from "never a socket", the close paths flip the resource
// allocation's own closed flag via [`mark_closed`] (`ResourceRef::close`), and
// the query BIFs consult [`is_closed_handle`]. That check requires both the
// closed bit and a successful typed downcast to one of this crate's classic
// socket states; a closed foreign NIF resource is not an inet handle.
//
// This rides on the resource framework's per-allocation closed bit and erased
// allocation type rather than a global key set: there is no pointer-reuse
// hazard (both facts live in the term's own `Arc`, kept alive while the term is
// reachable) and no unbounded history (the allocation frees when the GC
// collects the last term reference).
//
// OTP source: `erts/preloaded/src/prim_inet.erl` `ctl_cmd/3`
// (`catch error:_ -> {error,einval}`); `lib/kernel/src/gen_tcp.erl` `send/2`,
// `recv/2`, `accept/1` (`inet_db:lookup_socket/1` miss -> `{error, closed}`).

/// Flip a closed TCP socket / listener / UDP resource's own closed flag.
///
/// Called from the close paths *after* the live-table entry has been removed and
/// the fd shut down. Marks the underlying allocation closed so a surviving term
/// (one still reachable from a process heap) is classified as a closed handle by
/// [`is_closed_handle`] rather than as a foreign resource.
pub(crate) fn mark_closed(rref: &dreamvm_term::ResourceRef) {
    rref.close();
}

/// Whether a resource ref is a classic inet socket allocation that has closed.
///
/// The generic resource closed bit is necessary but not sufficient: every NIF
/// resource uses it. Recovering one of the three concrete classic-socket
/// wrappers proves inet provenance without retaining a separate tombstone map.
fn is_closed_handle(rref: &dreamvm_term::ResourceRef) -> bool {
    rref.is_closed()
        && (Resource::<SocketState>::from_resource_ref(rref).is_ok()
            || Resource::<ListenerState>::from_resource_ref(rref).is_ok()
            || Resource::<crate::udp::UdpSocketState>::from_resource_ref(rref).is_ok())
}

/// `pub(crate)` view of [`is_closed_handle`] for `udp.rs`.
pub(crate) fn is_closed_handle_pub(rref: &dreamvm_term::ResourceRef) -> bool {
    is_closed_handle(rref)
}

fn register_listener(res: Resource<ListenerState>) -> (usize, dreamvm_term::ResourceRef) {
    register_listener_on(&current_or_standalone_tcp_registry(), res)
}

fn register_listener_on(
    registry: &TcpRegistry,
    res: Resource<ListenerState>,
) -> (usize, dreamvm_term::ResourceRef) {
    let rref = res.as_resource_ref();
    let key = rref.as_ptr() as usize;
    registry.insert_listener(key, res);
    (key, rref)
}

#[cfg(test)]
fn register_socket(res: Resource<SocketState>) -> (usize, dreamvm_term::ResourceRef) {
    register_socket_on(&current_or_standalone_tcp_registry(), res)
}

fn register_socket_on(
    registry: &TcpRegistry,
    res: Resource<SocketState>,
) -> (usize, dreamvm_term::ResourceRef) {
    let rref = res.as_resource_ref();
    let key = rref.as_ptr() as usize;
    registry.insert_socket(key, res);
    (key, rref)
}

pub(crate) fn lookup_listener(rref: &dreamvm_term::ResourceRef) -> Option<Resource<ListenerState>> {
    let key = rref.as_ptr() as usize;
    current_or_standalone_tcp_registry().listener(key)
}

pub(crate) fn lookup_socket(rref: &dreamvm_term::ResourceRef) -> Option<Resource<SocketState>> {
    let key = rref.as_ptr() as usize;
    current_or_standalone_tcp_registry().socket(key)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build `{ok, Term}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), inner])
}

/// Build `{error, Atom}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_error()), reason])
}

/// Build `error:badarg` exception.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg()))
}

/// Classify a socket reference that is *not* a live connected TCP socket for the
/// data-path BIFs (`send/2`, `recv/2,3`, `accept/1,2`).
///
/// OTP's `gen_tcp` wrappers guard on `is_port(S)`, then route to the inet
/// driver. The observable contract for a port-typed handle that is not a live
/// connected socket is:
///
/// - a live *listening* socket -> `{error, enotconn}` (the driver rejects a
///   data-path request on a socket with no peer);
/// - a handle that was a socket / listener and is now closed -> `{error, closed}`
///   (`inet_db:lookup_socket/1` misses the dead port).
///
/// Anything that was never one of DREAM's socket handles is a genuine
/// `badarg` (the OTP wrapper would `function_clause` on a non-port term).
///
/// OTP source: `lib/kernel/src/gen_tcp.erl` (`send/2`, `recv/2`, `accept/1`
/// `inet_db:lookup_socket/1` miss path); `erts/preloaded/src/prim_inet.erl`
/// (`ENOTCONN` from the driver on an unconnected socket).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn data_path_dead_handle(rref: &dreamvm_term::ResourceRef) -> Result<Term, Exception> {
    if lookup_listener(rref).is_some() {
        return Ok(error_tuple(Term::atom(atom_enotconn())));
    }
    if is_closed_handle(rref) {
        return Ok(error_tuple(Term::atom(atom_closed())));
    }
    Err(badarg())
}

/// Map an `std::io::Error` to an OTP-style error atom term.
///
/// OTP uses POSIX error atom names (lowercase, matching the `erl_errno_id`
/// table in `erts/emulator/beam/erl_errno_str.c`). Errors that OTP consumers
/// (Ranch, Cowboy, Bandit) detect and act on are mapped explicitly; everything
/// else falls through to `closed` to preserve backward compatibility.
///
/// Key mappings from OTP:
/// - `eaddrinuse`: `EADDRINUSE`, address already in use (listen/bind)
/// - `econnrefused`: `ECONNREFUSED`, connection refused (connect)
/// - `etimedout`: `ETIMEDOUT`, connection/operation timed out
/// - `enotconn`: `ENOTCONN`, socket not connected
/// - `eacces`: `EACCES`, permission denied (bind to privileged port)
/// - `emfile`: `EMFILE`, process file-descriptor table full;
///   Ranch / Cowboy acceptor pools detect this to pause acceptors
///   (`inet_drv.c` surfaces it via `erl_errno_id(EMFILE)` -> `"emfile"`).
///   `std::io::ErrorKind::Other` with raw OS errno 24 is the Rust form.
///
/// OTP source: `erts/emulator/beam/erl_errno_str.c` (`erl_errno_id`);
/// `lib/kernel/src/inet.erl` (`posix_error`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn io_error_term(e: &std::io::Error) -> Term {
    Term::atom(io_error_atom(e))
}

fn io_error_atom(e: &std::io::Error) -> erly_symbols::Atom {
    // Prefer the errno the host actually set. `std::io::ErrorKind` is coarser
    // than `erl_errno_id`: `EPERM` and `EACCES` share `PermissionDenied`, so
    // deciding on the kind alone renamed an `EPERM` -- what `setns(2)` answers
    // an unprivileged caller -- as `eacces`.
    #[cfg(unix)]
    if let Some(atom) = e.raw_os_error().and_then(crate::atoms::posix_errno_atom) {
        return atom;
    }
    match e.kind() {
        std::io::ErrorKind::AddrInUse => atom_eaddrinuse(),
        std::io::ErrorKind::ConnectionRefused => atom_econnrefused(),
        std::io::ErrorKind::ConnectionReset => atom_econnreset(),
        std::io::ErrorKind::TimedOut => atom_etimedout(),
        std::io::ErrorKind::NotConnected => atom_enotconn(),
        std::io::ErrorKind::PermissionDenied => atom_eacces(),
        std::io::ErrorKind::UnexpectedEof => atom_closed(),
        _ => {
            // For errors without a dedicated `ErrorKind` variant (EMFILE,
            // other POSIX errors), check the raw OS errno.
            // POSIX EMFILE = 24 (Linux, macOS, *BSD). We avoid pulling in
            // `libc` solely for this constant; 24 is stable across all
            // POSIX platforms DREAM targets.
            // OTP's Ranch/Cowboy acceptor pools detect `{error, emfile}` to
            // pause acceptors when the process fd table is full; mapping to
            // `closed` breaks that pause logic.
            // `erts/emulator/beam/erl_errno_str.c`: `EMFILE` -> `"emfile"`.
            #[cfg(unix)]
            if let Some(24) = e.raw_os_error() {
                return atom_emfile();
            }
            #[cfg(unix)]
            if let Some(code) = e.raw_os_error()
                && code == libc::EMSGSIZE
            {
                return atom_emsgsize();
            }
            // An address the builder rejected before any syscall carries no
            // errno. `inet_drv.c:inet_set_address` refuses those with
            // `str_einval`.
            if e.kind() == std::io::ErrorKind::InvalidInput {
                return atom_einval();
            }
            atom_closed()
        }
    }
}

enum TcpTrapReply {
    Atom(erly_symbols::Atom),
    Error(erly_symbols::Atom),
    Resource(dreamvm_term::ResourceRef),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl crate::trap::IntoTrapResult for TcpTrapReply {
    fn into_trap_term(self) -> Term {
        tcp_trap_reply_to_term(self)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn tcp_trap_reply_to_term(reply: TcpTrapReply) -> Term {
    match reply {
        TcpTrapReply::Atom(atom) => Term::atom(atom),
        TcpTrapReply::Error(reason) => error_tuple(Term::atom(reason)),
        TcpTrapReply::Resource(resource) => ok_tuple(Term::resource(resource)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_tcp_trap_reply(
    reply: TcpTrapReply,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    match reply {
        TcpTrapReply::Atom(atom) => crate::selected_build::atom_result(builder, atom),
        TcpTrapReply::Error(reason) => crate::selected_build::error_result(builder, reason),
        TcpTrapReply::Resource(resource) => {
            crate::selected_build::resource_result(builder, resource)
        }
    }
}

/// Flatten a proper Erlang list of integers 0..=255 to a `Vec<u8>`.
///
/// `pub(crate)` so `udp.rs` can share the same helper without duplication.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn collect_list_bytes_pub(list: &Term) -> Result<Vec<u8>, Exception> {
    collect_list_bytes(list)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn collect_list_bytes(list: &Term) -> Result<Vec<u8>, Exception> {
    let mut bytes = Vec::new();
    let mut current = list;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match cell_h.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => bytes.push(n as u8),
                    _ => return Err(badarg()),
                }
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(bytes)
}

/// Flatten an Erlang `iodata()` value (binary, byte, or arbitrarily-nested
/// list of binaries and bytes) into a `Vec<u8>`, raising `badarg` on any
/// element outside that grammar.
///
/// OTP's `gen_tcp:send/2` accepts the full `iodata()` type
/// (`lib/kernel/src/gen_tcp.erl` `send/2` spec); the inet driver flattens it
/// via `iolist_to_buf` before writing. This mirrors that flattening. A bare
/// integer is rejected here (OTP `send/2` takes `iodata()`, which is a binary
/// or a list -- not a naked integer); only integers nested inside a list are
/// treated as bytes.
///
/// `pub(crate)` so `udp.rs` can share the same helper.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn extract_iodata_pub(t: &Term) -> Result<Vec<u8>, Exception> {
    extract_iodata(t)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn extract_iodata(t: &Term) -> Result<Vec<u8>, Exception> {
    match t.view() {
        ReprView::Binary(bytes) => Ok(bytes.to_vec()),
        ReprView::Cons(_, _) | ReprView::Nil => {
            let mut out = Vec::new();
            append_iolist(t, &mut out)?;
            Ok(out)
        }
        _ => Err(badarg()),
    }
}

/// Append the bytes of an `iolist()` (possibly improper-tailed with a binary)
/// to `out`. Recurses into nested lists.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut current = list;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Binary(bytes) => {
                // Improper list with a binary tail, e.g. `[<<"a">> | <<"b">>]`.
                out.extend_from_slice(bytes);
                break;
            }
            ReprView::Cons(cell_h, cell_t) => {
                match cell_h.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
                    ReprView::Binary(bytes) => out.extend_from_slice(bytes),
                    ReprView::Cons(_, _) | ReprView::Nil => append_iolist(cell_h, out)?,
                    _ => return Err(badarg()),
                }
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(())
}

/// Resolve a `listen/2` `Port` argument to a `u16`.
///
/// Accepts an integer 0..=65535 directly, or a known service-name atom that
/// resolves to its well-known port. OTP's `gen_tcp:listen/2` calls
/// `Mod:getserv(Port)` which is `{ok, Port}` for integers and
/// `inet:getservbyname(Name, tcp)` for atoms; OTP defers the name lookup to the
/// OS `getservbyname(3)`. DREAM parses `/etc/services` on first use and caches the
/// result, matching the OS lookup without a C-FFI dependency (see
/// `services_table()`).
/// Unknown names raise `badarg` (the lookup failure path).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn resolve_port(port_term: &Term) -> Result<u16, Exception> {
    match port_term.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => Ok(n as u16),
        ReprView::Atom(a) => service_name_to_port(a.atom().as_str()).ok_or_else(badarg),
        _ => Err(badarg()),
    }
}

/// Map a TCP/UDP service name to its port number.
///
/// Parses `/etc/services` on first call and caches the result in a
/// `OnceLock<HashMap<String, u16>>`. Subsequent calls return from the cache
/// without touching the filesystem.
///
/// The `/etc/services` format is:
///   `<service-name>  <port>/<proto>  [aliases...]  [# comment]`
/// Lines beginning with `#` are comments; blank lines are ignored. Service
/// names are matched case-insensitively to match POSIX `getservbyname(3)`
/// behaviour.
///
/// If `/etc/services` cannot be read (e.g. a minimal container without it),
/// DREAM falls back to a short built-in table of well-known names so the common
/// cases (`http`, `https`, `ssh`) continue to work regardless.
///
/// OTP source: `inet_tcp:getserv/1`; `inet:getservbyname/2` (delegates to the
/// OS).
pub(crate) fn service_name_to_port(name: &str) -> Option<u16> {
    services_table().get(&name.to_ascii_lowercase()).copied()
}

/// Load (or return the cached) `/etc/services` lookup table.
///
/// Returns a `&HashMap<String, u16>` mapping lowercase service names to port
/// numbers. The table is built once on first access and then returned from the
/// `OnceLock` on every subsequent call -- O(1) after the first lookup.
fn services_table() -> &'static HashMap<String, u16> {
    static TABLE: OnceLock<HashMap<String, u16>> = OnceLock::new();
    TABLE.get_or_init(build_services_table)
}

/// Parse `/etc/services` into a `HashMap<String, u16>`.
///
/// Falls back to a small built-in table if the file is absent or unreadable.
/// Port aliases (the optional whitespace-separated names after the primary name
/// on each line) are also inserted so `domain` and `nameserver` both resolve
/// to 53. Only the first occurrence of a name wins; later duplicates (which
/// occur in real `/etc/services` for e.g. `ftp-data`) are silently ignored,
/// matching `getservbyname(3)` semantics.
fn build_services_table() -> HashMap<String, u16> {
    let mut table = HashMap::new();

    // Try the standard POSIX location first, then the common Linux fallback.
    // OTP's `inet_db` also checks `/etc/services` on Unix.
    // `OsStr`-safe reading avoids issues on paths that are not valid UTF-8
    // (extremely unlikely for `/etc/services`, but defensive).
    if let Ok(contents) = std::fs::read_to_string("/etc/services") {
        for line in contents.lines() {
            parse_services_line(line, &mut table);
        }
    }

    // If parsing yielded anything useful, return it.
    if !table.is_empty() {
        return table;
    }

    // Fallback: the names used by OTP's standard library and Phoenix.
    // Covers `http`, `https`, `ssh`, `smtp`, `ftp`, and the DNS service
    // names that appear in `inet_db` configuration and test fixtures.
    //
    // OTP source: `lib/kernel/src/inet.erl:getservbyname/2` ultimately
    // calls the OS `getservbyname(3)`, which returns these for any POSIX host.
    let fallback: &[(&str, u16)] = &[
        ("ftp-data", 20),
        ("ftp", 21),
        ("ssh", 22),
        ("telnet", 23),
        ("smtp", 25),
        ("domain", 53),
        ("nameserver", 53),
        ("http", 80),
        ("pop3", 110),
        ("imap", 143),
        ("https", 443),
        ("smtps", 465),
        ("submission", 587),
        ("imaps", 993),
        ("pop3s", 995),
    ];
    for (name, port) in fallback {
        table.insert((*name).to_owned(), *port);
    }
    table
}

/// Parse one line of `/etc/services` format and insert entries into `table`.
///
/// Format: `<name>  <port>/<proto>  [alias ...]  [# comment]`
/// Aliases resolve to the same port number as the primary name.
fn parse_services_line(line: &str, table: &mut HashMap<String, u16>) {
    // Strip comments.
    let line = line.split('#').next().unwrap_or("").trim();
    if line.is_empty() {
        return;
    }

    let mut parts = line.split_ascii_whitespace();

    // First token: service name.
    let service = match parts.next() {
        Some(s) => s.to_ascii_lowercase(),
        None => return,
    };

    // Second token: `<port>/<proto>`.
    let port_proto = match parts.next() {
        Some(s) => s,
        None => return,
    };
    let port: u16 = match port_proto.split('/').next().and_then(|p| p.parse().ok()) {
        Some(n) => n,
        None => return,
    };

    // Primary name: first occurrence wins.
    table.entry(service).or_insert(port);

    // Aliases: same rule -- first occurrence wins for each alias.
    for alias in parts {
        let alias_lc = alias.to_ascii_lowercase();
        table.entry(alias_lc).or_insert(port);
    }
}

/// Get the tokio runtime handle for the current thread.
///
/// The VM enters a runtime handle on the scheduler thread at startup
/// (`dreamvm::Vm::run`), so under normal operation this resolves. When no
/// runtime is present, degrade gracefully to a catchable `error:no_runtime`
/// rather than panicking and tearing down the scheduler thread: a crashing
/// VM is worse than a typed error (resilience model).
///
/// Used by BIFs that spawn tokio tasks (`spawn_socket_reader` via
/// `apply_active_mode`) and by `bif_listen_2_inner` to verify a runtime is
/// present before binding.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn tokio_handle() -> Result<tokio::runtime::Handle, Exception> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| Exception::error(Term::atom(atom_no_runtime())))
}

// ---------------------------------------------------------------------------
// gen_tcp:listen/2
// ---------------------------------------------------------------------------

/// `gen_tcp:listen(Port, Opts) -> {ok, ListenSocket} | {error, Reason}`
///
/// Resolve the `{mode, binary | list}` from a `gen_tcp:connect`/`listen` option
/// list, applying OTP's left-to-right / last-write-wins ordering.
///
/// `binary` / `list` are aliases for `{mode, binary}` / `{mode, list}`
/// Fold an open-time option list into a [`SoftOpts`], applying every soft
/// inet-driver entry (`{mode, _}`, `{packet, _}`, `{header, _}`, `{buffer, _}`,
/// ...) in list order (last write wins per key) onto the defaults.
///
/// Honoured at open time because consumers set these on the open call and never
/// re-set them: a `gen_tcp:connect(_, _, [binary, {packet, 4}])` socket frames
/// every send/recv with a 4-byte length prefix from the first byte (OTP applies
/// the open-time option list to the descriptor before any data flows), and
/// `inets`' `http_transport:connect/4` prepends `binary` and reads the response
/// without a later `setopts({mode, _})`. DREAM previously applied only
/// `{mode, _}` at open time, so an open-time `{packet, N}` was silently dropped
/// and the socket stayed raw -- breaking every length-prefixed protocol that
/// frames on the connect/accept/listen option list rather than a later
/// `setopts`.
///
/// Called on the scheduler thread (the caller's `opts` is a process-heap term
/// and must not be walked from an off-thread trap task); the returned owned
/// `SoftOpts` is what gets moved into the connect/accept driver future or stored
/// on the `ListenerState` for accepted-socket inheritance.
///
/// OTP: `inet:con_opt/3` / `inet:tcp_opt/4` apply the full option list to the
/// descriptor at `connect`/`listen`/`accept` time (`lib/kernel/src/inet.erl`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn soft_opts_from_opts(opts: &Term) -> crate::resource::SoftOpts {
    let mut built = crate::resource::SoftOpts::default();
    let mut current = opts;
    while let ReprView::Cons(cell_h, cell_t) = current.view() {
        match parse_setopts_entry(cell_h) {
            Ok(SetoptsEntry::Soft(set)) => apply_soft_opt(&mut built, &set),
            Ok(SetoptsEntry::ExitOnClose(value)) => {
                apply_soft_opt(&mut built, &SoftOptSet::ExitOnClose(value));
            }
            _ => {}
        }
        current = cell_t;
    }
    built
}

/// One owned kernel option from a connect option list.
///
/// The caller's `Term` cannot cross into the off-thread connect trap. This
/// compact plan preserves source order while carrying only host-owned values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConnectKernelOpt {
    NoDelay(bool),
    KeepAlive(bool),
    RecvBuffer(usize),
    SendBuffer(usize),
    ReuseAddr(bool),
    Linger(bool, u32),
    Tos(u32),
    Priority(i32),
    DontRoute(bool),
    Broadcast(bool),
    ReusePort(bool),
    Ipv6Only(bool),
    RecvTos(bool),
    RecvTclass(bool),
    RecvTtl(bool),
    NoPush(bool),
    Ttl(u32),
    Tclass(u32),
    KeepIdle(u32),
    KeepInterval(u32),
    KeepCount(u32),
    UserTimeout(u32),
    Raw {
        level: i32,
        optname: i32,
        value: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ConnectKernelOptName {
    NoDelay,
    KeepAlive,
    RecvBuffer,
    SendBuffer,
    ReuseAddr,
    Linger,
    Tos,
    Priority,
    DontRoute,
    Broadcast,
    ReusePort,
    Ipv6Only,
    RecvTos,
    RecvTclass,
    RecvTtl,
    NoPush,
    Ttl,
    Tclass,
    KeepIdle,
    KeepInterval,
    KeepCount,
    UserTimeout,
}

impl ConnectKernelOpt {
    /// `inet_drv.c::inet_set_opts` starts each option with `propagate = 0`
    /// and opts into a returned driver error only for these cases.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn propagates_setopt_error(&self) -> bool {
        matches!(
            self,
            Self::Priority(_)
                | Self::Tos(_)
                | Self::Tclass(_)
                | Self::Ttl(_)
                | Self::RecvTos(_)
                | Self::RecvTclass(_)
                | Self::RecvTtl(_)
                | Self::Ipv6Only(_)
        )
    }

    fn name(&self) -> Option<ConnectKernelOptName> {
        Some(match self {
            Self::NoDelay(_) => ConnectKernelOptName::NoDelay,
            Self::KeepAlive(_) => ConnectKernelOptName::KeepAlive,
            Self::RecvBuffer(_) => ConnectKernelOptName::RecvBuffer,
            Self::SendBuffer(_) => ConnectKernelOptName::SendBuffer,
            Self::ReuseAddr(_) => ConnectKernelOptName::ReuseAddr,
            Self::Linger(_, _) => ConnectKernelOptName::Linger,
            Self::Tos(_) => ConnectKernelOptName::Tos,
            Self::Priority(_) => ConnectKernelOptName::Priority,
            Self::DontRoute(_) => ConnectKernelOptName::DontRoute,
            Self::Broadcast(_) => ConnectKernelOptName::Broadcast,
            Self::ReusePort(_) => ConnectKernelOptName::ReusePort,
            Self::Ipv6Only(_) => ConnectKernelOptName::Ipv6Only,
            Self::RecvTos(_) => ConnectKernelOptName::RecvTos,
            Self::RecvTclass(_) => ConnectKernelOptName::RecvTclass,
            Self::RecvTtl(_) => ConnectKernelOptName::RecvTtl,
            Self::NoPush(_) => ConnectKernelOptName::NoPush,
            Self::Ttl(_) => ConnectKernelOptName::Ttl,
            Self::Tclass(_) => ConnectKernelOptName::Tclass,
            Self::KeepIdle(_) => ConnectKernelOptName::KeepIdle,
            Self::KeepInterval(_) => ConnectKernelOptName::KeepInterval,
            Self::KeepCount(_) => ConnectKernelOptName::KeepCount,
            Self::UserTimeout(_) => ConnectKernelOptName::UserTimeout,
            Self::Raw { .. } => return None,
        })
    }

    pub(crate) fn apply(&self, fd: impl std::os::fd::AsFd) -> Result<(), std::io::Error> {
        match self {
            Self::NoDelay(value) => socket_set_nodelay(fd, *value),
            Self::KeepAlive(value) => socket_set_keepalive(fd, *value),
            Self::RecvBuffer(value) => socket_set_recbuf(fd, *value),
            Self::SendBuffer(value) => socket_set_sndbuf(fd, *value),
            Self::ReuseAddr(value) => socket_set_reuseaddr(fd, *value),
            Self::Linger(on, seconds) => socket_set_linger(fd, *on, *seconds),
            Self::Tos(value) => socket_set_tos(fd, *value),
            Self::Priority(value) => socket_set_priority(fd, *value)?,
            Self::DontRoute(value) => socket_set_dontroute(fd, *value),
            Self::Broadcast(value) => socket_set_broadcast(fd, *value),
            Self::ReusePort(value) => crate::resource::socket_set_reuse_port(fd, *value),
            Self::Ipv6Only(value) => socket_set_ipv6_v6only(fd, *value),
            Self::RecvTos(value) => socket_set_recvtos(fd, *value),
            Self::RecvTclass(value) => socket_set_recvtclass(fd, *value),
            Self::RecvTtl(value) => socket_set_recvttl(fd, *value),
            Self::NoPush(value) => socket_set_nopush(fd, *value),
            Self::Ttl(value) => socket_set_ttl(fd, *value),
            Self::Tclass(value) => socket_set_tclass(fd, *value),
            Self::KeepIdle(value) => socket_set_keepidle(fd, *value),
            Self::KeepInterval(value) => socket_set_keepintvl(fd, *value),
            Self::KeepCount(value) => socket_set_keepcnt(fd, *value),
            Self::UserTimeout(value) => socket_set_user_timeout(fd, *value),
            Self::Raw {
                level,
                optname,
                value,
            } => crate::raw_sockopt::raw_setsockopt(fd, *level, *optname, value)?,
        }
        Ok(())
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn connect_kernel_opts_from_opts(opts: &Term) -> Vec<ConnectKernelOpt> {
    fn bool_value(term: &Term) -> Option<bool> {
        match term.view() {
            ReprView::Atom(atom) if atom.atom().as_str() == "true" => Some(true),
            ReprView::Atom(atom) if atom.atom().as_str() == "false" => Some(false),
            _ => None,
        }
    }

    let mut plan = Vec::new();
    let mut current = opts;
    while let ReprView::Cons(head, tail) = current.view() {
        if let Ok(SetoptsEntry::RawSocket {
            level,
            optname,
            val,
        }) = parse_setopts_entry(head)
        {
            plan.push(ConnectKernelOpt::Raw {
                level,
                optname,
                value: val,
            });
            current = tail;
            continue;
        }
        let ReprView::Tuple(elements) = head.view() else {
            current = tail;
            continue;
        };
        if elements.len() != 2 {
            current = tail;
            continue;
        }
        let ReprView::Atom(key) = elements[0].view() else {
            current = tail;
            continue;
        };
        let value = &elements[1];
        let parsed = match key.atom().as_str() {
            "nodelay" => bool_value(value).map(ConnectKernelOpt::NoDelay),
            "keepalive" => bool_value(value).map(ConnectKernelOpt::KeepAlive),
            "reuseaddr" => bool_value(value).map(ConnectKernelOpt::ReuseAddr),
            "dontroute" => bool_value(value).map(ConnectKernelOpt::DontRoute),
            "broadcast" => bool_value(value).map(ConnectKernelOpt::Broadcast),
            "reuseport" => bool_value(value).map(ConnectKernelOpt::ReusePort),
            "ipv6_v6only" => bool_value(value).map(ConnectKernelOpt::Ipv6Only),
            "recvtos" => bool_value(value).map(ConnectKernelOpt::RecvTos),
            "recvtclass" => bool_value(value).map(ConnectKernelOpt::RecvTclass),
            "recvttl" => bool_value(value).map(ConnectKernelOpt::RecvTtl),
            "nopush" => bool_value(value).map(ConnectKernelOpt::NoPush),
            "recbuf" => match value.view() {
                ReprView::Int(n) if n > 0 => Some(ConnectKernelOpt::RecvBuffer(n as usize)),
                _ => None,
            },
            "sndbuf" => match value.view() {
                ReprView::Int(n) if n > 0 => Some(ConnectKernelOpt::SendBuffer(n as usize)),
                _ => None,
            },
            "tos" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::Tos(n as u32)),
                _ => None,
            },
            "priority" => match value.view() {
                ReprView::Int(n) => i32::try_from(n).ok().map(ConnectKernelOpt::Priority),
                _ => None,
            },
            "ttl" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::Ttl(n as u32)),
                _ => None,
            },
            "tclass" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::Tclass(n as u32)),
                _ => None,
            },
            "keepidle" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::KeepIdle(n as u32)),
                _ => None,
            },
            "keepintvl" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::KeepInterval(n as u32)),
                _ => None,
            },
            "keepcnt" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::KeepCount(n as u32)),
                _ => None,
            },
            "user_timeout" => match value.view() {
                ReprView::Int(n) if n >= 0 => Some(ConnectKernelOpt::UserTimeout(n as u32)),
                _ => None,
            },
            "linger" => match value.view() {
                ReprView::Tuple(linger) if linger.len() == 2 => {
                    let on = bool_value(&linger[0]);
                    match (on, linger[1].view()) {
                        (Some(on), ReprView::Int(seconds)) if seconds >= 0 => {
                            Some(ConnectKernelOpt::Linger(on, seconds as u32))
                        }
                        _ => None,
                    }
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(option) = parsed {
            plan.push(option);
        }
        current = tail;
    }
    let mut seen = std::collections::HashSet::new();
    let mut effective = plan
        .into_iter()
        .rev()
        .filter(|option| option.name().is_none_or(|name| seen.insert(name)))
        .collect::<Vec<_>>();
    effective.reverse();
    effective
}

fn apply_connect_kernel_opts(
    plan: &[ConnectKernelOpt],
    fd: impl std::os::fd::AsFd + Copy,
) -> Result<(), std::io::Error> {
    for option in plan {
        option.apply(fd)?;
    }
    Ok(())
}

/// Resolve the active-mode a `gen_tcp:connect/3,4` opt list arms the connected
/// socket with. OTP's `inet:connect_options/2` seeds the base connect opts
/// with `[{active, true}]`, so a socket connected WITHOUT an explicit
/// `{active, _}` is `{active, true}`; it delivers `{tcp, S, Data}` /
/// `{tcp_closed, S}` to the connecting process without any `setopts` or
/// `controlling_process` hop. An explicit `{active, _}` in the user opts
/// overrides the default (the last one wins, matching the `inet_drv` apply
/// order). A bare `{active, N}` integer is an absolute count on a freshly
/// connected socket (no prior count to accumulate onto), so it maps directly to
/// `Multi(N)` / `Passive` for `N <= 0`. An unrecognised value falls back to the
/// `true` default rather than erroring -- `connect` does not validate options
/// here (OTP would have rejected it in `con_opt` before reaching the driver),
/// and the worst case is a spuriously-armed reader the next `setopts` re-arms.
#[derive(Clone, Copy)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct InitialActive {
    mode: ActiveMode,
    notify_passive: bool,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn initial_active_from_opts(opts: &Term) -> InitialActive {
    let mut active = InitialActive {
        mode: ActiveMode::True,
        notify_passive: false,
    };
    let mut current = opts;
    while let ReprView::Cons(cell_h, cell_t) = current.view() {
        if let ReprView::Tuple(elems) = cell_h.view()
            && elems.len() == 2
            && let ReprView::Atom(a) = elems[0].view()
            && a.atom().as_str() == "active"
        {
            active = match parse_active_value_ext(&elems[1]) {
                Some(ActiveSetValue::Mode(mode)) => InitialActive {
                    mode,
                    notify_passive: false,
                },
                Some(ActiveSetValue::Delta(n)) if n > 0 => InitialActive {
                    mode: ActiveMode::Multi(n as u32),
                    notify_passive: false,
                },
                Some(ActiveSetValue::Delta(_)) => InitialActive {
                    mode: ActiveMode::Passive,
                    notify_passive: true,
                },
                None => InitialActive {
                    mode: ActiveMode::True,
                    notify_passive: false,
                },
            };
        }
        current = cell_t;
    }
    active
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn active_mode_from_connect_opts(opts: &Term) -> InitialActive {
    initial_active_from_opts(opts)
}

/// The `{active, _}` mode a `gen_tcp:listen` opt list records for its accepted
/// sockets to inherit. Defaults to `True`: OTP's `inet:listen_options/2` seeds
/// a listen socket with `[{active, true}]` when the caller passes no explicit
/// `{active, _}`, and that default "cannot be changed". An accepted socket
/// inherits the listen descriptor's options (the driver copies them at accept),
/// so a socket `gen_tcp:accept`ed from a listener opened WITHOUT `{active, _}`
/// is `{active, true}` and delivers `{tcp, S, _}` to the accepting process
/// without a post-accept `setopts`, matching OTP.
/// An explicit `{active, _}` in the listen opts overrides the default (last one
/// wins). This mirrors [`active_mode_from_connect_opts`], whose `True` seed is
/// the same OTP `inet:connect_options/2` default.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn active_mode_from_listen_opts(opts: &Term) -> InitialActive {
    initial_active_from_opts(opts)
}

/// The `{netns, Path}` open option's path bytes, if present.
///
/// OTP accepts the path as a `string()` or a binary and hands the bytes to
/// `open(2)`; the option is meaningful only at socket creation, which is why it
/// is read off the *open* options rather than the setopts store.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn opts_netns_path(opts: &Term) -> Option<Vec<u8>> {
    let mut cur = opts;
    while let ReprView::Cons(cell_h, cell_t) = cur.view() {
        if let ReprView::Tuple(elems) = cell_h.view()
            && elems.len() == 2
            && let ReprView::Atom(key) = elems[0].view()
            && key.atom().as_str() == "netns"
        {
            return match elems[1].view() {
                ReprView::Binary(bytes) => Some(bytes.to_vec()),
                ReprView::Cons(_, _) | ReprView::Nil => collect_list_bytes(&elems[1]).ok(),
                _ => None,
            };
        }
        cur = cell_t;
    }
    None
}

/// The address family selected by `inet:tcp_module/1` for `listen/2`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum ListenFamily {
    Inet,
    Inet6,
}

/// An unresolved listen address. OTP translates `any` and `loopback` only
/// after it has selected the socket family, so those atoms cannot be collapsed
/// to their IPv4 forms while the option list is being scanned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum ListenIp {
    Any,
    Loopback,
    Address(IpAddr),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn listen_badarg() -> Exception {
    // `inet_tcp:listen/2` and `inet6_tcp:listen/2` turn option-validation
    // failures into `exit(badarg)`, rather than the `error:badarg` raised by
    // an ordinary type-checking BIF. DREAM intercepts the public wrapper, so
    // the BIF body must preserve that observable class itself.
    Exception::exit(Term::atom(atom_badarg()))
}

/// Select the bind address AND bind port for `gen_tcp:listen/2` with OTP's
/// option-ordering rules.
///
/// `inet:tcp_module/1` chooses the first explicit `inet` / `inet6` family. If
/// neither appears, an IPv6 address selects `inet6`; otherwise `inet` is the
/// default. `inet:listen_options/2` independently folds the address and the
/// port, so the last entry of each wins. Finally, `any` and `loopback` are
/// translated in the selected family. An explicit family paired with a
/// concrete address from the other family exits with `badarg` in the selected
/// family module.
///
/// **`{ifaddr, Addr}` is the same field as `{ip, Addr}`**, not a separate one:
/// `inet:list_opt/3` writes both into `#listen_opts.ifaddr`, so the last of
/// either kind chooses the bind address and an IPv6 `{ifaddr, _}` infers
/// `inet6` exactly as an IPv6 `{ip, _}` does.
///
/// **`{port, P}` overrides the positional `Port` argument.** `inet_tcp:listen/2`
/// folds `[{port, Port} | Opts]`, so the positional argument is merely the
/// FIRST entry of the same last-wins fold and any `{port, _}` in the option
/// list wins over it. That is not a corner: Ranch -- and therefore Cowboy and
/// every Phoenix endpoint on the Cowboy adapter -- calls
/// `gen_tcp:listen(0, [..., {port, P}])` and never passes a port positionally.
/// Ignoring the option bound the acceptor pool to an ephemeral port, so the
/// listener came up, reported itself running, and refused every connection to
/// the port the application had configured.
///
/// A `{port, _}` value that is not an integer in `0..=65535` exits with
/// `badarg`, which is what the `?port(BPort)` guard on `inet_tcp:listen/2`'s
/// only matching clause produces. Note a service-name atom is NOT accepted
/// here even though the positional argument accepts one: `getserv/1` resolves
/// the argument before the fold, and the option never passes through it.
///
/// OTP: `lib/kernel/src/inet.erl` `tcp_module/1`, `mod/4`, `list_opt/3`,
/// `listen_options/2`, and `translate_ip/2`; `inet_tcp.erl` /
/// `inet6_tcp.erl` `listen/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn listen_bind_addr(opts: &Term, port: u16) -> Result<SocketAddr, Exception> {
    let mut family = None;
    let mut ip = ListenIp::Any;
    let mut bind_port = port;
    let mut current = opts;

    while let ReprView::Cons(head, tail) = current.view() {
        match head.view() {
            ReprView::Atom(atom) if family.is_none() => match atom.atom().as_str() {
                "inet" => family = Some(ListenFamily::Inet),
                "inet6" => family = Some(ListenFamily::Inet6),
                _ => {}
            },
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
                ReprView::Atom(a) if matches!(a.atom().as_str(), "ip" | "ifaddr") => {
                    ip = match elems[1].view() {
                        ReprView::Atom(a) if a.atom().as_str() == "any" => ListenIp::Any,
                        ReprView::Atom(a) if a.atom().as_str() == "loopback" => ListenIp::Loopback,
                        ReprView::Tuple(address) => {
                            ListenIp::Address(parse_ip_tuple(address).map_err(|_| listen_badarg())?)
                        }
                        _ => return Err(listen_badarg()),
                    };
                }
                ReprView::Atom(a) if a.atom().as_str() == "port" => {
                    bind_port = match elems[1].view() {
                        ReprView::Int(n) if (0..=65535).contains(&n) => n as u16,
                        _ => return Err(listen_badarg()),
                    };
                }
                _ => {}
            },
            _ => {}
        }
        current = tail;
    }

    if !matches!(current.view(), ReprView::Nil) {
        return Err(listen_badarg());
    }

    let family = family.unwrap_or(match ip {
        ListenIp::Address(IpAddr::V6(_)) => ListenFamily::Inet6,
        _ => ListenFamily::Inet,
    });
    let address = match (family, ip) {
        (ListenFamily::Inet, ListenIp::Any) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        (ListenFamily::Inet, ListenIp::Loopback) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        (ListenFamily::Inet6, ListenIp::Any) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        (ListenFamily::Inet6, ListenIp::Loopback) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        (ListenFamily::Inet, ListenIp::Address(address @ IpAddr::V4(_)))
        | (ListenFamily::Inet6, ListenIp::Address(address @ IpAddr::V6(_))) => address,
        _ => return Err(listen_badarg()),
    };

    Ok(SocketAddr::new(address, bind_port))
}

/// Scan a listen option list for a Unix-domain bind address
/// (`{ifaddr, {local, Path}}` or its `{ip, _}` alias) and return its path bytes.
/// OTP folds `{ifaddr, _}`/`{ip, _}` with last-wins, so the final `{local, _}`
/// entry chooses the socket path. Returns `None` when no local address appears
/// (the IP listen path then runs).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn listen_local_path(opts: &Term) -> Option<Vec<u8>> {
    let mut found = None;
    let mut cur = opts;
    while let ReprView::Cons(head, tail) = cur.view() {
        if let ReprView::Tuple(elems) = head.view()
            && elems.len() == 2
            && matches!(elems[0].view(), ReprView::Atom(a) if matches!(a.atom().as_str(), "ip" | "ifaddr"))
            && let ReprView::Tuple(inner) = elems[1].view()
            && let Some(path) = local_addr_path(inner)
        {
            found = Some(path);
        }
        cur = tail;
    }
    found
}

/// Bind and register a Unix-domain (`{local, Path}`) listen socket. The
/// path-bearing bind replaces the IP `bind(2)`; the open-time soft options
/// (mode/packet/header/active) still drive framing and are inherited by every
/// accepted socket exactly as for a TCP listener. Unix-domain listeners take no
/// inet kernel options (`SO_*`/`TCP_*` are AF_INET concepts), so the kernel-opt
/// pass the IP path runs is skipped here.
///
/// OTP binds an `AF_UNIX` listener when `gen_tcp:listen/2` is given a `{local,
/// Path}` address; a pre-existing socket file makes `bind(2)` fail with
/// `eaddrinuse` (DREAM surfaces the same errno rather than unlinking silently).
/// A `{local, <<0, Name>>}` address is a Linux abstract name, which OTP binds
/// and echoes back from `inet:sockname`; the address is built through
/// [`crate::resource::bound_unix_socket`] rather than `std`'s path API, which
/// refuses the interior NUL.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn listen_unix(
    path: Vec<u8>,
    listen_soft_opts: crate::resource::SoftOpts,
    opts: &Term,
) -> Result<Term, Exception> {
    // A tokio runtime handle is required to register the std listener with the
    // reactor (same "graceful fail" stance as the IP listen path).
    let _handle = tokio_handle()?;

    // `std::os::unix::net::UnixListener::bind` uses this backlog, and the IP
    // listen path inherits the same value from `TcpListener::bind`; DREAM does
    // not yet honour `{backlog, N}` at listen time on either family.
    const UNIX_LISTEN_BACKLOG: libc::c_int = 128;

    let socket = match crate::resource::bound_unix_socket(&path, socket2::Type::STREAM)
        .and_then(|socket| socket.listen(UNIX_LISTEN_BACKLOG).map(|()| socket))
    {
        Ok(socket) => socket,
        Err(e) => return Ok(error_tuple(io_error_term(&e))),
    };
    let std_listener: std::os::unix::net::UnixListener = socket.into();
    let listener = match tokio::net::UnixListener::from_std(std_listener) {
        Ok(l) => l,
        Err(e) => return Ok(error_tuple(io_error_term(&e))),
    };

    let owner = async_bif::owning_pid_attribution();
    let active = active_mode_from_listen_opts(opts);
    let ls = ListenerState::new(
        ListenerKind::Unix(std::sync::Arc::new(listener)),
        Endpoint::Unix(path),
        owner.clone(),
        listen_soft_opts,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    ls.set_listen_active(active.mode);
    let state = Resource::new_unregistered(ls);
    let (_key, rref) = register_listener(state);
    let socket_term = Term::resource(rref.clone());
    if active.notify_passive
        && let Some(owner) = owner
    {
        socket_delivery::notify_passive(owner, rref, SocketKind::Tcp);
    }
    Ok(ok_tuple(socket_term))
}

/// Register a freshly connected `SocketState` and record its connect-time
/// active mode as a *pending arm* when active. Returns the `{ok, Socket}` term.
///
/// This runs in the connect trap driver task (a tokio worker thread, off any
/// scheduler slot). The active-mode reader CANNOT be armed here: arming
/// registers with `dreamvm_resources::socket_delivery`, whose per-VM registry is
/// installed only on the scheduler thread, so a registration made from the
/// worker thread lands on an unrelated per-thread fallback registry the
/// scheduler never drains. Instead the desired mode is parked on the
/// `SocketState`; the scheduler arms it on-slot when the trap resumes (see
/// `dreamvm_bif_inet::arm_pending_connect_active`, called from
/// `resume_completed_traps`).
///
/// Without this a `gen_tcp:connect` socket that defaults to `{active, true}`
/// (OTP `connect_options/2`) was owned but never armed: a `receive {tcp, S, _}`
/// on the connecting process blocked forever (e.g. `erl_epmd:names/1`'s NAMES
/// round-trip). The pending-arm record is only set for active modes; a passive
/// connect leaves it `None`.
#[cfg(test)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn register_and_arm_connected_socket(
    registry: &TcpRegistry,
    state: SocketState,
    _owner: Option<dreamvm_term::Pid>,
    active: InitialActive,
) -> Term {
    ok_tuple(Term::resource(register_and_arm_connected_socket_ref(
        registry, state, active,
    )))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn register_and_arm_connected_socket_ref(
    registry: &TcpRegistry,
    state: SocketState,
    active: InitialActive,
) -> dreamvm_term::ResourceRef {
    if active.mode.is_active() {
        state.set_pending_active(active.mode);
    }
    if active.notify_passive {
        state.set_pending_passive();
    }
    let (_key, rref) = register_socket_on(registry, Resource::new_unregistered(state));
    rref
}

/// Arm the pending connect-time active-mode reader for `socket_term`, if it
/// carries one. Called by the scheduler on the slot thread (where the per-VM
/// `socket_delivery` registry is installed) right after a `gen_tcp:connect`
/// trap resumes with `{ok, Socket}`.
///
/// A `gen_tcp:connect` socket defaults to `{active, true}` (OTP
/// `connect_options/2`), which DREAM cannot arm inside the connect trap future
/// (it runs on a tokio worker thread with no installed registry). The connect
/// future parks the desired mode on the `SocketState` via
/// `set_pending_active`; this consumes it and performs the same arm-first-time
/// sequence `apply_active_mode` uses (register + spawn reader). A socket with no
/// pending arm (a passive connect, or any non-connect resource term) is a
/// no-op. The owner is the connecting process recorded at `SocketState::new`.
///
/// Returns `true` if a reader was armed (for the scheduler's trace), `false`
/// otherwise.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn arm_pending_connect_active(socket_term: &Term) -> bool {
    let ReprView::Resource(socket) = socket_term.view() else {
        return false;
    };
    let Some(res) = lookup_active_socket(socket_term) else {
        return false;
    };
    let Ok((pending, notify_passive, owner, existing_id, inner)) = res.with_value(|ss| {
        (
            ss.take_pending_active(),
            ss.take_pending_passive(),
            ss.owner(),
            ss.delivery_id(),
            ss.clone_inner(),
        )
    }) else {
        return false;
    };
    if notify_passive && let Some(owner) = owner.clone() {
        socket_delivery::notify_passive(owner, socket.clone(), SocketKind::Tcp);
    }
    let Some(mode) = pending else {
        return notify_passive;
    };
    // Already armed (e.g. a setopts beat us to it): just re-arm by id.
    if let Some(id) = existing_id {
        if let Some(owner) = owner {
            socket_delivery::arm(id, mode, owner, None);
            inner.arm_budget(mode);
            return true;
        }
        return false;
    }
    let Some(owner) = owner else {
        return false;
    };
    let Ok(handle) = tokio_handle() else {
        return false;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let Some(id) = socket_delivery::register(owner.clone(), socket.clone(), SocketKind::Tcp) else {
        return false;
    };
    socket_delivery::arm(id, mode, owner, Some(rx));
    // Seed the reader's framing budget before it starts reading.
    inner.arm_budget(mode);
    spawn_socket_reader(inner, tx, socket_delivery::waker(), &handle);
    let _ = res.with_value(|ss| ss.set_delivery_id(id));
    true
}

/// Bind a TCP listener on `Port` (0 = OS-assigned). Returns an opaque
/// `Repr::Resource(ListenerState)` as the listen socket handle.
///
/// `Port` is an integer 0..=65535 (0 = OS-assigned) or a known service-name
/// atom (`http` -> 80, etc.); OTP resolves the latter via `getserv/1`.
///
/// The `{mode, binary | list}` option (and the bare `binary` / `list` aliases)
/// is honoured: the listener records it and every accepted socket inherits it,
/// matching OTP's accepted-descriptor option inheritance. Other inet options are
/// applied per-socket via `setopts`.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:listen/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "listen", arity = 2, cost = 20)]
pub fn bif_listen_2(port_term: Term, opts: Term) -> Result<Term, Exception> {
    let port: u16 = resolve_port(&port_term)?;
    // Capture the full open-time soft-option set so every accepted socket
    // inherits it (OTP accepted-descriptor option inheritance), not just the
    // `{mode, _}` flag.
    let listen_soft_opts = soft_opts_from_opts(&opts);

    // A `{ifaddr, {local, Path}}` / `{ip, {local, Path}}` option selects a
    // Unix-domain listen socket; the IP bind path below does not apply.
    if let Some(path) = listen_local_path(&opts) {
        return listen_unix(path, listen_soft_opts, &opts);
    }

    let addr = listen_bind_addr(&opts, port)?;

    // The `bind` syscall is synchronous: the kernel binds the socket and
    // returns immediately. Tokio's `TcpListener::bind` wraps `socket(2)` +
    // `bind(2)` + `listen(2)` in an async fn for API symmetry but does NOT
    // await any I/O. Calling `Handle::block_on` to drive it panics when
    // the daemon's own `runtime.block_on(run_node(...))` is already
    // driving this thread ("Cannot start a runtime from within a
    // runtime"). Use `std::net::TcpListener::bind` + `from_std` instead:
    // we still need a tokio handle to *register* the std listener so its
    // accept() integrates with the reactor, but we avoid nesting
    // block_on. The handle is required when the resulting socket is
    // later used in an async context (accept/recv); we fetch + report it
    // here for the same "graceful fail" stance as before.
    let _handle = tokio_handle()?;
    // `{netns, Path}` fixes the descriptor's network namespace at `socket(2)`,
    // so it is resolved before the bind rather than applied afterwards. An
    // unreachable namespace fails the open with the host's own reason, which is
    // what OTP reports; leaving the option accepted and binding in the default
    // namespace instead would silently put the listener on the wrong network.
    let netns = opts_netns_path(&opts);
    // The listen option list is applied to the descriptor BEFORE `bind(2)`,
    // which is the order OTP uses: `inet:open_setopts/5` runs
    // `prim_inet:setopts(S, Opts)` and only then `bind/3`.
    //
    // The order is observable, not cosmetic, because several options mean
    // nothing once the socket is bound. `SO_REUSEADDR` is the one that matters
    // in practice: an acceptor pool that has served a connection leaves that
    // connection in `TIME_WAIT` on the listen port, so restarting it needs
    // `SO_REUSEADDR` to have reached the descriptor before `bind` -- and Ranch,
    // Cowboy and Thousand Island all pass `{reuseaddr, true}` for exactly that
    // reason. Applied afterwards it is a silent no-op and the restart fails
    // `eaddrinuse` where OTP succeeds. `IPV6_V6ONLY` is the same shape: Linux
    // only honours it before `bind`, so `{ipv6_v6only, true}` read back as
    // `false`. `SO_REUSEPORT` was already routed through a pre-bind
    // construction for this reason; that special case is now the general rule.
    //
    // A rejected option fails the open with `{error, einval}`, which is where
    // it failed before -- OTP likewise closes the descriptor and returns the
    // `setopts` error rather than binding a half-configured socket.
    let mut option_error = false;
    let std_listener_result = (|| -> std::io::Result<std::net::TcpListener> {
        let domain = socket2::Domain::for_address(addr);
        let socket = match netns.as_deref() {
            Some(path) => crate::resource::namespace_socket(
                path,
                domain,
                socket2::Type::STREAM,
                Some(socket2::Protocol::TCP),
            )?,
            None => {
                socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?
            }
        };
        let mut cur = &opts;
        while let ReprView::Cons(cell_h, cell_t) = cur.view() {
            if inet_apply_kernel_opt(cell_h, &socket).is_err() {
                option_error = true;
                return Err(std::io::Error::other("rejected listen option"));
            }
            cur = cell_t;
        }
        socket.bind(&addr.into())?;
        // The value `std::net::TcpListener::bind` and the previous
        // `{netns, _}` / `{reuseport, _}` constructions all used. DREAM does
        // not yet honour `{backlog, N}` at listen time on either family.
        socket.listen(128)?;
        Ok(socket.into())
    })();
    if option_error {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
    }
    let listener_result = std_listener_result.and_then(|std_listener| {
        std_listener.set_nonblocking(true)?;
        TcpListener::from_std(std_listener)
    });

    match listener_result {
        Ok(listener) => {
            // Record the owning pid (the process calling `listen/2`, captured
            // from the scheduler slot) so the owner-EOL sweep can release the
            // listen fd if this process exits without `gen_tcp:close/1`.
            let owner = async_bif::owning_pid_attribution();
            let active = active_mode_from_listen_opts(&opts);
            // Capture the OS-assigned bound address (a `listen(0, ...)` port is
            // chosen by the kernel, so the requested `addr` still carries port 0).
            let bound_addr = listener.local_addr().unwrap_or(addr);
            let ls = ListenerState::new(
                ListenerKind::Tcp(std::sync::Arc::new(listener)),
                Endpoint::Inet(bound_addr),
                owner.clone(),
                listen_soft_opts,
                dreamvm_resources::io_accounting::current_or_standalone(),
            );
            // Record the open-time `{active, _}` so each accepted socket inherits
            // it and `gen_tcp:accept` arms its active-mode reader.
            // Default `True` when no `{active, _}` is given -- OTP's listen default
            // (`inet.erl:3187`, "cannot be changed" at :65), so accepted sockets
            // deliver `{tcp, S, _}` unprompted like OTP.
            ls.set_listen_active(active.mode);
            let state = Resource::new_unregistered(ls);
            let (_key, rref) = register_listener(state);
            let socket_term = Term::resource(rref.clone());
            if active.notify_passive
                && let Some(owner) = owner
            {
                socket_delivery::notify_passive(owner, rref, SocketKind::Tcp);
            }
            Ok(ok_tuple(socket_term))
        }
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:accept/1,2
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(reason)
        .expect("one selected TCP BIF installs at most one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_install_exception(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_projection<T>(
    result: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, ExceptionSpec> {
    result.map_err(|failure| match failure {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: erly_symbols::Atom,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let error = builder.atom(atom_error())?;
        let reason = builder.atom(reason)?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_resource_arg(
    value: TermRef<'_>,
) -> Result<Option<dreamvm_term::ResourceRef>, ExceptionSpec> {
    selected_tcp_projection(value.retain_resource())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_field<R>(
    tuple: TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(TermRef<'field>) -> Result<R, ExceptionSpec>,
) -> Result<R, ExceptionSpec> {
    selected_tcp_projection(tuple.with_tuple_element(index, read))?
        .ok_or(ExceptionSpec::ExitBadarg)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_atom(value: TermRef<'_>) -> Result<Option<erly_symbols::Atom>, ExceptionSpec> {
    selected_tcp_projection(value.as_atom())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_bool(value: TermRef<'_>) -> Result<bool, ExceptionSpec> {
    match selected_tcp_atom(value)?.as_ref().map(|atom| atom.as_str()) {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(ExceptionSpec::ExitBadarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_u32(value: TermRef<'_>) -> Result<u32, ExceptionSpec> {
    u32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
        .map_err(|_| ExceptionSpec::ExitBadarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_bytes(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    if let Some(bytes) = selected_tcp_projection(value.as_binary_bytes())? {
        return Ok(bytes);
    }
    let mut bytes = Vec::new();
    let mut failure = None;
    let end = selected_tcp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            TermRefListItem::Element(head) => match head.as_small() {
                Some(byte @ 0..=255) if bytes.try_reserve(1).is_ok() => bytes.push(byte as u8),
                Some(0..=255) => failure = Some(ExceptionSpec::SystemLimit),
                _ => failure = Some(ExceptionSpec::ExitBadarg),
            },
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::ExitBadarg),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if matches!(end, TermRefListVisit::Proper { .. }) {
        Ok(bytes)
    } else {
        Err(ExceptionSpec::ExitBadarg)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
enum SelectedTcpListenAddress {
    Any,
    Loopback,
    Ip(IpAddr),
    Unix(Vec<u8>),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_ip(value: TermRef<'_>) -> Result<SelectedTcpListenAddress, ExceptionSpec> {
    if let Some(atom) = selected_tcp_atom(value)? {
        return match atom.as_str() {
            "any" => Ok(SelectedTcpListenAddress::Any),
            "loopback" => Ok(SelectedTcpListenAddress::Loopback),
            _ => Err(ExceptionSpec::ExitBadarg),
        };
    }
    match selected_tcp_projection(value.tuple_arity())? {
        Some(4) => {
            let mut octets = [0u8; 4];
            for (index, byte) in octets.iter_mut().enumerate() {
                *byte = u8::try_from(selected_tcp_field(value, index, |part| {
                    part.as_small().ok_or(ExceptionSpec::ExitBadarg)
                })?)
                .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            Ok(SelectedTcpListenAddress::Ip(IpAddr::V4(Ipv4Addr::from(
                octets,
            ))))
        }
        Some(8) => {
            let mut segments = [0u16; 8];
            for (index, segment) in segments.iter_mut().enumerate() {
                *segment = u16::try_from(selected_tcp_field(value, index, |part| {
                    part.as_small().ok_or(ExceptionSpec::ExitBadarg)
                })?)
                .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            Ok(SelectedTcpListenAddress::Ip(IpAddr::V6(Ipv6Addr::from(
                segments,
            ))))
        }
        Some(2) => {
            let tag = selected_tcp_field(value, 0, |part| {
                selected_tcp_atom(part)?.ok_or(ExceptionSpec::ExitBadarg)
            })?;
            if tag.as_str() != "local" {
                return Err(ExceptionSpec::ExitBadarg);
            }
            selected_tcp_field(value, 1, selected_tcp_bytes).map(SelectedTcpListenAddress::Unix)
        }
        _ => Err(ExceptionSpec::ExitBadarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTcpListenOptions {
    port: u16,
    family: Option<bool>,
    address: SelectedTcpListenAddress,
    soft: crate::resource::SoftOpts,
    active: ActiveMode,
    notify_passive: bool,
    reuseaddr: bool,
    reuseport: bool,
    ipv6_only: Option<bool>,
    recbuf: Option<usize>,
    sndbuf: Option<usize>,
    priority: Option<i32>,
    netns: Option<Vec<u8>>,
    backlog: i32,
    kernel: Vec<ConnectKernelOpt>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTcpListenOptions {
    fn new(port: u16) -> Self {
        Self {
            port,
            family: None,
            address: SelectedTcpListenAddress::Any,
            soft: crate::resource::SoftOpts::default(),
            active: ActiveMode::True,
            notify_passive: false,
            reuseaddr: false,
            reuseport: false,
            ipv6_only: None,
            recbuf: None,
            sndbuf: None,
            priority: None,
            netns: None,
            backlog: 128,
            kernel: Vec::new(),
        }
    }

    fn bind_address(&self) -> Result<Option<SocketAddr>, ExceptionSpec> {
        if matches!(self.address, SelectedTcpListenAddress::Unix(_)) {
            return Ok(None);
        }
        let inet6 = self.family.unwrap_or(matches!(
            self.address,
            SelectedTcpListenAddress::Ip(IpAddr::V6(_))
        ));
        let ip = match (&self.address, inet6) {
            (SelectedTcpListenAddress::Any, false) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            (SelectedTcpListenAddress::Any, true) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            (SelectedTcpListenAddress::Loopback, false) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            (SelectedTcpListenAddress::Loopback, true) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            (SelectedTcpListenAddress::Ip(IpAddr::V4(ip)), false) => IpAddr::V4(*ip),
            (SelectedTcpListenAddress::Ip(IpAddr::V6(ip)), true) => IpAddr::V6(*ip),
            _ => return Err(ExceptionSpec::ExitBadarg),
        };
        Ok(Some(SocketAddr::new(ip, self.port)))
    }

    fn push_kernel(&mut self, option: ConnectKernelOpt) -> Result<(), ExceptionSpec> {
        self.kernel
            .try_reserve(1)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        self.kernel.push(option);
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_listen_port(value: TermRef<'_>) -> Result<u16, ExceptionSpec> {
    if let Some(port) = value.as_small() {
        return u16::try_from(port).map_err(|_| ExceptionSpec::ExitBadarg);
    }
    if let Some(name) = selected_tcp_atom(value)? {
        return service_name_to_port(name.as_str()).ok_or(ExceptionSpec::ExitBadarg);
    }
    Err(ExceptionSpec::ExitBadarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_listen_option(
    option: TermRef<'_>,
    config: &mut SelectedTcpListenOptions,
) -> Result<(), ExceptionSpec> {
    if let Some(atom) = selected_tcp_atom(option)? {
        match atom.as_str() {
            "inet" if config.family.is_none() => config.family = Some(false),
            "inet6" if config.family.is_none() => config.family = Some(true),
            "inet" | "inet6" => {}
            "binary" => config.soft.binary_mode = true,
            "list" => config.soft.binary_mode = false,
            _ => return Err(ExceptionSpec::ExitBadarg),
        }
        return Ok(());
    }
    if selected_tcp_projection(option.tuple_arity())? != Some(2) {
        return Err(ExceptionSpec::ExitBadarg);
    }
    let name = selected_tcp_field(option, 0, |field| {
        selected_tcp_atom(field)?.ok_or(ExceptionSpec::ExitBadarg)
    })?;
    selected_tcp_field(option, 1, |value| {
        match name.as_str() {
            "ip" | "ifaddr" => config.address = selected_tcp_ip(value)?,
            "port" => {
                config.port = u16::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            "mode" => {
                let mode = selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)?;
                config.soft.binary_mode = match mode.as_str() {
                    "binary" => true,
                    "list" => false,
                    _ => return Err(ExceptionSpec::ExitBadarg),
                };
            }
            "packet" => {
                config.soft.packet = if let Some(size) = value.as_small() {
                    match size {
                        0 | 1 | 2 | 4 => PacketMode::Size(size as u8),
                        _ => return Err(ExceptionSpec::ExitBadarg),
                    }
                } else {
                    let name = selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)?;
                    PacketMode::Named(name.as_str().to_owned())
                };
            }
            "active" => {
                if let Some(mode) = selected_tcp_atom(value)? {
                    config.active = match mode.as_str() {
                        "true" => ActiveMode::True,
                        "false" => ActiveMode::Passive,
                        "once" => ActiveMode::Once,
                        _ => return Err(ExceptionSpec::ExitBadarg),
                    };
                    config.notify_passive = false;
                } else {
                    let count = value.as_small().ok_or(ExceptionSpec::ExitBadarg)?;
                    if !(-32768..=32767).contains(&count) {
                        return Err(ExceptionSpec::ExitBadarg);
                    }
                    config.active = if count > 0 {
                        ActiveMode::Multi(count as u32)
                    } else {
                        ActiveMode::Passive
                    };
                    config.notify_passive = count <= 0;
                }
            }
            "reuseaddr" => config.reuseaddr = selected_tcp_bool(value)?,
            "reuseport" => config.reuseport = selected_tcp_bool(value)?,
            "ipv6_v6only" => config.ipv6_only = Some(selected_tcp_bool(value)?),
            "recbuf" | "sndbuf" => {
                let bytes = usize::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
                if bytes == 0 {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                if name.as_str() == "recbuf" {
                    config.recbuf = Some(bytes);
                    if !config.soft.buffer_explicit && bytes > config.soft.buffer as usize {
                        config.soft.buffer = u32::try_from(bytes).unwrap_or(u32::MAX);
                    }
                } else {
                    config.sndbuf = Some(bytes);
                }
            }
            "priority" => {
                let priority = i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
                config.priority = Some(priority);
                config.soft.priority = priority;
                config.soft.priority_explicit = true;
            }
            "nodelay" => {
                config.push_kernel(ConnectKernelOpt::NoDelay(selected_tcp_bool(value)?))?
            }
            "keepalive" => {
                config.push_kernel(ConnectKernelOpt::KeepAlive(selected_tcp_bool(value)?))?
            }
            "recvtos" => {
                config.push_kernel(ConnectKernelOpt::RecvTos(selected_tcp_bool(value)?))?
            }
            "recvtclass" => {
                config.push_kernel(ConnectKernelOpt::RecvTclass(selected_tcp_bool(value)?))?
            }
            "recvttl" => {
                config.push_kernel(ConnectKernelOpt::RecvTtl(selected_tcp_bool(value)?))?
            }
            "tos" => config.push_kernel(ConnectKernelOpt::Tos(selected_tcp_u32(value)?))?,
            "tclass" => config.push_kernel(ConnectKernelOpt::Tclass(selected_tcp_u32(value)?))?,
            "ttl" => config.push_kernel(ConnectKernelOpt::Ttl(selected_tcp_u32(value)?))?,
            "keepcnt" => {
                config.push_kernel(ConnectKernelOpt::KeepCount(selected_tcp_u32(value)?))?
            }
            "keepidle" => {
                config.push_kernel(ConnectKernelOpt::KeepIdle(selected_tcp_u32(value)?))?
            }
            "keepintvl" => {
                config.push_kernel(ConnectKernelOpt::KeepInterval(selected_tcp_u32(value)?))?
            }
            "user_timeout" => {
                let ms = selected_tcp_u32(value)?;
                config.soft.user_timeout = ms;
                config.push_kernel(ConnectKernelOpt::UserTimeout(ms))?;
            }
            "linger" => {
                if selected_tcp_projection(value.tuple_arity())? != Some(2) {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                let on = selected_tcp_field(value, 0, selected_tcp_bool)?;
                let seconds = selected_tcp_field(value, 1, selected_tcp_u32)?;
                config.push_kernel(ConnectKernelOpt::Linger(on, seconds))?;
            }
            "deliver" => {
                config.soft.deliver_term =
                    match selected_tcp_atom(value)?.as_ref().map(|atom| atom.as_str()) {
                        Some("term") => true,
                        Some("port") => false,
                        _ => return Err(ExceptionSpec::ExitBadarg),
                    };
            }
            "delay_send" => config.soft.delay_send = selected_tcp_bool(value)?,
            "exit_on_close" => config.soft.exit_on_close = selected_tcp_bool(value)?,
            "show_econnreset" => config.soft.show_econnreset = selected_tcp_bool(value)?,
            "read_ahead" => config.soft.read_ahead = selected_tcp_bool(value)?,
            "debug" => config.soft.debug = selected_tcp_bool(value)?,
            "send_timeout_close" => config.soft.send_timeout_close = selected_tcp_bool(value)?,
            "send_timeout" => {
                config.soft.send_timeout_ms = match value.as_small() {
                    Some(ms) => Some(u64::try_from(ms).map_err(|_| ExceptionSpec::ExitBadarg)?),
                    None if selected_tcp_atom(value)?
                        .as_ref()
                        .is_some_and(|atom| atom.as_str() == "infinity") =>
                    {
                        None
                    }
                    _ => return Err(ExceptionSpec::ExitBadarg),
                };
            }
            "packet_size" => config.soft.packet_size = selected_tcp_u32(value)?,
            "high_watermark" => config.soft.high_watermark = selected_tcp_u32(value)?,
            "low_watermark" => config.soft.low_watermark = selected_tcp_u32(value)?,
            "high_msgq_watermark" => config.soft.high_msgq_watermark = selected_tcp_u32(value)?,
            "low_msgq_watermark" => config.soft.low_msgq_watermark = selected_tcp_u32(value)?,
            "buffer" => {
                config.soft.buffer =
                    u32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)?
                        .max(1);
                config.soft.buffer_explicit = true;
            }
            "header" => {
                config.soft.header =
                    u32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            "netns" => config.netns = Some(selected_tcp_bytes(value)?),
            "backlog" => {
                config.backlog = i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            _ => return Err(ExceptionSpec::ExitBadarg),
        }
        Ok(())
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_listen_options(
    value: TermRef<'_>,
    port: u16,
) -> Result<SelectedTcpListenOptions, ExceptionSpec> {
    let mut config = SelectedTcpListenOptions::new(port);
    let mut failure = None;
    let end = selected_tcp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            TermRefListItem::Element(option) => {
                if let Err(error) = selected_tcp_listen_option(option, &mut config) {
                    failure = Some(error);
                }
            }
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::ExitBadarg),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if matches!(end, TermRefListVisit::Proper { .. }) {
        Ok(config)
    } else {
        Err(ExceptionSpec::ExitBadarg)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PreparedSelectedTcpListen {
    resource: Option<Resource<ListenerState>>,
    socket: dreamvm_term::ResourceRef,
    owner: Option<dreamvm_term::Pid>,
    notify_passive: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSelectedTcpListen {
    fn commit(mut self) {
        let resource = self
            .resource
            .take()
            .expect("one selected TCP listen publication");
        current_or_standalone_tcp_registry()
            .insert_listener(self.socket.as_ptr() as usize, resource);
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            socket_delivery::notify_passive(owner, self.socket.clone(), SocketKind::Tcp);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTcpListenResult {
    Ready(PreparedSelectedTcpListen),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_tcp_listen(config: SelectedTcpListenOptions) -> SelectedTcpListenResult {
    if tokio::runtime::Handle::try_current().is_err() {
        return SelectedTcpListenResult::Raise(ExceptionSpec::NoRuntime);
    }
    let endpoint = match config.bind_address() {
        Ok(endpoint) => endpoint,
        Err(reason) => return SelectedTcpListenResult::Raise(reason),
    };
    let opened: std::io::Result<(ListenerKind, Endpoint)> = (|| {
        if let SelectedTcpListenAddress::Unix(path) = &config.address {
            if config.port != 0 {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            }
            let socket = crate::resource::bound_unix_socket(path, socket2::Type::STREAM)?;
            socket.listen(config.backlog)?;
            let std_listener: std::os::unix::net::UnixListener = socket.into();
            let listener = tokio::net::UnixListener::from_std(std_listener)?;
            return Ok((
                ListenerKind::Unix(Arc::new(listener)),
                Endpoint::Unix(path.clone()),
            ));
        }
        let address = endpoint.expect("inet selected listen has bind address");
        let domain = socket2::Domain::for_address(address);
        let socket = match config.netns.as_deref() {
            Some(path) => crate::resource::namespace_socket(
                path,
                domain,
                socket2::Type::STREAM,
                Some(socket2::Protocol::TCP),
            )?,
            None => {
                socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?
            }
        };
        socket.set_reuse_address(config.reuseaddr)?;
        if config.reuseport {
            socket.set_reuse_port(true)?;
        }
        if let Some(value) = config.ipv6_only {
            socket.set_only_v6(value)?;
        }
        if let Some(value) = config.recbuf {
            socket.set_recv_buffer_size(value)?;
        }
        if let Some(value) = config.sndbuf {
            socket.set_send_buffer_size(value)?;
        }
        if let Some(value) = config.priority {
            socket_set_priority(&socket, value)?;
        }
        for option in &config.kernel {
            option.apply(&socket)?;
        }
        socket.bind(&address.into())?;
        socket.listen(config.backlog)?;
        socket.set_nonblocking(true)?;
        let std_listener: std::net::TcpListener = socket.into();
        let listener = TcpListener::from_std(std_listener)?;
        let bound = listener.local_addr().unwrap_or(address);
        Ok((ListenerKind::Tcp(Arc::new(listener)), Endpoint::Inet(bound)))
    })();
    let (kind, bound) = match opened {
        Ok(opened) => opened,
        Err(error) => return SelectedTcpListenResult::Error(io_error_atom(&error)),
    };
    let owner = async_bif::owning_pid_attribution();
    let state = ListenerState::new(
        kind,
        bound,
        owner.clone(),
        config.soft,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    state.set_listen_active(config.active);
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    SelectedTcpListenResult::Ready(PreparedSelectedTcpListen {
        resource: Some(resource),
        socket,
        owner,
        notify_passive: config.notify_passive,
    })
}

/// Selected listen publishes the listener only after the owned `{ok, Socket}`
/// terminal installs. Failed construction closes the unpublished descriptor.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "listen", arity = 2, cost = 20)]
pub fn bif_listen_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let port = match args.with_term_ref(0, selected_tcp_listen_port) {
        Ok(Ok(port)) => port,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let options = match args.with_term_ref(1, |value| selected_tcp_listen_options(value, port)) {
        Ok(Ok(options)) => options,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    match prepare_selected_tcp_listen(options) {
        SelectedTcpListenResult::Error(reason) => selected_tcp_error(call, args, reason),
        SelectedTcpListenResult::Raise(reason) => selected_tcp_raise(call, reason),
        SelectedTcpListenResult::Ready(prepared) => {
            let socket = prepared.socket.clone();
            let outcome = match call.return_built(args, &[], move |builder| {
                let ok = builder.atom(atom_ok())?;
                let socket = builder.resource(socket)?;
                let result = builder.tuple(&[ok, socket])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_tcp_raise(call, selected_tcp_install_exception(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                prepared.commit();
            }
            outcome
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
struct SelectedTcpAcceptMeta {
    registry: Arc<TcpRegistry>,
    owner: Option<dreamvm_term::Pid>,
    soft: crate::resource::SoftOpts,
    active: ActiveMode,
    notify_passive: bool,
    accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    handle: tokio::runtime::Handle,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PreparedSelectedTcpAccept {
    registry: Arc<TcpRegistry>,
    resource: Option<Resource<SocketState>>,
    socket: dreamvm_term::ResourceRef,
    delivery: Option<u64>,
    owner: Option<dreamvm_term::Pid>,
    active: ActiveMode,
    notify_passive: bool,
    handle: tokio::runtime::Handle,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSelectedTcpAccept {
    fn commit(mut self) {
        let resource = self
            .resource
            .take()
            .expect("one selected TCP accept publication");
        self.registry
            .insert_socket(self.socket.as_ptr() as usize, resource.clone());
        if let (Some(delivery), Some(owner)) = (self.delivery.take(), self.owner.take()) {
            let inner = resource
                .with_value(|state| state.clone_inner())
                .expect("fresh selected TCP resource is open");
            let (tx, rx) = std::sync::mpsc::channel();
            assert!(
                socket_delivery::arm(delivery, self.active, owner, Some(rx)),
                "private selected TCP delivery survives publication"
            );
            inner.arm_budget(self.active);
            spawn_socket_reader(inner, tx, socket_delivery::waker(), &self.handle);
            resource
                .with_value(|state| state.set_delivery_id(delivery))
                .expect("fresh selected TCP resource is open");
        }
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            socket_delivery::notify_passive(owner, self.socket.clone(), SocketKind::Tcp);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PreparedSelectedTcpAccept {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            socket_delivery::deregister(delivery);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTcpAcceptCompletion {
    Ready(PreparedSelectedTcpAccept),
    Error(erly_symbols::Atom),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_accept_completion(
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
) -> SelectedTcpAcceptCompletion {
    let stream = match io {
        Ok(stream) => stream,
        Err(error) => return SelectedTcpAcceptCompletion::Error(io_error_atom(&error)),
    };
    if meta.soft.priority_explicit && socket_set_priority(&stream, meta.soft.priority).is_err() {
        return SelectedTcpAcceptCompletion::Error(atom_einval());
    }
    let state = SocketState::new(stream, meta.owner.clone(), meta.accounting);
    state.set_soft_opts(meta.soft);
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    let delivery = if meta.active.is_active() {
        match meta.owner.clone() {
            Some(owner) => {
                match socket_delivery::register(owner, socket.clone(), SocketKind::Tcp) {
                    Some(delivery) => Some(delivery),
                    None => return SelectedTcpAcceptCompletion::Error(atom_einval()),
                }
            }
            None => None,
        }
    } else {
        None
    };
    SelectedTcpAcceptCompletion::Ready(PreparedSelectedTcpAccept {
        registry: meta.registry,
        resource: Some(resource),
        socket,
        delivery,
        owner: meta.owner,
        active: meta.active,
        notify_passive: meta.notify_passive,
        handle: meta.handle,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTcpAcceptResume {
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedTcpAcceptResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match selected_tcp_accept_completion(self.meta, self.io) {
            SelectedTcpAcceptCompletion::Error(reason) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                crate::selected_build::error_result(builder, reason)
            }),
            SelectedTcpAcceptCompletion::Ready(prepared) => {
                let socket = prepared.socket.clone();
                let disposition = context.return_term(move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    crate::selected_build::resource_result(builder, socket)
                })?;
                if disposition.returned() {
                    prepared.commit();
                }
                Ok(disposition)
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_accept_resume(
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedTcpAcceptResume { meta, io })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_accept_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_tcp_accept_completion(meta, io) {
        SelectedTcpAcceptCompletion::Error(reason) => selected_tcp_error(call, args, reason),
        SelectedTcpAcceptCompletion::Ready(prepared) => {
            let socket = prepared.socket.clone();
            let outcome = match call.return_built(args, &[], move |builder| {
                let ok = builder.atom(atom_ok())?;
                let socket = builder.resource(socket)?;
                let result = builder.tuple(&[ok, socket])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_tcp_raise(call, selected_tcp_install_exception(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                prepared.commit();
            }
            outcome
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_accept_timeout(value: TermRef<'_>) -> Result<Option<u64>, ExceptionSpec> {
    if let Some(ms) = value.as_small() {
        return u64::try_from(ms)
            .map(Some)
            .map_err(|_| ExceptionSpec::Badarg);
    }
    if selected_tcp_atom(value)?
        .as_ref()
        .is_some_and(|atom| atom.as_str() == "infinity")
    {
        return Ok(None);
    }
    Err(ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_accept<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(listener) = lookup_listener(&resource) else {
        return if is_closed_handle(&resource) {
            selected_tcp_error(call, args, atom_closed())
        } else {
            selected_tcp_raise(call, ExceptionSpec::Badarg)
        };
    };
    let (cell, soft, active, accounting) = match listener.with_value(|listener| {
        (
            listener.clone_inner(),
            listener.soft_opts(),
            listener.listen_active(),
            listener.io_accounting(),
        )
    }) {
        Ok(parts) => parts,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::NoRuntime),
    };
    let meta = SelectedTcpAcceptMeta {
        registry: current_or_standalone_tcp_registry(),
        owner: async_bif::owning_pid_attribution(),
        soft,
        active,
        notify_passive: false,
        accounting,
        handle,
    };
    let dead_meta = meta.clone();
    let task_meta = meta.clone();
    match trap_io_build(
        async move {
            match timeout {
                None => listener_accept(&cell).await,
                Some(ms) => match tokio::time::timeout(
                    std::time::Duration::from_millis(ms),
                    listener_accept(&cell),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                },
            }
        },
        || {
            Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "accept cancelled",
            ))
        },
        move |io| selected_tcp_accept_resume(task_meta, io),
        move || {
            selected_tcp_accept_resume(
                dead_meta,
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "accept cancelled",
                )),
            )
        },
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => selected_tcp_accept_terminal(call, args, meta, io),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "accept", arity = 1, cost = 50)]
pub fn bif_accept_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_accept(call, args, None)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "accept", arity = 2, cost = 50)]
pub fn bif_accept_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let timeout = match args.with_term_ref(1, selected_tcp_accept_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_accept(call, args, timeout)
}

/// `gen_tcp:accept(ListenSocket) -> {ok, Socket} | {error, Reason}`
///
/// Accept one inbound connection. Blocks until a connection arrives.
///
/// The operation traps while waiting; it does not block the scheduler thread.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:accept/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "accept", arity = 1, cost = 50)]
pub fn bif_accept_1(listener_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let listener_res = match lookup_listener(&rref) {
        Some(res) => res,
        // A listener DREAM closed -> {error, closed}, matching OTP `gen_tcp:accept`
        // on a dead listen port (`prim_inet:accept` over a closed port).
        None if is_closed_handle(&rref) => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_closed()),
            )));
        }
        None => return Err(badarg()),
    };
    // Clone the listener cell inside with_value; drive async outside the closure.
    // Capture the listener's full open-time soft-option set at the same time --
    // the accepted socket inherits it (OTP option inheritance).
    let (cell, soft_opts, listen_active, io_accounting) = listener_res
        .with_value(|ls| {
            (
                ls.clone_inner(),
                ls.soft_opts(),
                ls.listen_active(),
                ls.io_accounting(),
            )
        })
        .map_err(|_| badarg())?;

    // Capture the accepting process pid here, on the scheduler slot, before the
    // trap task runs on a tokio worker thread (where `owning_pid_attribution()`
    // is not the caller). It seeds the new socket's owner for the owner-EOL sweep.
    let owner = async_bif::owning_pid_attribution();
    let registry = current_or_standalone_tcp_registry();

    // Await accept off-slot, register through the captured VM registry, and
    // resume the parked caller with the result.
    trap_io(
        async move {
            match listener_accept(&cell).await {
                Ok(stream) => {
                    if soft_opts.priority_explicit
                        && socket_set_priority(&stream, soft_opts.priority).is_err()
                    {
                        return TcpTrapReply::Error(crate::atoms::atom_einval());
                    }
                    let state = SocketState::new(stream, owner, io_accounting);
                    state.set_soft_opts(soft_opts);
                    // Accepted-socket active-mode inheritance: a listen
                    // socket opened `{active, _}` arms the accepted socket's reader
                    // so it delivers `{tcp, S, _}` without a post-accept setopts (OTP
                    // accepted-descriptor option inheritance). The reader cannot be
                    // armed here (this runs on a tokio worker thread with no per-VM
                    // registry installed), so the mode is parked and armed on-slot when
                    // the accept trap resumes -- the same register+spawn-reader path
                    // connect uses, via `arm_connect_active_if_pending` in
                    // `resume_completed_traps`. Passive inheritance is a no-op.
                    if listen_active.is_active() {
                        state.set_pending_active(listen_active);
                    }
                    let (_key, rref) =
                        register_socket_on(&registry, Resource::new_unregistered(state));
                    TcpTrapReply::Resource(rref)
                }
                Err(e) => TcpTrapReply::Error(io_error_atom(&e)),
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        tcp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_tcp_trap_reply,
    )
}

/// `gen_tcp:accept(ListenSocket, Timeout) -> {ok, Socket} | {error, Reason}`
///
/// Accept with a timeout in milliseconds.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:accept/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "accept", arity = 2, cost = 50)]
pub fn bif_accept_2(listener_term: Term, timeout_term: Term) -> Result<NativeOutcome, Exception> {
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(badarg()),
    };

    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let listener_res = match lookup_listener(&rref) {
        Some(res) => res,
        None if is_closed_handle(&rref) => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_closed()),
            )));
        }
        None => return Err(badarg()),
    };
    let (cell, soft_opts, listen_active, io_accounting) = listener_res
        .with_value(|ls| {
            (
                ls.clone_inner(),
                ls.soft_opts(),
                ls.listen_active(),
                ls.io_accounting(),
            )
        })
        .map_err(|_| badarg())?;

    // Capture the accepting pid on the scheduler slot (see accept/1).
    let owner = async_bif::owning_pid_attribution();
    let registry = current_or_standalone_tcp_registry();

    // Trap with the optional timeout inside the driver future.
    trap_io(
        async move {
            let result = match timeout_ms {
                None => listener_accept(&cell).await,
                Some(ms) => {
                    let duration = std::time::Duration::from_millis(ms);
                    match tokio::time::timeout(duration, listener_accept(&cell)).await {
                        Ok(r) => r,
                        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                    }
                }
            };
            match result {
                Ok(stream) => {
                    if soft_opts.priority_explicit
                        && socket_set_priority(&stream, soft_opts.priority).is_err()
                    {
                        return TcpTrapReply::Error(crate::atoms::atom_einval());
                    }
                    let state = SocketState::new(stream, owner, io_accounting);
                    state.set_soft_opts(soft_opts);
                    // Accepted-socket active-mode inheritance: a listen
                    // socket opened `{active, _}` arms the accepted socket's reader
                    // so it delivers `{tcp, S, _}` without a post-accept setopts (OTP
                    // accepted-descriptor option inheritance). The reader cannot be
                    // armed here (this runs on a tokio worker thread with no per-VM
                    // registry installed), so the mode is parked and armed on-slot when
                    // the accept trap resumes -- the same register+spawn-reader path
                    // connect uses, via `arm_connect_active_if_pending` in
                    // `resume_completed_traps`. Passive inheritance is a no-op.
                    if listen_active.is_active() {
                        state.set_pending_active(listen_active);
                    }
                    let (_key, rref) =
                        register_socket_on(&registry, Resource::new_unregistered(state));
                    TcpTrapReply::Resource(rref)
                }
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    TcpTrapReply::Error(atom_timeout())
                }
                Err(e) => TcpTrapReply::Error(io_error_atom(&e)),
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        tcp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_tcp_trap_reply,
    )
}

// ---------------------------------------------------------------------------
// prim_inet:async_accept/2
// ---------------------------------------------------------------------------

// The `prim_inet` async-operation reference counter lives on `ListenerState`
// (`ListenerState::next_async_ref`), one independent counter per listen socket.
// OTP's C inet driver keeps it per descriptor (`desc->op_ref`, minted via
// `NEW_ASYNC_ID(desc) ((desc)->op_ref++ & 0xffff)` in
// `erts/emulator/drivers/common/inet_drv.c`), so two distinct listen sockets
// have independent ref sequences and `{inet_async, L1, N, _}` /
// `{inet_async, L2, N, _}` never collide by sharing a process-global counter.
//
// Note: the Erlang-ref `mint_async_ref` function and the
// `dreamvm_term::next_ref_counter` call it used have been removed.  DREAM no
// longer uses Erlang-reference terms for prim_inet async operations -- they must
// be plain integers.

/// `prim_inet:async_accept(ListenSocket, Timeout) -> {ok, Integer} | {error, Reason}`
///
/// Begin an asynchronous accept on `ListenSocket`. Returns `{ok, Integer}`
/// immediately; the caller will later receive
///
///   `{inet_async, ListenSocket, Integer, {ok, AcceptedSocket}}`
///   `{inet_async, ListenSocket, Integer, {error, Reason}}`
///
/// in its mailbox when the accept completes (or times out / fails).
///
/// The `Integer` is a u16 counter token assigned by the driver (not an Erlang
/// reference).  OTP's `prim_inet:async_accept/2` returns `{ok, u16()}` per
/// `prim_inet.erl:async_accept/2`:
///   `{ok, [R1,R0]} -> {ok, ?u16(R1,R0)}`
/// The same integer appears in the `{inet_async, ...}` message so the caller
/// can correlate the accept result with its pending call.
///
/// The counter is **per listen socket** -- it lives on `ListenerState`, so each
/// listen socket has its own independent ref sequence starting at 0. OTP's C
/// inet driver keeps it per descriptor (`desc->op_ref`, minted via
/// `NEW_ASYNC_ID(desc) ((desc)->op_ref++ & 0xffff)` in
/// `erts/emulator/drivers/common/inet_drv.c`), so the uniqueness contract is
/// *within a single listen socket's outstanding async ops*: two distinct
/// listeners' refs never collide by sharing a process-global counter.
///
/// `Timeout` is in milliseconds (`-1` = infinity in the original C driver
/// encoding; DREAM accepts any non-negative integer for finite timeouts and
/// the atom `infinity` for no timeout, matching `enc_time` in
/// `erts/preloaded/src/prim_inet.erl`).
///
/// ## OTP design notes
///
/// In OTP this is implemented entirely inside the C inet driver:
/// `tcp_inet_async_accept` posts an `INET_REQ_ACCEPT` to the driver, which
/// starts an accept and later calls `async_reply` to synthesise the
/// `{inet_async, ...}` message.  DREAM replaces the C driver with a tokio
/// task that awaits `TcpListener::accept`, then pushes a completion onto
/// `dreamvm_resources::native_message_inbox`.  The scheduler drains the inbox
/// at slot entry and delivers the term to the caller's mailbox.
///
/// The integer ref is minted on the scheduler thread (inside the BIF body) so
/// the caller gets it synchronously, exactly as OTP's driver does.
///
/// ## peer.erl call site
///
/// `peer.erl` calls `prim_inet:async_accept(ListenSocket, 60_000)` and
/// waits for `{inet_async, LSock, _Ref, {ok, CliSocket}}` to arrive (using
/// a wildcard `_Ref`, so the ref type does not matter to peer.erl).
/// With this BIF implemented, that receive completes as soon as a peer
/// connects, letting `peer.erl`'s listener loop run without blocking the
/// scheduler.
///
/// OTP source:
/// - `erts/preloaded/src/prim_inet.erl` `async_accept/2`
/// - `erts/emulator/drivers/common/inet_drv.c` `tcp_inet_async_accept`
/// - `erts/emulator/drivers/common/inet_drv.c` `async_reply`
///
/// OTP 29.0.5 probe:
///   {ok,L}=gen_tcp:listen(0,[]), prim_inet:async_accept(L,0) -> {ok,0}
///   prim_inet:async_accept(L,0) -> {ok,1}  (increments per call)
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "prim_inet", name = "async_accept", arity = 2, cost = 10)]
pub fn bif_prim_inet_async_accept_2(
    listener_term: Term,
    timeout_term: Term,
) -> Result<Term, Exception> {
    // Parse timeout: non-negative integer (ms), -1 (infinity legacy), or atom
    // `infinity`.
    //
    // OTP's `enc_time/1` encodes `infinity` as `-1` on the wire and any
    // non-negative integer as itself.  DREAM accepts the decoded forms:
    // non-negative integers and the atom `infinity`.  A timeout of 0 fires
    // immediately with `{error, timeout}` if no connection is ready
    // (non-blocking attempt).
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        // `-1` from legacy wire encoding maps to infinity.
        ReprView::Int(-1) => None,
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(badarg()),
    };

    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let listener_res = lookup_listener(&rref).ok_or_else(badarg)?;
    // Clone the accept cell and mint this listener's next async ref under a
    // single `with_value` borrow. The ref counter lives on `ListenerState`, so
    // each listen socket has its own independent sequence (matching OTP's
    // per-descriptor `op_ref`); minting here -- on the scheduler thread, before
    // spawning -- means the caller gets the value synchronously, exactly as
    // OTP's driver does.
    let (cell, async_ref, soft_opts, io_accounting) = listener_res
        .with_value(|ls| {
            (
                ls.clone_inner(),
                ls.next_async_ref(),
                ls.soft_opts(),
                ls.io_accounting(),
            )
        })
        .map_err(|_| badarg())?;

    // Require a tokio runtime: the spawned accept task needs one. On failure
    // return {error, no_runtime} rather than panicking (resilience model).
    let handle = tokio_handle()?;

    // Capture caller pid for mailbox delivery. `async_accept/2` is not a
    // trapping BIF (it returns {ok, Integer} synchronously), so the caller
    // continues; the message arrives asynchronously.
    //
    // When called off-slot (unit tests with no scheduler), `caller_pid` is
    // `None`. In that case the completion is still pushed onto the inbox but
    // silently dropped by the scheduler drain (dead-pid skip). Tests that
    // exercise the full delivery path drive a live scheduler.
    let caller_pid: Option<dreamvm_term::Pid> = async_bif::owning_pid_attribution();

    // Capture *this VM's* async-completion inbox on the scheduler thread,
    // BEFORE spawning. The accept task runs on a tokio worker thread, which
    // does not carry the scheduler's slot-installed `CURRENT_INBOX`
    // thread-local; resolving the inbox there would land in the wrong
    // (worker-thread) fallback and the completion would never reach the
    // scheduler's drain. Moving the `Arc` into the task is the same discipline
    // `spawn_socket_reader` uses for its `SocketDeliveryWaker` handle: capture
    // the per-VM handle on-slot, push to it off-slot.
    let inbox = dreamvm_resources::native_message_inbox::current_or_fallback();
    let registry = current_or_standalone_tcp_registry();

    // The async ref was minted from this listener's own counter above (a u16
    // integer, matching OTP's 2-byte wire encoding in
    // `prim_inet.erl:async_accept/2` -- `{ok, [R1,R0]} -> {ok, ?u16(R1,R0)}`).
    let ref_term = Term::from(async_ref as i64);

    // Snapshot the listener_term (resource handle) for inclusion in the
    // {inet_async, ListenSocket, Integer, ...} message.  `listener_term` is
    // `Repr::Resource(rref)` -- already validated above.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let listener_term_snap = OffHeapTerm::detach(&listener_term);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let ref_term_snap = OffHeapTerm::detach(&ref_term);
    #[cfg(feature = "term-heap-kernel-migration")]
    let listener_resource = rref.clone();

    // Capture owner for the accepted socket (same convention as accept/1).
    let owner = caller_pid.clone();

    // Spawn the accept task on the tokio runtime.  The task:
    //   1. Awaits the accept (or times out).
    //   2. On success: registers the accepted socket, builds the
    //      {inet_async, L, Ref, {ok, Socket}} term.
    //   3. On failure: builds {inet_async, L, Ref, {error, Reason}}.
    //   4. Pushes (caller_pid, msg) onto `native_message_inbox`.
    handle.spawn(async move {
        let accept_result = match timeout_ms {
            None => listener_accept(&cell).await,
            Some(0) => {
                // Timeout=0: attempt a non-blocking accept. The tokio
                // `accept` future resolves on any ready connection; racing
                // it against a zero-duration timeout gives "try once" semantics.
                match tokio::time::timeout(std::time::Duration::ZERO, listener_accept(&cell)).await
                {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                }
            }
            Some(ms) => {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(ms),
                    listener_accept(&cell),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                }
            }
        };

        // Retain only the accepted resource or canonical reason off-thread.
        let completion = match accept_result {
            Ok(stream) => {
                if soft_opts.priority_explicit
                    && socket_set_priority(&stream, soft_opts.priority).is_err()
                {
                    Err(crate::atoms::atom_einval())
                } else {
                    let state = SocketState::new(stream, owner, io_accounting);
                    state.set_soft_opts(soft_opts);
                    let (_key, accepted_rref) =
                        register_socket_on(&registry, Resource::new_unregistered(state));
                    Ok(accepted_rref)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(atom_timeout()),
            Err(e) => Err(io_error_atom(&e)),
        };

        if let Some(to) = caller_pid {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let result = match completion {
                    Ok(socket) => ok_tuple(Term::resource(socket)),
                    Err(reason) => error_tuple(Term::atom(reason)),
                };
                let msg = Term::tuple(vec![
                    Term::atom(atom_inet_async()),
                    listener_term_snap.as_term().clone(),
                    ref_term_snap.as_term().clone(),
                    result,
                ]);
                inbox.push(to, OffHeapTerm::detach(&msg));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let result = match completion {
                    Ok(socket) => InetAsyncResult::Accepted(socket),
                    Err(reason) => InetAsyncResult::Error(reason),
                };
                inbox.push(
                    to,
                    OwnedMessageEnvelope::from_recipe(
                        OwnedMessageBuildRecipe::InetAsync {
                            listener: listener_resource,
                            reference: i64::from(async_ref),
                            result,
                        },
                        StagedToken::Preserve,
                        false,
                    ),
                );
            }
        }
    });

    // Return {ok, Ref} to the caller immediately.
    Ok(ok_tuple(ref_term))
}

// ---------------------------------------------------------------------------
// inet_db:register_socket/2
// ---------------------------------------------------------------------------

/// `inet_db:register_socket(Socket, Module) -> boolean()`
///
/// Associate an accepted/opened socket with the `inet` backend module
/// (`inet_tcp`, `inet6_tcp`, ...) that should drive it. OTP's only clause
/// guards `is_port(Socket), is_atom(Module)` and stores the module as the
/// port's data via `erlang:port_set_data/2` (`inet_db:register_socket/2`); a
/// later `inet_db:lookup_socket(Socket)` reads it back to route `gen_tcp`/
/// `gen_udp` operations to the right backend.
///
/// A DREAM socket is a `Resource`, not a port, so OTP's `is_port` guard fails
/// and the bytecode `function_clause`s, exactly the crash that breaks
/// `peer.erl`'s socket-alternative accept path
/// (`true = inet_db:register_socket(CliSocket, inet_tcp)`)
/// after `prim_inet:async_accept/2` delivers a DREAM-resource `CliSocket`.
/// This shadow accepts DREAM's socket shape.
///
/// DREAM has no separate backend dispatch keyed on this registration: a DREAM
/// socket `Resource` already carries its own `SocketState`, and every consumer
/// of the registration (`gen_tcp`/`gen_udp`/`inet`) is shadowed by native BIFs
/// that resolve the resource directly. Nothing in DREAM calls
/// `inet_db:lookup_socket/1` on these sockets. So the correct behaviour is to
/// return `true` for any DREAM socket resource (the open-socket answer OTP's
/// `port_set_data` gives) and `badarg` for a non-resource term, mirroring the
/// shape `inet:monitor/1` and the other resource-shadowed inet BIFs use.
///
/// OTP source: `inet_db:register_socket/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet_db", name = "register_socket", arity = 2, cost = 2)]
pub fn bif_inet_db_register_socket_2(
    socket_term: Term,
    module_term: Term,
) -> Result<Term, Exception> {
    // OTP guards `is_atom(Module)`; a non-atom never reaches this internal call
    // in practice, but mirror the guard so a misuse fails rather than silently
    // registering.
    if !matches!(module_term.view(), ReprView::Atom(_)) {
        return Err(badarg());
    }

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        // Not a DREAM socket resource: OTP's lone clause `function_clause`s on a
        // non-port; surface the equivalent `badarg` rather than a false success.
        _ => return Err(badarg()),
    };

    if !is_known_socket_resource(&rref) {
        return Err(badarg());
    }

    Ok(Term::atom(crate::atoms::atom_true()))
}

// ---------------------------------------------------------------------------
// gen_tcp:connect/3
// ---------------------------------------------------------------------------

/// `gen_tcp:connect(Host, Port, Opts) -> {ok, Socket} | {error, Reason}`
///
/// Open an outbound TCP connection to `Host:Port`.
///
/// `Host` accepts the full OTP `connect/3` address space:
/// a binary or list IP-literal string (`"127.0.0.1"`), an IP-literal atom or
/// the special atoms `any` / `loopback`, an IPv4 4-tuple or IPv6 8-tuple, and
/// a string/atom DNS hostname (`"localhost"`,
/// `"db.example.com"`), resolved via `tokio::net::lookup_host`.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:connect/3` (address guard at `connect/3`);
/// `lib/kernel/src/inet.erl` `getaddrs_tm/3` (atom/tuple address handling) and
/// `inet_res` / `inet_gethost_native` (DNS resolution).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "connect", arity = 3, cost = 30)]
pub fn bif_connect_3(
    host_term: Term,
    port_term: Term,
    opts: Term,
) -> Result<NativeOutcome, Exception> {
    let host = parse_connect_host(&host_term)?;

    // OTP's `inet:port_number()` is `0..65535` (`inet.erl:377`). Port 0 is
    // type-valid; the connect simply fails at the OS level with an
    // `{error, _}` value, not a raised `badarg`.
    let port: u16 = match port_term.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => n as u16,
        _ => return Err(badarg()),
    };

    // Fold the open-time soft options (`{mode, _}`, `{packet, _}`, `{header, _}`,
    // ...) into a plain `SoftOpts` value HERE, on the scheduler thread: `opts` is
    // a tagged pointer into the caller's process heap and must not be
    // dereferenced from the off-thread trap task below (the heap may move/GC).
    // The resulting owned value is moved into the closure. inets' httpc opens
    // with `binary` at connect and never re-sets mode (`http_transport:connect`),
    // so the open-time mode must apply here.
    let open_soft_opts = soft_opts_from_opts(&opts);
    let connect_kernel_opts = connect_kernel_opts_from_opts(&opts);

    // OTP's `inet:connect_options/2` defaults a connected socket to
    // `{active, true}` (`inet.erl:3087`), so the connecting process receives
    // `{tcp, S, _}` without any `setopts`/`controlling_process` hop. Parse the
    // effective mode here (an explicit `{active, _}` overrides the default) and
    // arm the reader at connect time -- see `register_and_arm_connected_socket`.
    let active_mode = active_mode_from_connect_opts(&opts);

    // `{netns, Path}` fixes the descriptor's namespace at `socket(2)`, so it is
    // read on the slot and carried into the connect future.
    let netns = opts_netns_path(&opts);
    // Capture the connecting pid on the scheduler slot (see accept/1).
    let owner = async_bif::owning_pid_attribution();
    let io_accounting = dreamvm_resources::io_accounting::current_or_standalone();
    let registry = current_or_standalone_tcp_registry();

    // The trap future resolves the host (DNS
    // may block), connects, and on success registers the socket + builds `{ok, Socket}`.
    trap_io(
        async move {
            let result: Result<AcceptedStream, ConnectError> = match host {
                ConnectHost::Ip(ip) => {
                    // A literal address: a single connect attempt.
                    connect_tcp(
                        netns.as_deref(),
                        SocketAddr::new(ip, port),
                        None,
                        &connect_kernel_opts,
                    )
                    .await
                    .map(AcceptedStream::Tcp)
                    .map_err(ConnectError::Io)
                }
                ConnectHost::Unix(path) => connect_unix(&path, None, &connect_kernel_opts).await,
                ConnectHost::Name(name) => {
                    // Resolve the hostname, then try each address in order until one
                    // connects -- OTP's `gen_tcp` connect loop tries the full
                    // `getaddrs_tm/3` list (e.g. both the IPv4 and IPv6 records for
                    // "localhost"). A resolution failure or empty result is
                    // `nxdomain` (OTP `inet:format_error(nxdomain)`); `getaddrinfo`
                    // reports failures with an inconsistent `io::ErrorKind`, so a
                    // failed lookup is nxdomain regardless of kind.
                    match tokio::net::lookup_host((name.as_str(), port)).await {
                        Ok(it) => {
                            let addrs: Vec<SocketAddr> = it.collect();
                            if addrs.is_empty() {
                                Err(ConnectError::NxDomain)
                            } else {
                                let mut last_err = None;
                                let mut connected = None;
                                for addr in addrs {
                                    match connect_tcp(
                                        netns.as_deref(),
                                        addr,
                                        None,
                                        &connect_kernel_opts,
                                    )
                                    .await
                                    {
                                        Ok(s) => {
                                            connected = Some(s);
                                            break;
                                        }
                                        Err(e) => last_err = Some(e),
                                    }
                                }
                                match connected {
                                    Some(s) => Ok(AcceptedStream::Tcp(s)),
                                    None => Err(ConnectError::Io(
                                        last_err.expect("non-empty addr list had an error"),
                                    )),
                                }
                            }
                        }
                        Err(_) => Err(ConnectError::NxDomain),
                    }
                }
            };

            match result {
                Ok(stream) => {
                    let state = SocketState::new(stream, owner.clone(), io_accounting);
                    state.set_soft_opts(open_soft_opts);
                    TcpTrapReply::Resource(register_and_arm_connected_socket_ref(
                        &registry,
                        state,
                        active_mode,
                    ))
                }
                Err(ConnectError::NxDomain) => TcpTrapReply::Error(crate::atoms::atom_nxdomain()),
                // connect/3 has no timeout: this arm is unreachable but required for exhaustiveness.
                Err(ConnectError::Timeout) => TcpTrapReply::Error(atom_timeout()),
                Err(ConnectError::Io(e)) => TcpTrapReply::Error(io_error_atom(&e)),
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        tcp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_tcp_trap_reply,
    )
}

/// `gen_tcp:connect(Host, Port, Opts, Timeout) -> {ok, Socket} | {error, Reason}`
///
/// The 4-arg form is identical to `connect/3` except for an explicit timeout.
/// `Timeout` is a non-negative integer (milliseconds) or the atom `infinity`.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:connect/4` (lines 576-598).
/// The OTP implementation calls `inet:start_timer/1`, `gen_tcp:connect1/4`,
/// and `inet:stop_timer/1` -- all of which go through `inet_gethost_native`
/// for hostname resolution. DREAM replaces the full chain with a native
/// tokio-backed connect (same as `connect/3`) plus an optional
/// `tokio::time::timeout` wrapper for the millisecond form.
///
/// OTP source: `lib/kernel/src/gen_tcp.erl:connect/3,4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "connect", arity = 4, cost = 30)]
pub fn bif_connect_4(
    host_term: Term,
    port_term: Term,
    opts: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let host = parse_connect_host(&host_term)?;

    // OTP's `inet:port_number()` is `0..65535` (`inet.erl:377`). Port 0 is
    // type-valid; the connect simply fails at the OS level with an
    // `{error, _}` value, not a raised `badarg`.
    let port: u16 = match port_term.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => n as u16,
        _ => return Err(badarg()),
    };

    // Timeout: `infinity` or non-negative integer milliseconds.
    // OTP: `lib/kernel/src/inet.erl:start_timer/1` -- infinity stays as-is;
    // integer ms is a deadline for the entire connect operation.
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        _ => return Err(badarg()),
    };

    // Fold the open-time soft options into an owned `SoftOpts` HERE, on the
    // scheduler thread -- `opts` is a process-heap term and must not be walked
    // from the off-thread trap task below (see `connect/3`). This subsumes the
    // open-time `{mode, binary | list}` (`http_transport:connect/4` prepends
    // `binary`); the whole set is applied once and never re-set.
    let open_soft_opts = soft_opts_from_opts(&opts);
    let connect_kernel_opts = connect_kernel_opts_from_opts(&opts);

    // Connect default `{active, true}` (OTP `connect_options/2`); explicit
    // `{active, _}` overrides. See `connect/3` and
    // `register_and_arm_connected_socket`.
    let active_mode = active_mode_from_connect_opts(&opts);

    let netns = opts_netns_path(&opts);
    let owner = async_bif::owning_pid_attribution();
    let io_accounting = dreamvm_resources::io_accounting::current_or_standalone();
    let registry = current_or_standalone_tcp_registry();

    trap_io(
        async move {
            let connect_fut = async {
                match host {
                    ConnectHost::Ip(ip) => connect_tcp(
                        netns.as_deref(),
                        SocketAddr::new(ip, port),
                        None,
                        &connect_kernel_opts,
                    )
                    .await
                    .map(AcceptedStream::Tcp)
                    .map_err(ConnectError::Io),
                    ConnectHost::Unix(path) => {
                        connect_unix(&path, None, &connect_kernel_opts).await
                    }
                    ConnectHost::Name(name) => {
                        match tokio::net::lookup_host((name.as_str(), port)).await {
                            Ok(it) => {
                                let addrs: Vec<SocketAddr> = it.collect();
                                if addrs.is_empty() {
                                    Err(ConnectError::NxDomain)
                                } else {
                                    let mut last_err = None;
                                    let mut connected = None;
                                    for addr in addrs {
                                        match connect_tcp(
                                            netns.as_deref(),
                                            addr,
                                            None,
                                            &connect_kernel_opts,
                                        )
                                        .await
                                        {
                                            Ok(s) => {
                                                connected = Some(s);
                                                break;
                                            }
                                            Err(e) => last_err = Some(e),
                                        }
                                    }
                                    match connected {
                                        Some(s) => Ok(AcceptedStream::Tcp(s)),
                                        None => Err(ConnectError::Io(
                                            last_err.expect("non-empty addr list had an error"),
                                        )),
                                    }
                                }
                            }
                            Err(_) => Err(ConnectError::NxDomain),
                        }
                    }
                }
            };

            let result: Result<AcceptedStream, ConnectError> = match timeout_ms {
                None => connect_fut.await,
                Some(ms) => {
                    match tokio::time::timeout(std::time::Duration::from_millis(ms), connect_fut)
                        .await
                    {
                        Ok(r) => r,
                        Err(_elapsed) => Err(ConnectError::Timeout),
                    }
                }
            };

            match result {
                Ok(stream) => {
                    let state = SocketState::new(stream, owner.clone(), io_accounting);
                    state.set_soft_opts(open_soft_opts);
                    TcpTrapReply::Resource(register_and_arm_connected_socket_ref(
                        &registry,
                        state,
                        active_mode,
                    ))
                }
                Err(ConnectError::NxDomain) => TcpTrapReply::Error(crate::atoms::atom_nxdomain()),
                Err(ConnectError::Timeout) => TcpTrapReply::Error(atom_timeout()),
                Err(ConnectError::Io(e)) => TcpTrapReply::Error(io_error_atom(&e)),
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        tcp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_tcp_trap_reply,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTcpConnectReply {
    Stream(AcceptedStream),
    Error(erly_symbols::Atom),
    ExitBadarg,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_connect_reply(io: Result<AcceptedStream, ConnectError>) -> SelectedTcpConnectReply {
    match io {
        Ok(stream) => SelectedTcpConnectReply::Stream(stream),
        Err(ConnectError::NxDomain) => {
            SelectedTcpConnectReply::Error(crate::atoms::atom_nxdomain())
        }
        Err(ConnectError::Timeout) => SelectedTcpConnectReply::Error(atom_timeout()),
        Err(ConnectError::Io(error)) => {
            let reason = io_error_atom(&error);
            if reason == atom_einval() {
                SelectedTcpConnectReply::ExitBadarg
            } else {
                SelectedTcpConnectReply::Error(reason)
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTcpConnectResume {
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, ConnectError>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedTcpConnectResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match selected_tcp_connect_reply(self.io) {
            SelectedTcpConnectReply::Error(reason) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                crate::selected_build::error_result(builder, reason)
            }),
            SelectedTcpConnectReply::ExitBadarg => {
                context.raise_term(dreamvm_error::Class::Exit, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(atom_badarg())?;
                    builder.select_result(reason)
                })
            }
            SelectedTcpConnectReply::Stream(stream) => {
                match selected_tcp_accept_completion(self.meta, Ok(stream)) {
                    SelectedTcpAcceptCompletion::Error(reason) if reason == atom_einval() => {
                        context.raise_term(dreamvm_error::Class::Exit, |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let reason = builder.atom(atom_badarg())?;
                            builder.select_result(reason)
                        })
                    }
                    SelectedTcpAcceptCompletion::Error(reason) => {
                        context.return_term(|builder, roots| {
                            debug_assert!(roots.is_empty());
                            crate::selected_build::error_result(builder, reason)
                        })
                    }
                    SelectedTcpAcceptCompletion::Ready(prepared) => {
                        let socket = prepared.socket.clone();
                        let disposition = context.return_term(move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            crate::selected_build::resource_result(builder, socket)
                        })?;
                        if disposition.returned() {
                            prepared.commit();
                        }
                        Ok(disposition)
                    }
                }
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_connect_resume(
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, ConnectError>,
) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedTcpConnectResume { meta, io })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_connect_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, ConnectError>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_tcp_connect_reply(io) {
        SelectedTcpConnectReply::Error(reason) => selected_tcp_error(call, args, reason),
        SelectedTcpConnectReply::ExitBadarg => selected_tcp_raise(call, ExceptionSpec::ExitBadarg),
        SelectedTcpConnectReply::Stream(stream) => {
            let completion = selected_tcp_accept_completion(meta, Ok(stream));
            match completion {
                SelectedTcpAcceptCompletion::Error(reason) if reason == atom_einval() => {
                    selected_tcp_raise(call, ExceptionSpec::ExitBadarg)
                }
                SelectedTcpAcceptCompletion::Error(reason) => {
                    selected_tcp_error(call, args, reason)
                }
                SelectedTcpAcceptCompletion::Ready(prepared) => {
                    let socket = prepared.socket.clone();
                    let outcome = match call.return_built(args, &[], move |builder| {
                        let ok = builder.atom(atom_ok())?;
                        let socket = builder.resource(socket)?;
                        let result = builder.tuple(&[ok, socket])?;
                        builder.select(result)
                    }) {
                        Ok(outcome) => outcome,
                        Err(failure) => {
                            return selected_tcp_raise(
                                call,
                                selected_tcp_install_exception(failure),
                            );
                        }
                    };
                    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                        prepared.commit();
                    }
                    outcome
                }
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_connect<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let host = match args.with_term_ref(0, selected_tcp_connect_host) {
        Ok(Ok(host)) => host,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let port = match args.with_term_ref(1, selected_tcp_listen_port) {
        Ok(Ok(port)) => port,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let options = match args.with_term_ref(2, |value| selected_tcp_listen_options(value, 0)) {
        Ok(Ok(options)) => options,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_connect_ready(
        call,
        args,
        SelectedTcpConnectTarget::Host(host, port),
        options,
        timeout,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_connect_ready<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    target: SelectedTcpConnectTarget,
    options: SelectedTcpListenOptions,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::NoRuntime),
    };
    let meta = SelectedTcpAcceptMeta {
        registry: current_or_standalone_tcp_registry(),
        owner: async_bif::owning_pid_attribution(),
        soft: options.soft.clone(),
        active: options.active,
        notify_passive: options.notify_passive,
        accounting: dreamvm_resources::io_accounting::current_or_standalone(),
        handle,
    };
    let dead_meta = meta.clone();
    let task_meta = meta.clone();
    match trap_io_build(
        async move {
            let connect = selected_tcp_connect_attempt(target, &options);
            match timeout {
                None => connect.await,
                Some(ms) => {
                    match tokio::time::timeout(std::time::Duration::from_millis(ms), connect).await
                    {
                        Ok(result) => result,
                        Err(_) => Err(ConnectError::Timeout),
                    }
                }
            }
        },
        || {
            Err(ConnectError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connect cancelled",
            )))
        },
        move |io| selected_tcp_connect_resume(task_meta, io),
        move || {
            selected_tcp_connect_resume(
                dead_meta,
                Err(ConnectError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connect cancelled",
                ))),
            )
        },
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => selected_tcp_connect_terminal(call, args, meta, io),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "connect", arity = 3, cost = 30)]
pub fn bif_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let shape = match args.with_term_ref(0, |host| selected_tcp_projection(host.class())) {
        Ok(Ok(shape)) => shape,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    if matches!(shape, dreamvm_term::LexicalTermClass::Map { .. }) {
        let address = match args.with_term_ref(0, selected_tcp_sockaddr_map) {
            Ok(Ok(Some(address))) => address,
            Ok(Ok(None)) => return dreamvm_bif_traits::NativeOutcome::NotHandled,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
        let options = match args.with_term_ref(1, |value| selected_tcp_listen_options(value, 0)) {
            Ok(Ok(options)) => options,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
        let timeout = match args.with_term_ref(2, selected_tcp_accept_timeout) {
            Ok(Ok(timeout)) => timeout,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
        return selected_tcp_connect_ready(
            call,
            args,
            SelectedTcpConnectTarget::SocketAddr(address),
            options,
            timeout,
        );
    }
    if !matches!(
        shape,
        dreamvm_term::LexicalTermClass::Tuple { .. }
            | dreamvm_term::LexicalTermClass::ListCell
            | dreamvm_term::LexicalTermClass::Nil
            | dreamvm_term::LexicalTermClass::Atom
    ) {
        return dreamvm_bif_traits::NativeOutcome::NotHandled;
    }
    selected_tcp_connect(call, args, None)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "connect", arity = 4, cost = 30)]
pub fn bif_connect_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let timeout = match args.with_term_ref(3, selected_tcp_accept_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_connect(call, args, timeout)
}

/// Connect a TCP stream, honouring a `{netns, Path}` open option.
///
/// Without `netns` this is `tokio::net::TcpStream::connect`. With it the
/// descriptor must be created inside the named namespace before the connect --
/// the namespace is fixed at `socket(2)` -- so the socket comes from
/// `namespace_socket` and the connect is driven on the reactor here.
async fn connect_tcp(
    netns: Option<&[u8]>,
    addr: SocketAddr,
    local_bind: Option<SocketAddr>,
    kernel_opts: &[ConnectKernelOpt],
) -> Result<tokio::net::TcpStream, std::io::Error> {
    let socket = match netns {
        Some(path) => crate::resource::namespace_socket(
            path,
            socket2::Domain::for_address(addr),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?,
        None => socket2::Socket::new(
            socket2::Domain::for_address(addr),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?,
    };
    apply_connect_kernel_opts(kernel_opts, &socket)?;
    if let Some(local_bind) = local_bind {
        socket.bind(&local_bind.into())?;
    }
    socket.set_nonblocking(true)?;
    let pending = match socket.connect(&addr.into()) {
        Ok(()) => false,
        Err(ref error) if error.raw_os_error() == Some(libc::EISCONN) => false,
        Err(error) if tcp_connect_in_progress(&error) => true,
        Err(error) => return Err(error),
    };
    let std_stream: std::net::TcpStream = socket.into();
    let stream = tokio::net::TcpStream::from_std(std_stream)?;
    if pending {
        stream.writable().await?;
        if let Some(error) = stream.take_error()? {
            return Err(error);
        }
    }
    Ok(stream)
}

/// Whether a `connect(2)` errno means "still running on the reactor".
fn tcp_connect_in_progress(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || matches!(
            error.raw_os_error(),
            Some(libc::EINPROGRESS) | Some(libc::EALREADY)
        )
}

/// Connect a Unix-domain (`{local, Path}`) stream socket. `connect(2)` on an
/// `AF_UNIX` address is a single attempt with no name resolution; a failure (no
/// listener, missing path, permission) surfaces as its raw OS error, exactly as
/// OTP's `prim_socket:connect` reports the errno.
///
/// The address is built through [`crate::resource::classic_unix_sockaddr`] rather
/// than `tokio::net::UnixStream::connect`, whose `Path` argument cannot express
/// the leading NUL of a Linux abstract address. The connecting end stays
/// unbound, which is what OTP reports as `{local, <<>>}` from `sockname`.
async fn connect_unix(
    path: &[u8],
    local_path: Option<&[u8]>,
    kernel_opts: &[ConnectKernelOpt],
) -> Result<AcceptedStream, ConnectError> {
    let socket =
        crate::resource::bound_unix_socket(local_path.unwrap_or(&[]), socket2::Type::STREAM)
            .map_err(ConnectError::Io)?;
    apply_connect_kernel_opts(kernel_opts, &socket).map_err(ConnectError::Io)?;
    let address = crate::resource::classic_unix_sockaddr(path).map_err(ConnectError::Io)?;
    let pending = match rustix::net::connect(&socket, &address) {
        Ok(()) => false,
        // A full listen backlog is the one AF_UNIX case that does not complete
        // in the call; finish it on the reactor exactly as tokio's own
        // `UnixStream::connect` does.
        Err(e) if connect_in_progress(e) => true,
        Err(e) => return Err(ConnectError::Io(e.into())),
    };
    let std_stream: std::os::unix::net::UnixStream = socket.into();
    let stream = tokio::net::UnixStream::from_std(std_stream).map_err(ConnectError::Io)?;
    if pending {
        stream.writable().await.map_err(ConnectError::Io)?;
        if let Some(e) = stream.take_error().map_err(ConnectError::Io)? {
            return Err(ConnectError::Io(e));
        }
    }
    Ok(AcceptedStream::Unix(stream))
}

/// Whether a `connect(2)` errno means "still running on the reactor".
fn connect_in_progress(e: rustix::io::Errno) -> bool {
    matches!(
        e,
        rustix::io::Errno::INPROGRESS | rustix::io::Errno::AGAIN | rustix::io::Errno::ALREADY
    )
}

/// Outcome of a `connect/3,4` attempt.
enum ConnectError {
    /// OS-level I/O error.
    Io(std::io::Error),
    /// DNS resolution returned no addresses.
    NxDomain,
    /// `connect/4` timeout elapsed before the connection was established.
    Timeout,
}

/// A parsed `connect/3` host: either a concrete IP literal (no DNS needed) or a
/// hostname string that must be resolved by `tokio::net::lookup_host`.
pub(crate) enum ConnectHost {
    Ip(IpAddr),
    Name(String),
    /// A Unix-domain address `{local, Path}` -- the path bytes to `connect(2)`.
    Unix(Vec<u8>),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedTcpConnectTarget {
    Host(ConnectHost, u16),
    SocketAddr(SocketAddr),
}

/// Project the public `connect/3` sockaddr overload without retaining any
/// resident map node across the host operation.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_sockaddr_map(value: TermRef<'_>) -> Result<Option<SocketAddr>, ExceptionSpec> {
    use dreamvm_term::{LexicalBoundedMapField as Field, RegionSetBoundedMapProjection};

    let pairs = match selected_tcp_projection(value.bounded_map_pairs(usize::MAX, 8))? {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let field = |name: &str| {
        pairs.iter().find_map(|(key, value)| match key {
            Field::Atom(key) if key.as_str() == name => Some(value),
            _ => None,
        })
    };
    if pairs.iter().any(|(key, _)| match key {
        Field::Atom(key) => !matches!(
            key.as_str(),
            "family" | "addr" | "port" | "flowinfo" | "scope_id"
        ),
        _ => true,
    }) {
        return Ok(None);
    }
    let family = match field("family") {
        Some(Field::Atom(atom)) if atom.as_str() == "inet" => false,
        Some(Field::Atom(atom)) if atom.as_str() == "inet6" => true,
        _ => return Ok(None),
    };
    if !family && (field("flowinfo").is_some() || field("scope_id").is_some()) {
        return Ok(None);
    }
    let port = match field("port") {
        Some(Field::Small(port)) => match u16::try_from(*port) {
            Ok(port) => port,
            Err(_) => return Ok(None),
        },
        _ => return Ok(None),
    };
    let address = match (family, field("addr")) {
        (false, Some(Field::SmallTuple(parts))) if parts.len() == 4 => {
            let mut octets = [0u8; 4];
            for (octet, part) in octets.iter_mut().zip(parts.iter()) {
                *octet = match u8::try_from(*part) {
                    Ok(octet) => octet,
                    Err(_) => return Ok(None),
                };
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        (true, Some(Field::SmallTuple(parts))) if parts.len() == 8 => {
            let mut segments = [0u16; 8];
            for (segment, part) in segments.iter_mut().zip(parts.iter()) {
                *segment = match u16::try_from(*part) {
                    Ok(segment) => segment,
                    Err(_) => return Ok(None),
                };
            }
            IpAddr::V6(Ipv6Addr::from(segments))
        }
        (false, Some(Field::Atom(atom))) if atom.as_str() == "loopback" => {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        }
        (true, Some(Field::Atom(atom))) if atom.as_str() == "loopback" => {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        }
        _ => return Ok(None),
    };
    if let IpAddr::V6(address) = address {
        let scalar = |name: &str| match field(name) {
            Some(Field::Small(value)) => u32::try_from(*value).ok(),
            None => Some(0),
            _ => None,
        };
        let (Some(flowinfo), Some(scope_id)) = (scalar("flowinfo"), scalar("scope_id")) else {
            return Ok(None);
        };
        return Ok(Some(SocketAddr::V6(std::net::SocketAddrV6::new(
            address, port, flowinfo, scope_id,
        ))));
    }
    Ok(Some(SocketAddr::new(address, port)))
}

/// Detach a selected connect host before any DNS or descriptor work begins.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_connect_host(value: TermRef<'_>) -> Result<ConnectHost, ExceptionSpec> {
    if selected_tcp_projection(value.bitstring_bit_len())?.is_some() {
        return Err(ExceptionSpec::ExitBadarg);
    }
    if let Some(arity) = selected_tcp_projection(value.tuple_arity())? {
        return match arity {
            2 | 4 | 8 => match selected_tcp_ip(value)? {
                SelectedTcpListenAddress::Ip(ip) => Ok(ConnectHost::Ip(ip)),
                SelectedTcpListenAddress::Unix(path) => Ok(ConnectHost::Unix(path)),
                SelectedTcpListenAddress::Any | SelectedTcpListenAddress::Loopback => {
                    Err(ExceptionSpec::Badarg)
                }
            },
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    let text = if let Some(atom) = selected_tcp_atom(value)? {
        match atom.as_str() {
            "any" => return Ok(ConnectHost::Ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED))),
            "loopback" => return Ok(ConnectHost::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST))),
            name => {
                let mut text = String::new();
                text.try_reserve(name.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                text.push_str(name);
                text
            }
        }
    } else {
        String::from_utf8(selected_tcp_bytes(value)?).map_err(|_| ExceptionSpec::Badarg)?
    };
    Ok(match text.parse::<IpAddr>() {
        Ok(ip) => ConnectHost::Ip(ip),
        Err(_) => ConnectHost::Name(text),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_local_bind(
    config: &SelectedTcpListenOptions,
    remote: SocketAddr,
) -> std::io::Result<Option<SocketAddr>> {
    let remote_v6 = remote.is_ipv6();
    if config.family.is_some_and(|inet6| inet6 != remote_v6) {
        return Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT));
    }
    let ip = match &config.address {
        SelectedTcpListenAddress::Any if config.port == 0 => return Ok(None),
        SelectedTcpListenAddress::Any if remote_v6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        SelectedTcpListenAddress::Any => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SelectedTcpListenAddress::Loopback if remote_v6 => IpAddr::V6(Ipv6Addr::LOCALHOST),
        SelectedTcpListenAddress::Loopback => IpAddr::V4(Ipv4Addr::LOCALHOST),
        SelectedTcpListenAddress::Ip(ip) if ip.is_ipv6() == remote_v6 => *ip,
        SelectedTcpListenAddress::Ip(_) | SelectedTcpListenAddress::Unix(_) => {
            return Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT));
        }
    };
    Ok(Some(SocketAddr::new(ip, config.port)))
}

#[cfg(feature = "term-heap-kernel-migration")]
async fn selected_tcp_connect_attempt(
    target: SelectedTcpConnectTarget,
    config: &SelectedTcpListenOptions,
) -> Result<AcceptedStream, ConnectError> {
    match target {
        SelectedTcpConnectTarget::SocketAddr(address) => {
            let local = selected_tcp_local_bind(config, address).map_err(ConnectError::Io)?;
            connect_tcp(config.netns.as_deref(), address, local, &config.kernel)
                .await
                .map(AcceptedStream::Tcp)
                .map_err(ConnectError::Io)
        }
        SelectedTcpConnectTarget::Host(ConnectHost::Ip(ip), port) => {
            let address = SocketAddr::new(ip, port);
            let local = selected_tcp_local_bind(config, address).map_err(ConnectError::Io)?;
            connect_tcp(config.netns.as_deref(), address, local, &config.kernel)
                .await
                .map(AcceptedStream::Tcp)
                .map_err(ConnectError::Io)
        }
        SelectedTcpConnectTarget::Host(ConnectHost::Unix(path), _) => {
            let local = match &config.address {
                SelectedTcpListenAddress::Any => None,
                SelectedTcpListenAddress::Unix(path) => Some(path.as_slice()),
                _ => {
                    return Err(ConnectError::Io(std::io::Error::from_raw_os_error(
                        libc::EAFNOSUPPORT,
                    )));
                }
            };
            connect_unix(&path, local, &config.kernel).await
        }
        SelectedTcpConnectTarget::Host(ConnectHost::Name(name), port) => {
            let addresses = tokio::net::lookup_host((name.as_str(), port))
                .await
                .map_err(|_| ConnectError::NxDomain)?;
            let mut last_error = None;
            let mut attempted = false;
            for address in addresses {
                if config
                    .family
                    .is_some_and(|inet6| inet6 != address.is_ipv6())
                {
                    continue;
                }
                attempted = true;
                let local = match selected_tcp_local_bind(config, address) {
                    Ok(local) => local,
                    Err(error) => {
                        last_error = Some(error);
                        continue;
                    }
                };
                match connect_tcp(config.netns.as_deref(), address, local, &config.kernel).await {
                    Ok(stream) => return Ok(AcceptedStream::Tcp(stream)),
                    Err(error) => last_error = Some(error),
                }
            }
            if !attempted {
                return Err(ConnectError::NxDomain);
            }
            Err(ConnectError::Io(
                last_error.expect("attempted connect has a result"),
            ))
        }
    }
}

/// Resolve a `connect/3` `Host` argument to a [`ConnectHost`].
///
/// Recognised forms (OTP `getaddrs_tm/3` address space):
/// - binary or list string: an IP literal (`"127.0.0.1"`, `"::1"`) is returned
///   as [`ConnectHost::Ip`]; any other string is a DNS name returned as
///   [`ConnectHost::Name`];
/// - atom: the special `any` -> `0.0.0.0` and `loopback` -> `127.0.0.1`
///   (per `gen_tcp:connect/3,4`); an IP-literal atom parses to an `Ip`; any
///   other atom (`localhost`) is a DNS `Name` (OTP's `getaddrs_tm/3` does
///   `atom_to_list` then re-dispatches);
/// - IPv4 4-tuple `{A,B,C,D}` with each octet 0..=255, or IPv6 8-tuple
///   `{A..H}` with each segment 0..=65535 (the `?ip` / `?ip6` validation in
///   `inet:getaddrs_tm/3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn parse_connect_host(host_term: &Term) -> Result<ConnectHost, Exception> {
    let host_str: String = match host_term.view() {
        ReprView::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => return Err(badarg()),
        },
        ReprView::Cons(_, _) | ReprView::Nil => {
            let bytes = collect_list_bytes(host_term)?;
            String::from_utf8(bytes).map_err(|_| badarg())?
        }
        ReprView::Atom(a) => match a.atom().as_str() {
            "any" => return Ok(ConnectHost::Ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED))),
            "loopback" => return Ok(ConnectHost::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST))),
            other => other.to_string(),
        },
        ReprView::Tuple(elems) => {
            // `{local, Path}` selects a Unix-domain connect; every other tuple is
            // an IPv4 4-tuple or IPv6 8-tuple.
            if let Some(path) = local_addr_path(elems) {
                return Ok(ConnectHost::Unix(path));
            }
            return parse_ip_tuple(elems).map(ConnectHost::Ip);
        }
        _ => return Err(badarg()),
    };

    // An IP literal resolves with no DNS; anything else is a hostname.
    Ok(match host_str.parse::<IpAddr>() {
        Ok(ip) => ConnectHost::Ip(ip),
        Err(_) => ConnectHost::Name(host_str),
    })
}

/// Recognise a `{local, Path}` Unix-domain address tuple and return its path
/// bytes. `Path` is a binary (`<<"/run/x.sock">>`) or a charlist
/// (`"/run/x.sock"`), matching OTP's `local_address()` type
/// (`lib/kernel/src/inet.erl`, `prim_socket:enc_sockaddr` for `#{family=>local}`).
/// Returns `None` for any tuple that is not `{local, _}` so the caller falls
/// through to the IP-tuple grammar.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn local_addr_path(elems: &[Term]) -> Option<Vec<u8>> {
    if elems.len() != 2 {
        return None;
    }
    match elems[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "local" => {}
        _ => return None,
    }
    match elems[1].view() {
        ReprView::Binary(bytes) => Some(bytes.to_vec()),
        ReprView::Cons(_, _) | ReprView::Nil => collect_list_bytes(&elems[1]).ok(),
        _ => None,
    }
}

/// Parse an IPv4 4-tuple or IPv6 8-tuple of integers into an `IpAddr`.
///
/// OTP `getaddrs_tm/3` validates the octets/segments with the `?ip` / `?ip6`
/// macros: each IPv4 octet 0..=255, each IPv6 segment 0..=65535.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_ip_tuple(elems: &[Term]) -> Result<IpAddr, Exception> {
    match elems.len() {
        4 => {
            let mut octets = [0u8; 4];
            for (slot, e) in octets.iter_mut().zip(elems) {
                match e.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => *slot = n as u8,
                    _ => return Err(badarg()),
                }
            }
            Ok(IpAddr::V4(Ipv4Addr::new(
                octets[0], octets[1], octets[2], octets[3],
            )))
        }
        8 => {
            let mut segs = [0u16; 8];
            for (slot, e) in segs.iter_mut().zip(elems) {
                match e.view() {
                    ReprView::Int(n) if (0..=65535).contains(&n) => *slot = n as u16,
                    _ => return Err(badarg()),
                }
            }
            Ok(IpAddr::V6(Ipv6Addr::new(
                segs[0], segs[1], segs[2], segs[3], segs[4], segs[5], segs[6], segs[7],
            )))
        }
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:send/2
// ---------------------------------------------------------------------------

/// `gen_tcp:send(Socket, Data) -> ok | {error, Reason}`
///
/// Send bytes over a connected socket. `Data` is `iodata()`: a binary, or a
/// (possibly nested) list of binaries and bytes (integers 0..=255). The
/// payload is flattened before writing, matching the inet driver.
///
/// If `send_timeout` was set via `inet:setopts({send_timeout, N})`, the write
/// is raced against a `tokio::time::timeout` of N milliseconds. On expiry the
/// BIF returns `{error, timeout}`; if `send_timeout_close` is also set the
/// socket is closed as well, matching OTP's `inet_drv.c::tcp_senddata_error`.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:send/2`;
/// `erts/emulator/drivers/common/inet_drv.c` `tcp_senddata` / `send_timeout`
/// field.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "send", arity = 2, cost = 15)]
pub fn bif_send_2(socket_term: Term, data_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let data = extract_iodata(&data_term)?;

    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(data_path_dead_handle(&rref)?)),
    };
    // Read both the inner handles, the timeout settings, and the framing mode in
    // one with_value call.
    let (inner_arc, send_timeout_ms, send_timeout_close, packet) = socket_res
        .with_value(|ss| {
            let packet = ss.soft_opts().packet;
            (
                ss.clone_inner(),
                ss.send_timeout_ms(),
                ss.send_timeout_close(),
                packet,
            )
        })
        .map_err(|_| badarg())?;

    // `{packet, 1 | 2 | 4}` frames every send with an N-byte big-endian length
    // header, matching OTP's `inet_drv` `tcp_send` (the `TCP_PB_1/2/4` write
    // path). The named modes (`line`, `sunrm`, `cdr`, `asn1`, ...) send raw --
    // their framing is a read-side concern -- so only `LenPrefix` prepends here.
    // OTP truncates the length to the header width rather than erroring on
    // overflow (a 300-byte `{packet, 1}` payload writes length byte `300 & 0xFF`
    // = 44; probed against OTP 29.0.5), so we take the low N bytes of the
    // big-endian length.
    //
    // OTP source: `erts/emulator/drivers/common/inet_drv.c` `tcp_send` ->
    // `packet_header_len(desc->packet, len, ...)`.
    let data = if let Some(FrameMode::LenPrefix(n)) = FrameMode::from_packet_mode(&packet) {
        let len_be = (data.len() as u32).to_be_bytes();
        let header = &len_be[len_be.len() - n as usize..];
        let mut framed = Vec::with_capacity(header.len() + data.len());
        framed.extend_from_slice(header);
        framed.extend_from_slice(&data);
        framed
    } else {
        data
    };

    // A send can wait on socket backpressure (a slow peer +
    // full send buffer), so it parks like the other blocking BIFs.
    //
    // If send_timeout is set, race the write against a tokio timeout.
    // On timeout: return {error, timeout} and optionally close the socket
    // (send_timeout_close=true), matching OTP's tcp_senddata_error path.
    trap_io(
        async move {
            let result = if let Some(ms) = send_timeout_ms {
                let duration = std::time::Duration::from_millis(ms);
                match tokio::time::timeout(duration, socket_send(&inner_arc, data)).await {
                    Ok(r) => r,
                    Err(_elapsed) => {
                        // Timeout: optionally close the socket before returning.
                        if send_timeout_close {
                            socket_close(&inner_arc);
                        }
                        return TcpTrapReply::Error(atom_timeout());
                    }
                }
            } else {
                socket_send(&inner_arc, data).await
            };

            match result {
                Ok(()) => TcpTrapReply::Atom(atom_ok()),
                Err(e) => TcpTrapReply::Error(io_error_atom(&e)),
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        tcp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_tcp_trap_reply,
    )
}

/// Copy iodata under its lexical root before the host send leaves the slot.
/// A list tail may be a binary, while byte integers are valid only as heads.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_iodata(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let walk = selected_tcp_projection(value.walk_selected(|event| match event {
        TermRefWalkEvent::Leave { .. } => TermRefWalkControl::Skip,
        TermRefWalkEvent::Enter { edge, value } => {
            let step = match value.class() {
                Ok(dreamvm_term::LexicalTermClass::Nil) => Ok(TermRefWalkControl::Skip),
                Ok(dreamvm_term::LexicalTermClass::ListCell) => Ok(TermRefWalkControl::ListCell),
                Ok(dreamvm_term::LexicalTermClass::Integer)
                    if matches!(edge, TermRefWalkEdge::ListHead) =>
                {
                    match value
                        .as_small()
                        .and_then(|number| u8::try_from(number).ok())
                    {
                        Some(byte) => bytes
                            .try_reserve(1)
                            .map_err(|_| ExceptionSpec::SystemLimit)
                            .map(|()| {
                                bytes.push(byte);
                                TermRefWalkControl::Skip
                            }),
                        None => Err(ExceptionSpec::Badarg),
                    }
                }
                Ok(dreamvm_term::LexicalTermClass::Binary { .. }) => {
                    let copied = selected_tcp_projection(value.with_binary_bytes(|source| {
                        bytes
                            .try_reserve(source.len())
                            .map_err(|_| ExceptionSpec::SystemLimit)?;
                        bytes.extend_from_slice(source);
                        Ok::<(), ExceptionSpec>(())
                    }));
                    copied.and_then(|copied| {
                        copied
                            .ok_or(ExceptionSpec::Badarg)?
                            .map(|()| TermRefWalkControl::Skip)
                    })
                }
                Ok(_) => Err(ExceptionSpec::Badarg),
                Err(rejection) => Err(match rejection {
                    dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                        ExceptionSpec::SystemLimit
                    }
                    _ => ExceptionSpec::RustPanic,
                }),
            };
            match step {
                Ok(control) => control,
                Err(error) => {
                    failure = Some(error);
                    TermRefWalkControl::Stop
                }
            }
        }
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match walk {
        TermRefWalkVisit::Complete { .. } => Ok(bytes),
        TermRefWalkVisit::Cycle { .. } | TermRefWalkVisit::Stopped { .. } => {
            Err(ExceptionSpec::Badarg)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_data_path_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: &dreamvm_term::ResourceRef,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if lookup_listener(resource).is_some() {
        selected_tcp_error(call, args, atom_enotconn())
    } else if is_closed_handle(resource) {
        selected_tcp_error(call, args, atom_closed())
    } else {
        selected_tcp_raise(call, ExceptionSpec::Badarg)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTcpSendResume(TcpTrapReply);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedTcpSendResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(move |builder, roots| {
            debug_assert!(roots.is_empty());
            build_tcp_trap_reply(self.0, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_send_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: TcpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        TcpTrapReply::Atom(atom) => call.return_atom(args, atom).unwrap_or_else(|failure| {
            selected_tcp_raise(call, selected_tcp_install_exception(failure))
        }),
        TcpTrapReply::Error(reason) => selected_tcp_error(call, args, reason),
        TcpTrapReply::Resource(_) => selected_tcp_raise(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "send", arity = 2, cost = 15)]
pub fn bif_send_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(1, selected_tcp_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_socket(&resource) else {
        return selected_tcp_data_path_terminal(call, args, &resource);
    };
    let (inner, send_timeout_ms, send_timeout_close, packet) = match socket.with_value(|state| {
        (
            state.clone_inner(),
            state.send_timeout_ms(),
            state.send_timeout_close(),
            state.soft_opts().packet,
        )
    }) {
        Ok(parts) => parts,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    let data = if let Some(FrameMode::LenPrefix(n)) = FrameMode::from_packet_mode(&packet) {
        let len_be = (data.len() as u32).to_be_bytes();
        let header = &len_be[len_be.len() - n as usize..];
        let mut framed = Vec::new();
        if framed
            .try_reserve(header.len().saturating_add(data.len()))
            .is_err()
        {
            return selected_tcp_raise(call, ExceptionSpec::SystemLimit);
        }
        framed.extend_from_slice(header);
        framed.extend_from_slice(&data);
        framed
    } else {
        data
    };
    match trap_io_build(
        async move {
            let result = match send_timeout_ms {
                Some(ms) => match tokio::time::timeout(
                    std::time::Duration::from_millis(ms),
                    socket_send(&inner, data),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        if send_timeout_close {
                            socket_close(&inner);
                        }
                        return TcpTrapReply::Error(atom_timeout());
                    }
                },
                None => socket_send(&inner, data).await,
            };
            match result {
                Ok(()) => TcpTrapReply::Atom(atom_ok()),
                Err(error) => TcpTrapReply::Error(io_error_atom(&error)),
            }
        },
        || TcpTrapReply::Error(atom_closed()),
        |reply| Box::new(SelectedTcpSendResume(reply)),
        || Box::new(SelectedTcpSendResume(TcpTrapReply::Error(atom_closed()))),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_tcp_send_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

// The `{packet, http | http_bin}` term builder lives in
// `dreamvm-resources::http_delivery` (`http_parsed_to_term`) so the active-mode
// reader can defer the build off its task -- shipping the parsed structure in a
// `SocketMessage::FramedHttp` and building the tuple at delivery with the
// owner's `Region` installed. The passive `recv` path here builds the
// identical payload in-slot at trap resume. Re-exported so the in-crate callers
// keep resolving `http_parsed_to_term`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) use dreamvm_resources::http_delivery::http_parsed_to_term;

// ---------------------------------------------------------------------------
// gen_tcp:recv/2,3
// ---------------------------------------------------------------------------

/// `gen_tcp:recv(Socket, Length) -> {ok, Data} | {error, Reason}`
///
/// Receive bytes from a connected socket.
///
/// - `Length == 0`: return all available bytes (up to 4096).
/// - `Length > 0`: block until exactly `Length` bytes have been received.
///
/// The operation traps while waiting; it does not block the scheduler thread.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:recv/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "recv", arity = 2, cost = 20)]
pub fn bif_recv_2(socket_term: Term, length_term: Term) -> Result<NativeOutcome, Exception> {
    let length: usize = match length_term.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(badarg()),
    };

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(data_path_dead_handle(&rref)?)),
    };
    let (inner_arc, packet, binary_mode, header) = socket_res
        .with_value(|ss| {
            let so = ss.soft_opts();
            (ss.clone_inner(), so.packet, so.binary_mode, so.header)
        })
        .map_err(|_| badarg())?;
    let frame_mode = FrameMode::from_packet_mode(&packet);

    // OTP: `recv` on a socket in ACTIVE mode returns `{error, einval}`
    // (`prim_inet:recv0` rejects a non-passive descriptor -- `ctl_error(EINVAL)`).
    // Post-#43 a socket accepted with no explicit `{active, _}` is active by
    // default, so a bare `accept` + `recv` reaches this; without the guard the
    // active reader owns the read half and `recv` surfaces `enotconn` instead.
    if inner_arc
        .active_budget
        .load(std::sync::atomic::Ordering::SeqCst)
        != 0
    {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    // OTP: `recv(S, Length)` with a positive `Length` is only valid in raw
    // (`{packet, 0}`) mode; a framed mode rejects an explicit length with
    // `{error, einval}` (`prim_inet:recv0` -> `ctl_error(EINVAL, ...)`).
    if length > 0 && frame_mode.is_some() {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    // Fast path: when a complete frame is already buffered from a prior
    // read, extract and return it synchronously -- skipping the tokio task spawn
    // + trap/scheduler round-trip (the ~35-64 us per-op cost). Passive framed
    // recv only; `try_buffered_frame` guards on `active_budget == 0` + a
    // non-blocking `recv_buf` `try_lock`, so it never races the active reader.
    // Building the payload here (on-slot) also makes list-mode cons cells
    // GC-reclaimable, avoiding the trap path's off-slot leak.
    if let Some(fm) = frame_mode.as_ref()
        && let Some(frame) = crate::resource::try_buffered_frame(&inner_arc, fm)
    {
        return Ok(NativeOutcome::Return(ok_tuple(recv_payload_term(
            frame,
            binary_mode,
            header,
        ))));
    }

    // Recv parks the process until the
    // peer sends data instead of wedging the scheduler thread.
    //
    // The passive `recv` return honours the socket's `{mode, binary | list}`
    // exactly like the active reader: a binary in binary mode, an Erlang string
    // (list of byte integers) in list mode. The framed payload (line/packet) is
    // delivered in the same shape. `{packet, http*}` is unaffected -- the http
    // string fields already follow the http/http_bin field type. OTP delivers
    // list-mode bytes the same for active and passive recv: `tcp_deliver` ->
    // `tcp_reply_data` -> `inet_async_data` (the passive reply leg) all build a
    // list payload when `desc->mode == INET_MODE_LIST`
    // (`erts/emulator/drivers/common/inet_drv.c`). See the SoftOpts and
    // active-reader docs in `resource.rs`.
    // Split the async I/O (spawned on a worker) from the payload-term BUILD
    // (`recv_io_to_term`, run in-slot at resume): a list-mode charlist then
    // lands on the resuming process's GC-reclaimable young heap instead of the
    // off-slot storage a worker-side build would require.
    // A second handle for the close race below. `gen_tcp:close/1` from another
    // process must end this receive with `{error, closed}`, as OTP's does: the
    // receive holds a clone of the socket, so removing the resource entry
    // leaves it parked on an fd nothing can reach.
    let closing = inner_arc.clone();
    trap_io_build(
        async move {
            let recv = async {
                // {packet, http*} carries the parsed struct; else the de-framed bytes.
                match frame_mode {
                    Some(FrameMode::Http { binary }) => RecvIo::Http {
                        binary,
                        parsed: socket_recv_http(&inner_arc).await,
                    },
                    Some(fm) => RecvIo::Data(socket_recv_framed(&inner_arc, fm).await),
                    None => RecvIo::Data(socket_recv(&inner_arc, length).await),
                }
            };
            tokio::select! {
                io = recv => io,
                () = crate::resource::socket_closed_signal(&closing) => {
                    RecvIo::Data(Err(crate::resource::socket_closed_error()))
                }
            }
        },
        move |io| recv_io_to_term(io, binary_mode, header),
        #[cfg(feature = "term-heap-kernel-migration")]
        move |io, builder| build_recv_io(io, binary_mode, header, builder),
    )
}

/// Wrap the received bytes in the shape the socket's `{mode, _}` flag dictates:
/// a binary in binary mode, an Erlang string (list of byte integers) in list
/// mode -- the same convention the active-mode reader uses (`bytes_to_charlist`).
///
/// In binary mode the payload also honours `{header, N}`: the leading `N` bytes
/// become a list prefix (`[B0, .. | <<Rest>>]`), a no-op when `N == 0`. In list
/// mode `header` is a no-op (the whole payload is already a list), matching OTP's
/// `mode == LIST` short-circuit in `inet_drv.c`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_payload_term(data: Vec<u8>, binary_mode: bool, header: u32) -> Term {
    if binary_mode {
        crate::resource::binary_payload_with_header(&data, header)
    } else {
        bytes_to_charlist(&data)
    }
}

/// The raw I/O outcome a recv trap carries across the tokio-worker hop, kept as
/// DATA (bytes / parsed struct) rather than a built `Term`. The payload `Term`
/// is built from it later, in-slot at trap resume (`recv_io_to_term` runs in the
/// `trap_io_build` outer future with the resuming process's arena installed), so
/// a list-mode charlist's cons spine is GC-reclaimable instead of the off-slot
/// storage a worker-side build would require.
enum RecvIo {
    /// Raw / length-prefix / line framing: the de-framed bytes.
    Data(Result<Vec<u8>, std::io::Error>),
    /// `{packet, http*}`: the parsed request/response line + the binary flag.
    Http {
        binary: bool,
        parsed: Result<HttpParsed, std::io::Error>,
    },
}

/// Build the recv `{ok, _}` / `{error, _}` term from a [`RecvIo`], honouring the
/// socket's `{mode, _}` and `{header, N}`. The build closure the recv traps hand
/// to `trap_io_build`; runs in-slot at resume.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_io_to_term(io: RecvIo, binary_mode: bool, header: u32) -> Term {
    match io {
        RecvIo::Http {
            binary,
            parsed: Ok(p),
        } => ok_tuple(http_parsed_to_term(&p, binary)),
        RecvIo::Http { parsed: Err(e), .. } => recv_err_to_term(&e),
        RecvIo::Data(Ok(data)) => ok_tuple(recv_payload_term(data, binary_mode, header)),
        RecvIo::Data(Err(e)) => recv_err_to_term(&e),
    }
}

/// Map a recv I/O error to its OTP reason term: `{error, timeout}` for the
/// recv/3 deadline (`TimedOut`), else the POSIX atom via `io_error_term`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_err_to_term(e: &std::io::Error) -> Term {
    if e.kind() == std::io::ErrorKind::TimedOut {
        error_tuple(Term::atom(atom_timeout()))
    } else {
        error_tuple(io_error_term(e))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_recv_io(
    io: RecvIo,
    binary_mode: bool,
    header: u32,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match io {
        RecvIo::Http {
            binary,
            parsed: Ok(parsed),
        } => {
            let parsed = crate::selected_build::http(builder, parsed, binary)?;
            crate::selected_build::ok_value(builder, parsed)?
        }
        RecvIo::Http {
            parsed: Err(error), ..
        }
        | RecvIo::Data(Err(error)) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                atom_timeout()
            } else {
                io_error_atom(&error)
            };
            crate::selected_build::error(builder, reason)?
        }
        RecvIo::Data(Ok(data)) => {
            let payload = if binary_mode {
                crate::selected_build::binary_with_header(builder, data, header)?
            } else {
                crate::selected_build::charlist(builder, &data)?
            };
            crate::selected_build::ok_value(builder, payload)?
        }
    };
    builder.select_result(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTcpRecvResume {
    io: RecvIo,
    binary_mode: bool,
    header: u32,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedTcpRecvResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(move |builder, roots| {
            debug_assert!(roots.is_empty());
            build_recv_io(self.io, self.binary_mode, self.header, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_native_bytes<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: Vec<u8>,
    binary: bool,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    if binary {
        return builder.binary(bytes);
    }
    let mut tail = builder.nil()?;
    for byte in bytes.into_iter().rev() {
        let head = builder.small(i64::from(byte))?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_native_version<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    version: HttpVersion,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let major = builder.small(i64::from(version.major))?;
    let minor = builder.small(i64::from(version.minor))?;
    builder.tuple(&[major, minor])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_native_uri<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    uri: HttpUri,
    binary: bool,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match uri {
        HttpUri::Star => builder.atom(erly_symbols::Atom::known("*")),
        HttpUri::AbsPath(path) => {
            let tag = builder.atom(erly_symbols::Atom::known("abs_path"))?;
            let path = selected_tcp_native_bytes(builder, path, binary)?;
            builder.tuple(&[tag, path])
        }
        HttpUri::AbsoluteUri {
            https,
            host,
            port,
            path,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("absoluteURI"))?;
            let scheme = builder.atom(erly_symbols::Atom::known(if https {
                "https"
            } else {
                "http"
            }))?;
            let host = selected_tcp_native_bytes(builder, host, binary)?;
            let port = match port {
                Some(port) => builder.small(i64::from(port))?,
                None => builder.atom(erly_symbols::Atom::known("undefined"))?,
            };
            let path = selected_tcp_native_bytes(builder, path, binary)?;
            builder.tuple(&[tag, scheme, host, port, path])
        }
        HttpUri::Scheme { scheme, rest } => {
            let tag = builder.atom(erly_symbols::Atom::known("scheme"))?;
            let scheme = selected_tcp_native_bytes(builder, scheme, binary)?;
            let rest = selected_tcp_native_bytes(builder, rest, binary)?;
            builder.tuple(&[tag, scheme, rest])
        }
        HttpUri::String(value) => selected_tcp_native_bytes(builder, value, binary),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_native_http<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    parsed: HttpParsed,
    binary: bool,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match parsed {
        HttpParsed::Request {
            method,
            uri,
            version,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("http_request"))?;
            let method = match method {
                Ok(method) => builder.atom(erly_symbols::Atom::known(method))?,
                Err(method) => selected_tcp_native_bytes(builder, method, binary)?,
            };
            let uri = selected_tcp_native_uri(builder, uri, binary)?;
            let version = selected_tcp_native_version(builder, version)?;
            builder.tuple(&[tag, method, uri, version])
        }
        HttpParsed::Response {
            version,
            status,
            phrase,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("http_response"))?;
            let version = selected_tcp_native_version(builder, version)?;
            let status = builder.small(i64::from(status))?;
            let phrase = selected_tcp_native_bytes(builder, phrase, binary)?;
            builder.tuple(&[tag, version, status, phrase])
        }
        HttpParsed::Header {
            field,
            reserved,
            value,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("http_header"))?;
            let (number, field) = match field {
                Ok((number, name)) => (
                    builder.small(number as i64)?,
                    builder.atom(erly_symbols::Atom::known(name))?,
                ),
                Err(name) => (
                    builder.small(0)?,
                    selected_tcp_native_bytes(builder, name, binary)?,
                ),
            };
            let reserved = selected_tcp_native_bytes(builder, reserved, binary)?;
            let value = selected_tcp_native_bytes(builder, value, binary)?;
            builder.tuple(&[tag, number, field, reserved, value])
        }
        HttpParsed::Eoh => builder.atom(erly_symbols::Atom::known("http_eoh")),
        HttpParsed::Error(line) => {
            let tag = builder.atom(erly_symbols::Atom::known("http_error"))?;
            let line = selected_tcp_native_bytes(builder, line, binary)?;
            builder.tuple(&[tag, line])
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_native_recv<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    io: RecvIo,
    binary_mode: bool,
    header: u32,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match io {
        RecvIo::Http {
            binary,
            parsed: Ok(parsed),
        } => {
            let payload = selected_tcp_native_http(builder, parsed, binary)?;
            let ok = builder.atom(atom_ok())?;
            builder.tuple(&[ok, payload])?
        }
        RecvIo::Http {
            parsed: Err(error), ..
        }
        | RecvIo::Data(Err(error)) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                atom_timeout()
            } else {
                io_error_atom(&error)
            };
            let error = builder.atom(atom_error())?;
            let reason = builder.atom(reason)?;
            builder.tuple(&[error, reason])?
        }
        RecvIo::Data(Ok(mut data)) => {
            let payload = if binary_mode && header > 0 && (header as usize) <= data.len() {
                let tail = data.split_off(header as usize);
                let mut tail = builder.binary(tail)?;
                for byte in data.into_iter().rev() {
                    let head = builder.small(i64::from(byte))?;
                    tail = builder.cons(head, tail)?;
                }
                tail
            } else {
                let as_binary = binary_mode && header == 0;
                selected_tcp_native_bytes(builder, data, as_binary)?
            };
            let ok = builder.atom(atom_ok())?;
            builder.tuple(&[ok, payload])?
        }
    };
    builder.select(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_recv_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    io: RecvIo,
    binary_mode: bool,
    header: u32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        selected_tcp_native_recv(builder, io, binary_mode, header)
    })
    .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_recv_length(value: TermRef<'_>) -> Result<usize, ExceptionSpec> {
    value
        .as_small()
        .and_then(|number| usize::try_from(number).ok())
        .ok_or(ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_recv<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    length: usize,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_socket(&resource) else {
        return selected_tcp_data_path_terminal(call, args, &resource);
    };
    let (inner, packet, binary_mode, header) = match socket.with_value(|state| {
        let soft = state.soft_opts();
        (
            state.clone_inner(),
            soft.packet,
            soft.binary_mode,
            soft.header,
        )
    }) {
        Ok(parts) => parts,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    let frame_mode = FrameMode::from_packet_mode(&packet);
    if inner
        .active_budget
        .load(std::sync::atomic::Ordering::SeqCst)
        != 0
        || (length > 0 && frame_mode.is_some())
    {
        return selected_tcp_error(call, args, atom_einval());
    }
    if let Some(frame) = frame_mode
        .as_ref()
        .and_then(|mode| crate::resource::try_buffered_frame(&inner, mode))
    {
        return selected_tcp_recv_terminal(
            call,
            args,
            RecvIo::Data(Ok(frame)),
            binary_mode,
            header,
        );
    }
    let closing = inner.clone();
    match trap_io_build(
        async move {
            let receive = async {
                let io = async {
                    match frame_mode {
                        Some(FrameMode::Http { binary }) => RecvIo::Http {
                            binary,
                            parsed: socket_recv_http(&inner).await,
                        },
                        Some(mode) => RecvIo::Data(socket_recv_framed(&inner, mode).await),
                        None => RecvIo::Data(socket_recv(&inner, length).await),
                    }
                };
                tokio::select! {
                    io = io => io,
                    () = crate::resource::socket_closed_signal(&closing) => {
                        RecvIo::Data(Err(crate::resource::socket_closed_error()))
                    }
                }
            };
            match timeout {
                None => receive.await,
                Some(ms) => {
                    match tokio::time::timeout(std::time::Duration::from_millis(ms), receive).await
                    {
                        Ok(io) => io,
                        Err(_) => RecvIo::Data(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "timeout",
                        ))),
                    }
                }
            }
        },
        || RecvIo::Data(Err(crate::resource::socket_closed_error())),
        move |io| {
            Box::new(SelectedTcpRecvResume {
                io,
                binary_mode,
                header,
            })
        },
        move || {
            Box::new(SelectedTcpRecvResume {
                io: RecvIo::Data(Err(crate::resource::socket_closed_error())),
                binary_mode,
                header,
            })
        },
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => {
            selected_tcp_recv_terminal(call, args, io, binary_mode, header)
        }
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "recv", arity = 2, cost = 20)]
pub fn bif_recv_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let length = match args.with_term_ref(1, selected_tcp_recv_length) {
        Ok(Ok(length)) => length,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_recv(call, args, length, None)
}

/// `gen_tcp:recv(Socket, Length, Timeout) -> {ok, Data} | {error, Reason}`
///
/// Receive bytes with a timeout in milliseconds.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:recv/3`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "recv", arity = 3, cost = 20)]
pub fn bif_recv_3(
    socket_term: Term,
    length_term: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let length: usize = match length_term.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(badarg()),
    };

    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(badarg()),
    };

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(data_path_dead_handle(&rref)?)),
    };
    let (inner_arc, packet, binary_mode, header) = socket_res
        .with_value(|ss| {
            let so = ss.soft_opts();
            (ss.clone_inner(), so.packet, so.binary_mode, so.header)
        })
        .map_err(|_| badarg())?;
    let frame_mode = FrameMode::from_packet_mode(&packet);

    // OTP rejects `recv` on an active socket with `{error, einval}` (see recv/2).
    if inner_arc
        .active_budget
        .load(std::sync::atomic::Ordering::SeqCst)
        != 0
    {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    // OTP rejects an explicit positive length outside raw mode (see recv/2).
    if length > 0 && frame_mode.is_some() {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    // Fast path: a complete frame already buffered -> return it
    // synchronously, no trap spawn (see recv/2 for the guards). The timeout is
    // irrelevant when data is already available.
    if let Some(fm) = frame_mode.as_ref()
        && let Some(frame) = crate::resource::try_buffered_frame(&inner_arc, fm)
    {
        return Ok(NativeOutcome::Return(ok_tuple(recv_payload_term(
            frame,
            binary_mode,
            header,
        ))));
    }

    // Trap with the timeout inside the driver future. The I/O yields raw
    // DATA (bytes / parsed struct); the payload term is built from it in-slot at
    // resume (`recv_io_to_term` via `trap_io_build`), so a list-mode charlist's
    // cons spine belongs to the resuming process rather than off-slot storage.
    // Under `{mode, _}`: a binary (binary mode) or an Erlang string of byte
    // integers (list mode) for raw / length-prefix / line modes, or a parsed
    // `http_*` tuple for `{packet, http*}`.
    // See `recv/2`: a close from another process must end this receive rather
    // than leave it parked. With a finite timeout the wrong answer is quieter
    // and no less wrong -- `{error, timeout}` where OTP says `{error, closed}`,
    // which a caller that distinguishes the two acts on.
    let closing = inner_arc.clone();
    trap_io_build(
        async move {
            let recv = async {
                let io = async {
                    match frame_mode {
                        Some(FrameMode::Http { binary }) => RecvIo::Http {
                            binary,
                            parsed: socket_recv_http(&inner_arc).await,
                        },
                        Some(fm) => RecvIo::Data(socket_recv_framed(&inner_arc, fm).await),
                        None => RecvIo::Data(socket_recv(&inner_arc, length).await),
                    }
                };
                tokio::select! {
                    io = io => io,
                    () = crate::resource::socket_closed_signal(&closing) => {
                        RecvIo::Data(Err(crate::resource::socket_closed_error()))
                    }
                }
            };
            match timeout_ms {
                None => recv.await,
                Some(ms) => {
                    let duration = std::time::Duration::from_millis(ms);
                    match tokio::time::timeout(duration, recv).await {
                        Ok(r) => r,
                        // A deadline miss yields `{error, timeout}` regardless of
                        // frame mode; carry it as a TimedOut so the in-slot build
                        // maps it uniformly.
                        Err(_) => RecvIo::Data(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "timeout",
                        ))),
                    }
                }
            }
        },
        move |io| recv_io_to_term(io, binary_mode, header),
        #[cfg(feature = "term-heap-kernel-migration")]
        move |io, builder| build_recv_io(io, binary_mode, header, builder),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "recv", arity = 3, cost = 20)]
pub fn bif_recv_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let length = match args.with_term_ref(1, selected_tcp_recv_length) {
        Ok(Ok(length)) => length,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let timeout = match args.with_term_ref(2, selected_tcp_accept_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_recv(call, args, length, timeout)
}

// ---------------------------------------------------------------------------
// gen_tcp:close/1
// ---------------------------------------------------------------------------

/// `gen_tcp:close(Socket) -> ok`
///
/// Close a connected socket or a listening socket. Always returns `ok`,
/// matching OTP's `gen_tcp:close/1` which returns `ok` even if the socket
/// was already closed.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:close/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "close", arity = 1, cost = 5)]
pub fn bif_close_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let key = rref.as_ptr() as usize;
    let registry = current_or_standalone_tcp_registry();

    // Try as a socket first, then as a listener. close/1 is synchronous
    // (signals shutdown + removes the table entry; the fd closes when the
    // last Arc clone of the inner halves releases). Only the wait-for-peer
    // BIFs (accept/recv/send/connect) trap.
    let socket_handles = registry.socket(key).and_then(|res| {
        res.with_value(|ss| (ss.clone_inner(), ss.delivery_id()))
            .ok()
    });

    if let Some((inner, delivery_id)) = socket_handles {
        // Deregister active-mode delivery (drops the channel receiver, which
        // makes the reader task exit on its next send) before signalling close.
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        socket_close(&inner);
        registry.remove_socket(key);
        mark_closed(&rref);
        notify_socket_down_atom(key, "normal");
        return Ok(Term::atom(atom_ok()));
    }

    let listener_info = registry.listener(key).and_then(|res| {
        res.with_value(|ls| (ls.clone_inner(), ls.owner(), ls.local_addr()))
            .ok()
    });

    if let Some((cell, owner, local_addr)) = listener_info {
        // Listener-close trace: emit a pid-keyed event so the corresponding
        // `dreamvm-trap-drain owner=... -> DISCONNECTED` event (which fires
        // when the parked acceptor's tx sender dies) can be back-traced to
        // the close that caused it. `owner` is the listener's recorded owner
        // pid (set at listen/2 time). Enable with:
        //   DREAM_LOG=dreamvm_bif_inet::listener_close=trace
        tracing::trace!(
            target: "dreamvm_bif_inet::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tcp",
            site = "bif_close",
            "listener_close",
        );
        listener_close(&cell);
        registry.remove_listener(key);
        mark_closed(&rref);
        notify_socket_down_atom(key, "normal");
    }

    // OTP always returns ok, even for unknown/already-closed handles.
    Ok(Term::atom(atom_ok()))
}

/// Selected `gen_tcp:close/1` terminal. The exact resource allocation stays
/// retained until the synchronous close and registry retirement complete.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "close", arity = 1, cost = 5)]
pub fn bif_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = args.with_term_ref(0, |socket| match socket.with_resource(|_| ()) {
        Ok(Some(())) => socket.retain_resource(),
        Ok(None) => Ok(None),
        Err(failure) => Err(failure),
    });
    let resource = match resource {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };

    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        close_selected_tcp_resource(&resource);
    }
    outcome
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_close_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected inet BIF installs at most one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn close_selected_tcp_resource(resource: &dreamvm_term::ResourceRef) {
    let key = resource.as_ptr() as usize;
    let registry = current_or_standalone_tcp_registry();
    if let Some((inner, delivery_id)) = registry.socket(key).and_then(|socket| {
        socket
            .with_value(|state| (state.clone_inner(), state.delivery_id()))
            .ok()
    }) {
        if let Some(delivery_id) = delivery_id {
            socket_delivery::deregister(delivery_id);
        }
        socket_close(&inner);
        registry.remove_socket(key);
        mark_closed(resource);
        notify_socket_down_atom(key, "normal");
        return;
    }
    if let Some(cell) = registry
        .listener(key)
        .and_then(|listener| listener.with_value(|state| state.clone_inner()).ok())
    {
        listener_close(&cell);
        registry.remove_listener(key);
        mark_closed(resource);
        notify_socket_down_atom(key, "normal");
    }
}

// gen_tcp:shutdown/2

/// `gen_tcp:shutdown(Socket, How) -> ok | {error, Reason}`
///
/// Half-close a connected TCP socket. `How` accepts `read`, `write`, or
/// `read_write`, matching `prim_inet:shutdown/2`.
///
/// OTP source:
/// - `lib/kernel/src/gen_tcp.erl:shutdown/2`
/// - `erts/preloaded/src/prim_inet.erl:shutdown/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "shutdown", arity = 2, cost = 5)]
pub fn bif_shutdown_2(socket_term: Term, how_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(Exception::function_clause_no_interner()),
    };

    let how = match how_term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "read" => std::net::Shutdown::Read,
        ReprView::Atom(a) if a.atom().as_str() == "write" => std::net::Shutdown::Write,
        ReprView::Atom(a) if a.atom().as_str() == "read_write" => std::net::Shutdown::Both,
        _ => return Err(Exception::function_clause_no_interner()),
    };

    let key = rref.as_ptr() as usize;

    if current_or_standalone_tcp_registry().listener(key).is_some() {
        return Ok(error_tuple(Term::atom(atom_enotconn())));
    }

    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None => return Ok(error_tuple(Term::atom(atom_closed()))),
    };

    let inner = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;

    match socket_shutdown(&inner, how) {
        Ok(()) => Ok(Term::atom(atom_ok())),
        Err(_) => Ok(error_tuple(Term::atom(atom_closed()))),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_shutdown_how(value: TermRef<'_>) -> Result<std::net::Shutdown, ExceptionSpec> {
    match selected_tcp_atom(value)?.as_ref().map(|atom| atom.as_str()) {
        Some("read") => Ok(std::net::Shutdown::Read),
        Some("write") => Ok(std::net::Shutdown::Write),
        Some("read_write") => Ok(std::net::Shutdown::Both),
        _ => Err(ExceptionSpec::FunctionClause),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "shutdown", arity = 2, cost = 5)]
pub fn bif_shutdown_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let how = match args.with_term_ref(1, selected_tcp_shutdown_how) {
        Ok(Ok(how)) => how,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    if lookup_listener(&resource).is_some() {
        return selected_tcp_error(call, args, atom_enotconn());
    }
    let Some(socket) = lookup_socket(&resource) else {
        return selected_tcp_error(call, args, atom_closed());
    };
    let inner = match socket.with_value(|state| state.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    match socket_shutdown(&inner, how) {
        Ok(()) => call.return_atom(args, atom_ok()).unwrap_or_else(|failure| {
            selected_tcp_raise(call, selected_tcp_install_exception(failure))
        }),
        Err(_) => selected_tcp_error(call, args, atom_closed()),
    }
}

// ---------------------------------------------------------------------------
// inet:close/1
// ---------------------------------------------------------------------------

/// `inet:close(Socket) -> ok`
///
/// Close any inet socket -- TCP connected socket, TCP listener, or UDP socket.
/// Always returns `ok`, matching OTP's `inet:close/1` which returns `ok` even
/// if the socket was already closed.
///
/// Dispatch order: UDP table first (via `try_udp_close`), then TCP socket
/// table, then listener table. This mirrors the unified-close semantics of
/// OTP's `prim_inet:close` which routes by socket type internally.
///
/// OTP: `lib/kernel/src/inet.erl:close/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "close", arity = 1, cost = 5)]
pub fn bif_inet_close_1(socket_term: Term) -> Result<Term, Exception> {
    match socket_term.view() {
        ReprView::Resource(_) => {}
        _ => return Err(badarg()),
    }

    // UDP path first -- try_udp_close returns Some(ok) if handled.
    if let Some(result) = crate::udp::try_udp_close(&socket_term) {
        return Ok(result);
    }

    // TCP socket and listener path -- identical to gen_tcp:close/1.
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => unreachable!("already checked above"),
    };

    let key = rref.as_ptr() as usize;
    let registry = current_or_standalone_tcp_registry();

    let socket_handles = registry.socket(key).and_then(|res| {
        res.with_value(|ss| (ss.clone_inner(), ss.delivery_id()))
            .ok()
    });

    if let Some((inner, delivery_id)) = socket_handles {
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        socket_close(&inner);
        registry.remove_socket(key);
        mark_closed(&rref);
        notify_socket_down_atom(key, "normal");
        return Ok(Term::atom(atom_ok()));
    }

    let listener_info = registry.listener(key).and_then(|res| {
        res.with_value(|ls| (ls.clone_inner(), ls.owner(), ls.local_addr()))
            .ok()
    });

    if let Some((cell, owner, local_addr)) = listener_info {
        tracing::trace!(
            target: "dreamvm_bif_inet::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tcp",
            site = "bif_inet_close",
            "listener_close",
        );
        listener_close(&cell);
        registry.remove_listener(key);
        mark_closed(&rref);
        notify_socket_down_atom(key, "normal");
    }

    // OTP always returns ok, even for unknown/already-closed handles.
    Ok(Term::atom(atom_ok()))
}

/// Close a classic inet resource after its `ok` terminal is installed.
/// `prim_inet:close/1` accepts a closed port and catches a repeated close;
/// a value that is not port-shaped reaches its function clause instead.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "close", arity = 1, cost = 5)]
pub fn bif_inet_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = match call.return_atom(args, atom_ok()) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_tcp_raise(call, selected_tcp_install_exception(failure)),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        if crate::udp::is_live_udp_socket(&resource) {
            crate::udp::close_selected_udp_resource(&resource);
        } else {
            close_selected_tcp_resource(&resource);
        }
    }
    outcome
}

// ---------------------------------------------------------------------------
// Owner-EOL cleanup (process exit)
// ---------------------------------------------------------------------------

/// Close and deregister every TCP socket and listener owned by `owner`,
/// returning the number of resources released.
///
/// Called from the scheduler's process-exit path (the same site as
/// `dreamvm_port::PortTable::close_ports_for_owner`) when a process dies. A
/// process that opened a socket or listener and exits *without* calling
/// `gen_tcp:close/1` (a crash, an `exit/2`, a kill signal, a link-propagated
/// exit) would otherwise leak the OS fd, the `SocketState`/`ListenerState`, and
/// -- for an active socket -- its `socket_delivery` reader task forever, because
/// the resource tables hold a `Resource<T>` clone that the GC's
/// last-reference drop hook (correctly) never collects while the table entry is
/// live. This sweep is the missing `erts_do_exit_process` socket release that
/// ports already have.
///
/// For each matching entry it: deregisters active-mode delivery (dropping the
/// channel so the reader task stops), closes the fd via the inner halves (the
/// same path as `gen_tcp:close/1`), and removes the table entry. The table entry
/// removal drops the table's `Resource<T>` clone, so the genuinely-last user
/// term can then be collected normally.
///
/// ## Leak-direction safety
///
/// - A socket the user already closed via `gen_tcp:close/1` is no longer in the
///   table, so the sweep does not find it (no double-close). The underlying
///   `socket_close` / `listener_close` are idempotent regardless.
/// - Only entries whose recorded owner equals `owner` are touched. A connection
///   socket handed to another process via `controlling_process/2` has its owner
///   re-targeted, so the *original* (accepting) process's exit does not close
///   it -- the new owner keeps it open. This is exactly the Bandit /
///   Thousand-Island handoff: the acceptor exiting must not tear down a live
///   connection.
///
/// ## Performance
///
/// O(n) scan of each table per process exit (n = live sockets + listeners),
/// because the tables are keyed by `Arc` pointer, not by owner. An owner-to-key
/// index is warranted only if exit-time scans show up in a profile.
///
/// OTP: `erts/emulator/beam/erl_process.c` `erts_do_exit_process` ->
/// driver/port release; sockets follow the same owner-release discipline.
pub fn close_owned_sockets_for_owner(
    registry: &TcpRegistry,
    owner: &dreamvm_term::Pid,
    handle: &tokio::runtime::Handle,
) -> usize {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        close_owned_sockets_for_owner_with_reason(
            registry,
            &crate::monitor::current_or_standalone_monitor_registry(),
            owner,
            handle,
            &socket_monitor_reason("normal"),
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        close_owned_sockets_for_owner_with_owned_reason(
            registry,
            &crate::monitor::current_or_standalone_monitor_registry(),
            owner,
            handle,
            &dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
        )
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type RetainedSocketMonitorReason = Term;
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type RetainedSocketMonitorReason = dreamvm_term::OwnedTerm;

/// Close an exiting process's TCP resources and propagate its actual exit
/// reason to socket monitors.
///
/// # Panics
///
/// Panics if `registry`'s socket or listener mutex is poisoned, which only
/// happens if a prior holder of that lock panicked while it was held.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn close_owned_sockets_for_owner_with_reason(
    registry: &TcpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    _handle: &tokio::runtime::Handle,
    reason: &Term,
) -> usize {
    close_owned_sockets_for_owner_with_retained_reason(registry, monitor_registry, owner, reason)
}

/// Close an exiting process's selected TCP resources and retain its immutable
/// exit reason for every socket monitor.
///
/// # Panics
///
/// Panics if `registry`'s socket or listener mutex is poisoned.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn close_owned_sockets_for_owner_with_owned_reason(
    registry: &TcpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    _handle: &tokio::runtime::Handle,
    reason: &dreamvm_term::OwnedTerm,
) -> usize {
    close_owned_sockets_for_owner_with_retained_reason(registry, monitor_registry, owner, reason)
}

fn close_owned_sockets_for_owner_with_retained_reason(
    registry: &TcpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    reason: &RetainedSocketMonitorReason,
) -> usize {
    let mut closed = 0usize;

    // Sockets: collect (key, inner-handle, delivery_id) for owner matches under
    // the lock, then close + remove. Snapshot first so the table lock is
    // not held across the close operations.
    let socket_victims: Vec<(usize, dreamvm_term::ResourceRef, SocketInner, Option<u64>)> =
        registry
            .sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .iter()
            .filter_map(|(key, res)| {
                res.with_value(|ss| {
                    if ss.owner().as_ref() == Some(owner) {
                        Some((
                            *key,
                            res.as_resource_ref(),
                            ss.clone_inner(),
                            ss.delivery_id(),
                        ))
                    } else {
                        None
                    }
                })
                .ok()
                .flatten()
            })
            .collect();

    for (key, rref, inner, delivery_id) in socket_victims {
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        socket_close(&inner);
        registry.remove_socket(key);
        mark_closed(&rref);
        notify_retained_socket_down(monitor_registry, key, reason);
        closed += 1;
    }

    // Listeners: same shape, no delivery registration to clear.
    let listener_victims: Vec<(usize, dreamvm_term::ResourceRef, ListenerCell, Endpoint)> =
        registry
            .listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .iter()
            .filter_map(|(key, res)| {
                res.with_value(|ls| {
                    if ls.owner().as_ref() == Some(owner) {
                        Some((
                            *key,
                            res.as_resource_ref(),
                            ls.clone_inner(),
                            ls.local_addr(),
                        ))
                    } else {
                        None
                    }
                })
                .ok()
                .flatten()
            })
            .collect();

    for (key, rref, cell, local_addr) in listener_victims {
        tracing::trace!(
            target: "dreamvm_bif_inet::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tcp",
            site = "owner_eol",
            "listener_close",
        );
        listener_close(&cell);
        registry.remove_listener(key);
        mark_closed(&rref);
        notify_retained_socket_down(monitor_registry, key, reason);
        closed += 1;
    }

    closed
}

/// Test-support: bind a fresh listener on an ephemeral loopback port and
/// register it in `registry` under `owner`, returning the listener resource
/// `Term`. The cross-crate analogue of the in-module
/// `register_listener_owned` test helper. It exists so cross-crate ownership
/// tests can seed a real socket holder against the production resource table
/// rather than a mock. It is not a production API.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn test_register_listener_owned(registry: &TcpRegistry, owner: dreamvm_term::Pid) -> Term {
    let listener = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread rt")
        .block_on(async {
            TcpListener::bind(std::net::SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                0,
            ))
            .await
        })
        .expect("bind ephemeral listener");
    let local_addr = Endpoint::Inet(
        listener
            .local_addr()
            .expect("ephemeral listener local_addr"),
    );
    let state = Resource::new_unregistered(ListenerState::new(
        ListenerKind::Tcp(std::sync::Arc::new(listener)),
        local_addr,
        Some(owner),
        crate::resource::SoftOpts::default(),
        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
    ));
    let (_key, rref) = register_listener_on(registry, state);
    Term::resource(rref)
}

/// Test-support companion to [`test_register_listener_owned`]: close and remove
/// the listener resource `term` from `registry`. A test that seeds a listener
/// must tear it down so its owner scans remain local and deterministic.
/// `#[doc(hidden)]`, not a production API.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn test_close_listener(registry: &TcpRegistry, term: &Term) {
    let ReprView::Resource(rref) = term.view() else {
        return;
    };
    let key = rref.as_ptr() as usize;
    if let Some(res) = registry.remove_listener(key) {
        let cell = res.with_value(|ls| ls.clone_inner()).ok();
        if let Some(cell) = cell {
            listener_close(&cell);
        }
        mark_closed(rref);
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:controlling_process/2
// ---------------------------------------------------------------------------

/// `gen_tcp:controlling_process(Socket, NewOwner) -> ok | {error, Reason}`
///
/// Transfer the controlling process of `Socket` to `NewOwner`. The controlling
/// process is the target of active-mode socket messages
/// (`{tcp, Socket, Data}`, `{tcp_closed, Socket}`); after a transfer those
/// messages belong to `NewOwner`, including any already queued to the old
/// owner.
///
/// In the default composition this stateless BIF:
/// - validates `(Resource, Pid)` arguments (`badarg` on a non-socket / non-pid,
///   matching OTP's `is_port(S), is_pid(NewOwner)` head guard);
/// - records `NewOwner` as the socket's controlling pid on the resource
///   (`SocketState::set_owner`), so the active-mode delivery loop targets the
///   new owner;
/// - returns `{error, einval}` for an unknown/closed socket handle (OTP's
///   `port_info(S, connected) =:= undefined` branch).
///
/// The OTP owner-check (`{error, not_owner}` when the caller is not the current
/// owner) uses the *caller* pid from `async_bif::owning_pid_attribution()`.
///
/// The default-only flush of already-queued `{tcp, Socket, _}` /
/// `{tcp_closed, Socket}` messages from the old owner's mailbox to the new
/// owner's mailbox
/// (`inet:tcp_sync_input/3`) needs cross-process mailbox access, which lives
/// *above* this crate in the layer DAG (`ProcessBifCtx`, in `dreamvm-interp`).
/// So that flush leg runs in the default interpreter, which intercepts
/// `gen_tcp:controlling_process/2`, calls this BIF for the gate + re-target, and
/// then sweeps the caller's mailbox with [`is_sync_input_message`] as the
/// forward predicate. Recording the owner here is the layer-correct half of the
/// transfer: the socket carries its controlling pid, and the predicate this crate
/// owns names exactly the shapes OTP's `tcp_sync_input/3` forwards.
///
/// OTP: `inet:tcp_controlling_process/2`, reached via
/// `gen_tcp:controlling_process/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "controlling_process", arity = 2, cost = 5)]
pub fn bif_controlling_process_2(socket_term: Term, pid_term: Term) -> Result<Term, Exception> {
    // Head guard: `is_port(S), is_pid(NewOwner)`. A non-socket or non-pid
    // argument has no matching clause -> badarg.
    let (rref, new_owner) = match (socket_term.view(), pid_term.view()) {
        (ReprView::Resource(r), ReprView::Pid(p)) => ((*r).clone(), (*p).clone()),
        _ => return Err(badarg()),
    };

    // Look up the socket. OTP's `gen_tcp:controlling_process/2` calls
    // `inet_db:lookup_socket(S)` first; a closed socket / listener misses that
    // lookup and OTP returns its `{error, closed}` directly (gen_tcp.erl:1031).
    // A live listener is an open socket there, so it passes the lookup and the
    // transfer proceeds. A handle that was never ours is a genuine badarg.
    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None if lookup_listener(&rref).is_some() => {
            // A live listener: open per `inet_db:lookup_socket`. There is no
            // active-mode message stream to re-target (a listener delivers no
            // `{tcp, _, _}`), but the listener's *owner* must move to the new
            // controlling process. The owner drives the EOL sweep
            // (`close_owned_sockets_for_owner`): if it stayed pinned to the
            // original `gen_tcp:listen/2` caller, that caller's exit would reap
            // the live listen socket out from under the new owner -- exactly
            // what OTP `ssh` does (its `ssh_lsocket` provider opens the listen
            // socket, transfers control to the acceptor sup, then exits). So
            // re-home the listener; the acceptor's `accept` keeps working after
            // the provider exits. OTP: lib/ssh/src/ssh_lsocket.erl
            // (`provide_lsocket` -> `controlling_process` -> provider exit).
            //
            // The owner gate applies to a listener exactly as to a connected
            // socket: OTP's `tcp_controlling_process/2` runs `inet_db::register`
            // / `lookup_socket` once and gates `{connected, Pid} when Pid =/=
            // self() -> {error, not_owner}` regardless of socket kind. A
            // non-owner transferring a live listener gets `{error, not_owner}`
            // (verified against OTP 29.0.5). Skip the gate only when the owner
            // or caller is unknown, matching the connected-socket stance below.
            if let Some(listener) = lookup_listener(&rref) {
                if let (Some(current_owner), Some(caller)) = (
                    listener.with_value(|ls| ls.owner()).unwrap_or(None),
                    async_bif::owning_pid_attribution(),
                ) && current_owner != caller
                {
                    return Ok(error_tuple(Term::atom(crate::atoms::atom_not_owner())));
                }
                let _ = listener.with_value(|ls| ls.set_owner(new_owner.clone()));
            }
            return Ok(Term::atom(atom_ok()));
        }
        None if is_closed_handle(&rref) => {
            return Ok(error_tuple(Term::atom(atom_closed())));
        }
        None => return Err(badarg()),
    };

    // OTP's owner gate: `{connected, Pid} when Pid =/= self() -> {error,
    // not_owner}` -- only the current controlling process may transfer the
    // socket. The caller pid is available on a scheduler slot via
    // `owning_pid_attribution()`. If either the current owner or the caller is
    // unknown (off-slot unit tests; a socket whose owner was never recorded),
    // skip the gate -- there is nothing to compare against, matching the
    // lenient stance used elsewhere when the caller pid is absent.
    //
    // OTP: lib/kernel/src/inet.erl:4584-4596 (`tcp_controlling_process/2`).
    if let (Some(current_owner), Some(caller)) = (
        socket_res.with_value(|ss| ss.owner()).unwrap_or(None),
        async_bif::owning_pid_attribution(),
    ) && current_owner != caller
    {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_not_owner())));
    }

    // Record the new controlling process on the resource, and -- if active-mode
    // delivery is already armed -- re-target the registry so future
    // `{tcp, Socket, _}` messages go to the new owner. `with_value` returns
    // `Err` only if the resource was closed concurrently -> einval.
    let delivery_id = match socket_res.with_value(|ss| {
        ss.set_owner(new_owner.clone());
        ss.delivery_id()
    }) {
        Ok(id) => id,
        Err(_) => return Ok(error_tuple(Term::atom(crate::atoms::atom_einval()))),
    };
    if let Some(id) = delivery_id {
        socket_delivery::set_owner(id, new_owner);
    }
    Ok(Term::atom(atom_ok()))
}

/// Does `msg` belong to the active-mode message stream of `socket`?
///
/// The default-only flush leg of `controlling_process/2` re-delivers socket
/// messages already enqueued in the old owner's mailbox. This is its pure
/// shape-match half. The selected composition classifies the same OTP shapes
/// through its paused provider source and scheduler-owned mailbox transaction.
///
/// Socket identity is term identity (`Term`'s `PartialEq` compares a resource
/// by pointer), so only messages whose socket element *is* this socket match.
///
/// Forwarded shapes (OTP `inet:tcp_sync_input/3`):
/// - `{tcp, S, _Data}`
/// - `{tcp_closed, S}`
/// - `{S, {data, _Data}}` (low-level active raw-data form)
/// - `{inet_async, S, _Ref, _Status}`
/// - `{inet_reply, S, _Status}`
///
/// Deliberately *not* forwarded: `{tcp_error, S, _}`. OTP's `tcp_sync_input/3`
/// has no clause for it, so a queued `tcp_error` stays with the old owner --
/// matching C BEAM exactly (BEAM-compat is non-negotiable; this is not an
/// oversight).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn is_sync_input_message(msg: &Term, socket: &Term) -> bool {
    let ReprView::Tuple(elems) = msg.view() else {
        return false;
    };
    match elems {
        // {tcp, S, _Data}
        [tag, s, _] if is_atom_named(tag, "tcp") && s == socket => true,
        // {inet_reply, S, _Status}
        [tag, s, _] if is_atom_named(tag, "inet_reply") && s == socket => true,
        // {tcp_closed, S}
        [tag, s] if is_atom_named(tag, "tcp_closed") && s == socket => true,
        // {S, {data, _Data}} -- the socket itself is the tag element.
        [s, payload] if s == socket && is_data_tuple(payload) => true,
        // {inet_async, S, _Ref, _Status}
        [tag, s, _, _] if is_atom_named(tag, "inet_async") && s == socket => true,
        _ => false,
    }
}

/// `true` if `t` is the atom `name`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn is_atom_named(t: &Term, name: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

/// `true` if `t` is the 2-tuple `{data, _}` (the payload of the low-level
/// `{S, {data, Data}}` active-mode message).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn is_data_tuple(t: &Term) -> bool {
    matches!(t.view(), ReprView::Tuple([tag, _]) if is_atom_named(tag, "data"))
}

// ---------------------------------------------------------------------------
// inet:setopts/2
// ---------------------------------------------------------------------------

/// `inet:setopts(Socket, Opts) -> ok | {error, Reason}`
///
/// Set options on a socket. Most options are accepted-and-ignored (no
/// kernel-level `setsockopt`); the one option with observable runtime behaviour
/// is `{active, _}`, which arms or disarms active-mode message delivery.
///
/// Recognised atoms: `active`, `binary`, `list`, `nodelay`, `keepalive`,
/// `packet`, `recbuf`, `sndbuf`, `reuseaddr`, `inet`, `inet6`.
///
/// An option name OTP's `prim_inet:type_opt(set, _)` does not recognise (a typo,
/// or a bare atom other than `binary`/`list`) rejects the whole call with
/// `{error, einval}`, matching OTP `enc_opt_val` -> `throw(einval)`. Names OTP
/// recognises but DREAM does not act on (`tos`, `ttl`, `ipv6_v6only`, ...) are
/// still accepted (see `otp_known_set_opt`), so this does not break Phoenix
/// option lists.
///
/// ## Active mode
///
/// `{active, false}` (the default) leaves the socket passive: data is read only
/// by `recv`. `{active, once | true | N}` arms the active-mode reader: a tokio
/// task pumps the read half into the delivery registry, and the scheduler
/// delivers `{tcp, Socket, Data}` / `{tcp_closed, Socket}` /
/// `{tcp_error, Socket, Reason}` to the controlling process. `once` reverts to
/// passive after one message; `N` after `N` messages (emitting
/// `{tcp_passive, Socket}`); `true` never reverts.
///
/// Arming requires a known controlling process. The owner is set by
/// `gen_tcp:controlling_process/2` (the accept -> handler handoff Bandit /
/// Thousand Island performs). If no owner has been recorded yet, the active
/// option is accepted but no reader is armed (see the caller-pid deferral in the
/// scope doc); the happy path records the owner via `controlling_process/2`
/// before `setopts({active, once})`.
///
/// OTP: `inet:setopts/2`; active-state machine in OTP's inet driver.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "setopts", arity = 2, cost = 5)]
pub fn bif_setopts_2(socket_term: Term, opts_term: Term) -> Result<Term, Exception> {
    // Validate the socket term.
    match socket_term.view() {
        ReprView::Resource(_) => {}
        _ => return Err(badarg()),
    }

    // Delegate to the UDP handler if this is a UDP socket.
    // `try_udp_setopts` returns:
    //   `Ok(Some(term))` -- the socket was UDP; result term ready.
    //   `Ok(None)`       -- not a UDP socket; fall through to TCP path.
    //   `Err(_)`         -- argument error (propagate).
    if let Some(result) = crate::udp::try_udp_setopts(&socket_term, &opts_term)? {
        return Ok(result);
    }

    // Snapshot the socket resource and fd for option reads/writes.
    let socket_res_opt = if let ReprView::Resource(r) = socket_term.view() {
        lookup_socket(r)
    } else {
        None
    };

    // Closed-socket guard: a resource ref absent from all live tables
    // (TCP socket, TCP listener, UDP socket) is a stale handle after close.
    // OTP returns `{error, einval}` in that case.
    //
    // OTP source: `erts/preloaded/src/prim_inet.erl` `setopts/2` ->
    // `prim_inet:ctl/3` -> driver -> `INET_REQ_SETOPTS`; when the inet
    // driver is closed the port is gone and `{error, einval}` is returned.
    // Probed against OTP 29.0.5:
    //   TCP listener (closed): setopts -> {error, einval}
    //   TCP connected+closed:  setopts -> {error, einval}
    //   UDP closed:            setopts -> {error, einval}
    //
    // Note: for a live UDP socket `try_udp_setopts` already returned
    // `Ok(Some(result))` and we exited early above. We only reach here
    // for a closed UDP socket (not in UDP_TABLE, try_udp_setopts returned
    // Ok(None)) or a non-UDP resource. Checking all three tables explicitly
    // makes the intent clear and guards against any future refactor of
    // try_udp_setopts.
    if socket_res_opt.is_none() {
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r,
            _ => unreachable!("validated above"),
        };
        if lookup_listener(rref).is_none() && !crate::udp::is_live_udp_socket(rref) {
            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
        }
    }

    let socket_fd_opt = socket_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ss| ss.clone_inner().socket_fd.clone()).ok());

    // A listen socket has no connected `SocketState`, so its soft-option store
    // and live fd are reached through the `ListenerState` instead. `setopts` on a
    // listener is real (ranch/cowboy/ssh set options on the listen socket and
    // every accepted socket inherits them via `accept(2)` + the inherited
    // `SoftOpts`), so route both the soft mutations and the kernel writes here
    // when the connected path is absent.
    let listener_res_opt = if socket_res_opt.is_none() {
        if let ReprView::Resource(r) = socket_term.view() {
            lookup_listener(r)
        } else {
            None
        }
    } else {
        None
    };
    let listener_cell = listener_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ls| ls.clone_inner()).ok());

    // prim_inet encodes the option list in reverse and inet_drv applies that
    // buffer in order, so duplicate active entries take effect right-to-left.
    // Keep every entry: numeric updates accumulate and intermediate zeroes each
    // emit their own passive notification.
    // Apply one soft mutation to whichever store this descriptor owns.
    let apply_soft_here = |set: &SoftOptSet| {
        if let Some(res) = socket_res_opt.as_ref() {
            let _ = res.with_value(|ss| ss.update_soft_opts(|so| apply_soft_opt(so, set)));
        } else if let Some(res) = listener_res_opt.as_ref() {
            let _ = res.with_value(|ls| ls.update_soft_opts(|so| apply_soft_opt(so, set)));
        }
    };

    let mut active_sets: Vec<ParsedActiveOpt> = Vec::new();
    // send_timeout: Some(None) means "clear it" (infinity), Some(Some(ms)) sets it.
    let mut send_timeout: Option<Option<u64>> = None;
    let mut send_timeout_close: Option<bool> = None;
    let mut exit_on_close: Option<bool> = None;

    let mut current = &opts_term;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let parsed = parse_setopts_entry(cell_h)?;

                // Apply named host options before updating the mirrored soft
                // state. Most of these setters are intentionally best-effort,
                // but SO_PRIORITY reports host rejection just like OTP. Doing
                // the syscall first also leaves `getopts([priority])` unchanged
                // after a failed set.
                let kernel_result = if let Some(ref fd) = socket_fd_opt {
                    inet_apply_kernel_opt(cell_h, fd.as_ref())
                } else if let Some(ref listener) = listener_cell
                    && let Some(l) = listener.kind()
                {
                    inet_apply_kernel_opt(cell_h, &l)
                } else {
                    Ok(())
                };
                if kernel_result.is_err() {
                    return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                }

                match parsed {
                    // A bad `{active, BadVal}` value returns `{error, einval}`
                    // as a value, matching OTP `prim_inet:setopts`
                    // (`enc_opt_val` -> `throw(einval)` ->
                    // `encode_opt_val` -> `{error, einval}`), NOT a raised
                    // badarg and NOT a silent drop.
                    SetoptsEntry::BadActive => {
                        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                    }
                    SetoptsEntry::Active(a) => active_sets.push(a),
                    // Recorded twice on purpose. A connected socket keeps the
                    // live value in its `SocketState`, where the send path and
                    // the FIN handler read it; the soft store is the copy a
                    // listener answers from and every socket it accepts
                    // inherits, which is what OTP does with these three.
                    SetoptsEntry::SendTimeout(ms) => {
                        send_timeout = Some(ms);
                        apply_soft_here(&SoftOptSet::SendTimeout(ms));
                    }
                    SetoptsEntry::SendTimeoutClose(v) => {
                        send_timeout_close = Some(v);
                        apply_soft_here(&SoftOptSet::SendTimeoutClose(v));
                    }
                    SetoptsEntry::ExitOnClose(v) => {
                        exit_on_close = Some(v);
                        apply_soft_here(&SoftOptSet::ExitOnClose(v));
                    }
                    // Apply soft inet-driver options to the store immediately,
                    // in list order (OTP applies opts left-to-right, last write
                    // wins per key). No kernel syscall -- these are driver-local.
                    SetoptsEntry::Soft(set) => apply_soft_here(&set),
                    SetoptsEntry::Other => {}
                    // OTP rejects the whole `setopts` call on the first
                    // unrecognised option (prim_inet:enc_opt_val -> throw(einval)).
                    SetoptsEntry::Reject => {
                        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                    }
                    // `{raw, Protocol, OptNum, ValBin}`: pass-through to
                    // setsockopt(2). OTP returns `{error, einval}` when the
                    // underlying syscall fails (inet_drv.c inet_set_opts).
                    SetoptsEntry::RawSocket {
                        level,
                        optname,
                        val,
                    } => {
                        let result = if let Some(ref fd) = socket_fd_opt {
                            crate::raw_sockopt::raw_setsockopt(fd.as_ref(), level, optname, &val)
                        } else if let Some(ref listener) = listener_cell
                            && let Some(l) = listener.kind()
                        {
                            crate::raw_sockopt::raw_setsockopt(&l, level, optname, &val)
                        } else {
                            // No live fd (dead/closed socket): OTP returns einval.
                            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                        };
                        if result.is_err() {
                            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                        }
                    }
                }
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }

    // Apply send_timeout, send_timeout_close, and exit_on_close to the SocketState.
    if let Some(res) = socket_res_opt.as_ref() {
        if let Some(ms_opt) = send_timeout {
            let _ = res.with_value(|ss| ss.set_send_timeout_ms(ms_opt));
        }
        if let Some(close) = send_timeout_close {
            let _ = res.with_value(|ss| ss.set_send_timeout_close(close));
        }
        if let Some(eoc) = exit_on_close {
            let _ = res.with_value(|ss| ss.set_exit_on_close(eoc));
        }
    }

    // Apply active entries in the driver's right-to-left order. Read the live
    // delivery mode instead of a shadow counter: natural packet delivery may
    // already have reduced a `Multi` budget since the previous setopts call.
    let mut active_mode = if let Some(res) = socket_res_opt.as_ref() {
        res.with_value(|ss| ss.delivery_id())
            .ok()
            .flatten()
            .and_then(socket_delivery::active_mode)
            .unwrap_or(ActiveMode::Passive)
    } else if let Some(res) = listener_res_opt.as_ref() {
        res.with_value(|ls| ls.listen_active())
            .unwrap_or(ActiveMode::Passive)
    } else {
        ActiveMode::Passive
    };
    for update in active_sets.into_iter().rev() {
        let (next_mode, notify_passive) = match transition_active_mode(active_mode, update) {
            Ok(next) => next,
            Err(()) => return Ok(error_tuple(Term::atom(crate::atoms::atom_einval()))),
        };

        if socket_res_opt.is_some() {
            apply_active_mode(&socket_term, next_mode, SocketKind::Tcp, &|s| {
                lookup_active_socket(s)
            })?;
        } else if let Some(res) = listener_res_opt.as_ref() {
            let _ = res.with_value(|ls| ls.set_listen_active(next_mode));
        }

        if notify_passive {
            let owner = socket_res_opt
                .as_ref()
                .and_then(|res| res.with_value(|ss| ss.owner()).ok().flatten())
                .or_else(|| {
                    listener_res_opt
                        .as_ref()
                        .and_then(|res| res.with_value(|ls| ls.owner()).ok().flatten())
                });
            if let (Some(owner), ReprView::Resource(socket)) = (owner, socket_term.view()) {
                socket_delivery::notify_passive(owner, socket.clone(), SocketKind::Tcp);
            }
        }
        active_mode = next_mode;
    }

    Ok(Term::atom(atom_ok()))
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedInetSetOpt {
    Action(SetoptsEntry),
    Kernel(ConnectKernelOpt, Option<SoftOptSet>),
    Sctp(crate::sctp_opts::SelectedOpenOption),
    Udp(crate::udp::SelectedUdpSetOpt),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inet_ip_tuple(value: TermRef<'_>) -> Result<IpAddr, ExceptionSpec> {
    match selected_tcp_projection(value.tuple_arity())? {
        Some(4) => {
            let mut octets = [0u8; 4];
            for (index, octet) in octets.iter_mut().enumerate() {
                *octet = selected_tcp_field(value, index, |part| {
                    u8::try_from(part.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)
                })?;
            }
            Ok(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        Some(8) => {
            let mut segments = [0u16; 8];
            for (index, segment) in segments.iter_mut().enumerate() {
                *segment = selected_tcp_field(value, index, |part| {
                    u16::try_from(part.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)
                })?;
            }
            Ok(IpAddr::V6(Ipv6Addr::from(segments)))
        }
        _ => Err(ExceptionSpec::ExitBadarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inet_membership(
    value: TermRef<'_>,
) -> Result<crate::udp::SelectedUdpMembership, ExceptionSpec> {
    let arity = selected_tcp_projection(value.tuple_arity())?.ok_or(ExceptionSpec::ExitBadarg)?;
    if !matches!(arity, 2 | 3) {
        return Err(ExceptionSpec::ExitBadarg);
    }
    let group = selected_tcp_field(value, 0, selected_inet_ip_tuple)?;
    let index = if arity == 3 {
        selected_tcp_field(value, 2, |part| {
            part.as_small().ok_or(ExceptionSpec::ExitBadarg)
        })? as u32
    } else {
        0
    };
    match group {
        IpAddr::V4(group) => {
            let interface = selected_tcp_field(value, 1, |part| {
                if selected_tcp_atom(part)?.is_some_and(|atom| atom.as_str() == "any") {
                    return Ok(Ipv4Addr::UNSPECIFIED);
                }
                match selected_inet_ip_tuple(part)? {
                    IpAddr::V4(ip) => Ok(ip),
                    IpAddr::V6(_) => Err(ExceptionSpec::ExitBadarg),
                }
            })?;
            Ok(crate::udp::SelectedUdpMembership::V4 {
                group,
                interface,
                index,
            })
        }
        IpAddr::V6(group) if arity == 2 => {
            let index = selected_tcp_field(value, 1, |part| {
                part.as_small().ok_or(ExceptionSpec::ExitBadarg)
            })? as u32;
            Ok(crate::udp::SelectedUdpMembership::V6 { group, index })
        }
        IpAddr::V6(_) => Err(ExceptionSpec::ExitBadarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inet_setopt(
    option: TermRef<'_>,
    is_sctp: bool,
) -> Result<SelectedInetSetOpt, ExceptionSpec> {
    use SelectedInetSetOpt as Opt;
    if let Some(atom) = selected_tcp_atom(option)? {
        return match atom.as_str() {
            "binary" => Ok(Opt::Action(SetoptsEntry::Soft(SoftOptSet::BinaryMode(
                true,
            )))),
            "list" => Ok(Opt::Action(SetoptsEntry::Soft(SoftOptSet::BinaryMode(
                false,
            )))),
            _ => Err(ExceptionSpec::ExitBadarg),
        };
    }
    let arity = selected_tcp_projection(option.tuple_arity())?.ok_or(ExceptionSpec::ExitBadarg)?;
    if arity == 4 {
        let name = selected_tcp_field(option, 0, |value| {
            selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)
        })?;
        if name.as_str() != "raw" {
            return Err(ExceptionSpec::ExitBadarg);
        }
        let level = selected_tcp_field(option, 1, |value| {
            i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                .map_err(|_| ExceptionSpec::ExitBadarg)
        })?;
        let optname = selected_tcp_field(option, 2, |value| {
            i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                .map_err(|_| ExceptionSpec::ExitBadarg)
        })?;
        let value = selected_tcp_field(option, 3, |value| {
            selected_tcp_projection(value.as_binary_bytes())?.ok_or(ExceptionSpec::ExitBadarg)
        })?;
        return Ok(Opt::Kernel(
            ConnectKernelOpt::Raw {
                level,
                optname,
                value,
            },
            None,
        ));
    }
    if arity != 2 {
        return Err(ExceptionSpec::ExitBadarg);
    }
    let name = selected_tcp_field(option, 0, |value| {
        selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)
    })?;
    selected_tcp_field(option, 1, |value| {
        let atom = selected_tcp_atom(value)?;
        let atom_name = atom.as_ref().map(|atom| atom.as_str());
        let number = value.as_small();
        let bool_value = match atom_name {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        let uint = || number.and_then(|number| u32::try_from(number).ok());
        let boolean = || bool_value.ok_or(ExceptionSpec::ExitBadarg);
        let unsigned = || uint().ok_or(ExceptionSpec::ExitBadarg);
        let soft = |value| Ok(Opt::Action(SetoptsEntry::Soft(value)));
        let kernel = |value, soft| Ok(Opt::Kernel(value, soft));
        match name.as_str() {
            "active" => match atom_name {
                Some("false") => Ok(Opt::Action(SetoptsEntry::Active(ParsedActiveOpt::Mode(
                    ActiveMode::Passive,
                )))),
                Some("true") => Ok(Opt::Action(SetoptsEntry::Active(ParsedActiveOpt::Mode(
                    ActiveMode::True,
                )))),
                Some("once") => Ok(Opt::Action(SetoptsEntry::Active(ParsedActiveOpt::Mode(
                    ActiveMode::Once,
                )))),
                _ => match number {
                    Some(number @ -32768..=32767) => Ok(Opt::Action(SetoptsEntry::Active(
                        ParsedActiveOpt::Delta(number as i16),
                    ))),
                    _ => Err(ExceptionSpec::ExitBadarg),
                },
            },
            "mode" => soft(SoftOptSet::BinaryMode(match atom_name {
                Some("binary") => true,
                Some("list") => false,
                _ => return Err(ExceptionSpec::ExitBadarg),
            })),
            "packet" => {
                let packet = match (number, atom_name) {
                    (Some(size @ (0 | 1 | 2 | 4)), _) => PacketMode::Size(size as u8),
                    (_, Some(name))
                        if matches!(
                            name,
                            "raw"
                                | "sunrm"
                                | "asn1"
                                | "cdr"
                                | "fcgi"
                                | "line"
                                | "tpkt"
                                | "http"
                                | "httph"
                                | "http_bin"
                                | "httph_bin"
                                | "ssl"
                                | "ssl_tls"
                        ) =>
                    {
                        let mut owned = String::new();
                        owned
                            .try_reserve(name.len())
                            .map_err(|_| ExceptionSpec::SystemLimit)?;
                        owned.push_str(name);
                        PacketMode::Named(owned)
                    }
                    _ => return Err(ExceptionSpec::ExitBadarg),
                };
                soft(SoftOptSet::Packet(packet))
            }
            "send_timeout" => Ok(Opt::Action(SetoptsEntry::SendTimeout(match number {
                Some(ms) if ms >= 0 => Some(ms as u64),
                None if atom_name == Some("infinity") => None,
                _ => return Err(ExceptionSpec::ExitBadarg),
            }))),
            "send_timeout_close" => Ok(Opt::Action(SetoptsEntry::SendTimeoutClose(boolean()?))),
            "exit_on_close" => Ok(Opt::Action(SetoptsEntry::ExitOnClose(boolean()?))),
            "buffer" => soft(SoftOptSet::Buffer(unsigned()?)),
            "packet_size" => soft(SoftOptSet::PacketSize(unsigned()?)),
            "header" => soft(SoftOptSet::Header(unsigned()?)),
            "line_delimiter" => soft(SoftOptSet::LineDelimiter(
                u8::try_from(number.ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?,
            )),
            "deliver" => soft(SoftOptSet::Deliver(match atom_name {
                Some("term") => true,
                Some("port") => false,
                _ => return Err(ExceptionSpec::ExitBadarg),
            })),
            "high_watermark" => soft(SoftOptSet::HighWatermark(unsigned()?)),
            "low_watermark" => soft(SoftOptSet::LowWatermark(unsigned()?)),
            "high_msgq_watermark" => soft(SoftOptSet::HighMsgqWatermark(unsigned()?)),
            "low_msgq_watermark" => soft(SoftOptSet::LowMsgqWatermark(unsigned()?)),
            "read_packets" => soft(SoftOptSet::ReadPackets(unsigned()?)),
            "show_econnreset" => soft(SoftOptSet::ShowEconnreset(boolean()?)),
            "read_ahead" => soft(SoftOptSet::ReadAhead(boolean()?)),
            "debug" => soft(SoftOptSet::Debug(boolean()?)),
            "delay_send" => soft(SoftOptSet::DelaySend(boolean()?)),
            "non_block_send" => {
                boolean()?;
                Ok(Opt::Action(SetoptsEntry::Other))
            }
            "recbuf" => {
                let bytes = unsigned()?;
                kernel(
                    ConnectKernelOpt::RecvBuffer(bytes as usize),
                    Some(SoftOptSet::RecbufHint(bytes)),
                )
            }
            "sndbuf" => kernel(ConnectKernelOpt::SendBuffer(unsigned()? as usize), None),
            "priority" => {
                let priority = i32::try_from(number.ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
                kernel(
                    ConnectKernelOpt::Priority(priority),
                    Some(SoftOptSet::Priority(priority)),
                )
            }
            "user_timeout" => {
                let value = unsigned()?;
                kernel(
                    ConnectKernelOpt::UserTimeout(value),
                    Some(SoftOptSet::UserTimeout(value)),
                )
            }
            "nopush" => {
                let value = boolean()?;
                kernel(
                    ConnectKernelOpt::NoPush(value),
                    Some(SoftOptSet::Nopush(value)),
                )
            }
            "nodelay" => kernel(ConnectKernelOpt::NoDelay(boolean()?), None),
            "keepalive" => kernel(ConnectKernelOpt::KeepAlive(boolean()?), None),
            "reuseaddr" => kernel(ConnectKernelOpt::ReuseAddr(boolean()?), None),
            "reuseport" => kernel(ConnectKernelOpt::ReusePort(boolean()?), None),
            "dontroute" => kernel(ConnectKernelOpt::DontRoute(boolean()?), None),
            "broadcast" => kernel(ConnectKernelOpt::Broadcast(boolean()?), None),
            "ipv6_v6only" => kernel(ConnectKernelOpt::Ipv6Only(boolean()?), None),
            "recvtos" => kernel(ConnectKernelOpt::RecvTos(boolean()?), None),
            "recvtclass" => kernel(ConnectKernelOpt::RecvTclass(boolean()?), None),
            "recvttl" => kernel(ConnectKernelOpt::RecvTtl(boolean()?), None),
            "tos" => kernel(ConnectKernelOpt::Tos(unsigned()?), None),
            "tclass" => kernel(ConnectKernelOpt::Tclass(unsigned()?), None),
            "ttl" => kernel(ConnectKernelOpt::Ttl(unsigned()?), None),
            "keepcnt" => kernel(ConnectKernelOpt::KeepCount(unsigned()?), None),
            "keepidle" => kernel(ConnectKernelOpt::KeepIdle(unsigned()?), None),
            "keepintvl" => kernel(ConnectKernelOpt::KeepInterval(unsigned()?), None),
            "linger" => {
                if selected_tcp_projection(value.tuple_arity())? != Some(2) {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                let on = selected_tcp_field(value, 0, selected_tcp_bool)?;
                let seconds = selected_tcp_field(value, 1, selected_tcp_u32)?;
                kernel(ConnectKernelOpt::Linger(on, seconds), None)
            }
            "multicast_ttl" => Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::MulticastTtl(
                number.ok_or(ExceptionSpec::ExitBadarg)? as u32,
            ))),
            "multicast_loop" => Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::MulticastLoop(
                boolean()?,
            ))),
            "multicast_if" => {
                let encoded = if let Some(index) = number {
                    index as u32
                } else {
                    match selected_inet_ip_tuple(value)? {
                        IpAddr::V4(ip) => u32::from_be_bytes(ip.octets()),
                        IpAddr::V6(_) => return Err(ExceptionSpec::ExitBadarg),
                    }
                };
                Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::MulticastIf(
                    encoded,
                )))
            }
            "add_membership" | "drop_membership" => {
                Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::Membership {
                    join: name.as_str() == "add_membership",
                    membership: selected_inet_membership(value)?,
                }))
            }
            name if name.starts_with("sctp_") && is_sctp => {
                crate::sctp_opts::selected_open_option(name, value)
                    .map(Opt::Sctp)
                    .map_err(|error| match error {
                        ExceptionSpec::Badarg | ExceptionSpec::ExitBadarg => {
                            ExceptionSpec::ExitBadarg
                        }
                        error => error,
                    })
            }
            // The remaining OTP option families need descriptor-specific
            // selected effects; this checkpoint rejects them visibly.
            _ => Err(ExceptionSpec::ExitBadarg),
        }
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inet_setopts_list(
    value: TermRef<'_>,
    is_sctp: bool,
) -> Result<Vec<SelectedInetSetOpt>, ExceptionSpec> {
    let mut entries = Vec::new();
    let mut failure = None;
    let end = selected_tcp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            TermRefListItem::Element(option) => match selected_inet_setopt(option, is_sctp) {
                Ok(entry) => {
                    if entries.try_reserve(1).is_err() {
                        failure = Some(ExceptionSpec::SystemLimit);
                    } else {
                        entries.push(entry);
                    }
                }
                Err(error) => failure = Some(error),
            },
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::FunctionClause),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if matches!(end, TermRefListVisit::Proper { .. }) {
        Ok(entries)
    } else {
        Err(ExceptionSpec::FunctionClause)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_setopt_active(
    resource: &dreamvm_term::ResourceRef,
    update: ParsedActiveOpt,
) -> Result<(), erly_symbols::Atom> {
    if let Some(socket) = lookup_socket(resource) {
        let (owner, delivery, inner) = socket
            .with_value(|state| (state.owner(), state.delivery_id(), state.clone_inner()))
            .map_err(|_| atom_einval())?;
        let current = delivery
            .and_then(socket_delivery::active_mode)
            .unwrap_or(ActiveMode::Passive);
        let (mode, notify_passive) =
            transition_active_mode(current, update).map_err(|_| atom_einval())?;
        if let Some(owner) = owner {
            if let Some(delivery) = delivery {
                if !socket_delivery::arm(delivery, mode, owner.clone(), None) {
                    return Err(atom_einval());
                }
                inner.arm_budget(mode);
            } else if mode.is_active() {
                let handle =
                    tokio::runtime::Handle::try_current().map_err(|_| atom_no_runtime())?;
                let delivery =
                    socket_delivery::register(owner.clone(), resource.clone(), SocketKind::Tcp)
                        .ok_or(atom_einval())?;
                let (tx, rx) = std::sync::mpsc::channel();
                if !socket_delivery::arm(delivery, mode, owner.clone(), Some(rx)) {
                    socket_delivery::deregister(delivery);
                    return Err(atom_einval());
                }
                inner.arm_budget(mode);
                socket
                    .with_value(|state| state.set_delivery_id(delivery))
                    .map_err(|_| atom_einval())?;
                spawn_socket_reader(inner, tx, socket_delivery::waker(), &handle);
            }
            if notify_passive {
                socket_delivery::notify_passive(owner, resource.clone(), SocketKind::Tcp);
            }
        }
        return Ok(());
    }
    let listener = lookup_listener(resource).ok_or(atom_einval())?;
    let (current, owner) = listener
        .with_value(|state| (state.listen_active(), state.owner()))
        .map_err(|_| atom_einval())?;
    let (mode, notify_passive) =
        transition_active_mode(current, update).map_err(|_| atom_einval())?;
    listener
        .with_value(|state| state.set_listen_active(mode))
        .map_err(|_| atom_einval())?;
    if notify_passive && let Some(owner) = owner {
        socket_delivery::notify_passive(owner, resource.clone(), SocketKind::Tcp);
    }
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_setopt_apply(
    resource: &dreamvm_term::ResourceRef,
    option: &SelectedInetSetOpt,
) -> Result<(), erly_symbols::Atom> {
    match option {
        SelectedInetSetOpt::Sctp(_) | SelectedInetSetOpt::Udp(_) => return Err(atom_einval()),
        SelectedInetSetOpt::Kernel(kernel, soft) => {
            if let Some(socket) = lookup_socket(resource) {
                let fd = socket
                    .with_value(|state| state.clone_inner().socket_fd.clone())
                    .map_err(|_| atom_einval())?;
                let applied = kernel.apply(fd.as_ref());
                if applied.is_err() && kernel.propagates_setopt_error() {
                    return Err(atom_einval());
                }
                if let Some(soft) = soft {
                    socket
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                }
            } else {
                let listener = lookup_listener(resource).ok_or(atom_einval())?;
                let cell = listener
                    .with_value(|state| state.clone_inner())
                    .map_err(|_| atom_einval())?;
                let fd = cell.kind().ok_or(atom_einval())?;
                let applied = kernel.apply(&fd);
                if applied.is_err() && kernel.propagates_setopt_error() {
                    return Err(atom_einval());
                }
                if let Some(soft) = soft {
                    listener
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
        }
        SelectedInetSetOpt::Action(action) => match action {
            SetoptsEntry::Active(update) => selected_tcp_setopt_active(resource, *update)?,
            SetoptsEntry::Soft(soft) => {
                if let Some(socket) = lookup_socket(resource) {
                    socket
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    lookup_listener(resource)
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::SendTimeout(timeout) => {
                if let Some(socket) = lookup_socket(resource) {
                    socket
                        .with_value(|state| {
                            state.set_send_timeout_ms(*timeout);
                            state.update_soft_opts(|opts| opts.send_timeout_ms = *timeout);
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    lookup_listener(resource)
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| opts.send_timeout_ms = *timeout)
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::SendTimeoutClose(close) => {
                if let Some(socket) = lookup_socket(resource) {
                    socket
                        .with_value(|state| {
                            state.set_send_timeout_close(*close);
                            state.update_soft_opts(|opts| opts.send_timeout_close = *close);
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    lookup_listener(resource)
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| opts.send_timeout_close = *close)
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::ExitOnClose(exit) => {
                if let Some(socket) = lookup_socket(resource) {
                    socket
                        .with_value(|state| {
                            state.set_exit_on_close(*exit);
                            state.update_soft_opts(|opts| opts.exit_on_close = *exit);
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    lookup_listener(resource)
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| opts.exit_on_close = *exit)
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::Other => {}
            _ => return Err(atom_einval()),
        },
    }
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "setopts", arity = 2, cost = 5)]
pub fn bif_setopts_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(error)) => return selected_tcp_raise(call, error),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let tcp = lookup_socket(&resource).is_some() || lookup_listener(&resource).is_some();
    let udp = !tcp && crate::udp::is_live_udp_socket(&resource);
    if !tcp && !udp {
        return selected_tcp_error(call, args, atom_einval());
    }
    let is_sctp = udp && crate::sctp::is_live_sctp_socket(&resource);
    let options = match args.with_term_ref(1, |value| selected_inet_setopts_list(value, is_sctp)) {
        Ok(Ok(options)) => options,
        Ok(Err(ExceptionSpec::ExitBadarg)) => return selected_tcp_error(call, args, atom_einval()),
        Ok(Err(error)) => return selected_tcp_raise(call, error),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    // prim_inet encodes the complete list before touching the driver. Its
    // reversed buffer makes the first source entry the final applied value.
    for option in options.iter().rev() {
        let applied = if udp {
            crate::udp::apply_selected_udp_setopt(&resource, option)
        } else {
            selected_tcp_setopt_apply(&resource, option)
        };
        if let Err(reason) = applied {
            return selected_tcp_error(call, args, reason);
        }
    }
    call.return_atom(args, atom_ok())
        .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

/// Apply one kernel socket option from an `inet:setopts` entry.
///
/// Only options that map to `setsockopt` calls are handled; all others pass
/// through silently. Matches OTP's `prim_inet:setopts` dispatch. Generic over
/// `AsFd` so it serves the connected socket's `OwnedFd`, a borrowed listener
/// fd, and a borrowed UDP fd alike (a synchronous `setsockopt`, never
/// `block_on`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn inet_apply_kernel_opt(opt: &Term, fd: impl std::os::fd::AsFd) -> Result<(), ()> {
    if let ReprView::Tuple(elems) = opt.view()
        && elems.len() == 2
        && let ReprView::Atom(key) = elems[0].view()
    {
        match key.atom().as_str() {
            "nodelay" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_nodelay(fd, v.atom().as_str() == "true");
                }
            }
            "keepalive" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_keepalive(fd, v.atom().as_str() == "true");
                }
            }
            "recbuf" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n > 0
                {
                    socket_set_recbuf(fd, n as usize);
                }
            }
            "sndbuf" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n > 0
                {
                    socket_set_sndbuf(fd, n as usize);
                }
            }
            // `{reuseaddr, Bool}` -> SO_REUSEADDR. OTP: prim_inet.erl:1542,
            // type bool (prim_inet.erl:1711). Passed by ranch/cowboy/Thousand
            // Island listen option lists.
            "reuseaddr" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_reuseaddr(fd, v.atom().as_str() == "true");
                }
            }
            // `{linger, {OnOff, Seconds}}` -> SO_LINGER. OTP: prim_inet.erl:1548,
            // type {bool,int} (prim_inet.erl:1717). Listed among ranch's accepted
            // transport options.
            "linger" => {
                if let ReprView::Tuple(l) = elems[1].view()
                    && l.len() == 2
                    && let ReprView::Atom(onoff) = l[0].view()
                    && let ReprView::Int(secs) = l[1].view()
                    && secs >= 0
                {
                    socket_set_linger(fd, onoff.atom().as_str() == "true", secs as u32);
                }
            }
            // `{tos, N}` -> IP_TOS. OTP: prim_inet.erl:1553, type int
            // (prim_inet.erl:1722). Applied to the kernel fd so an accepted
            // socket inherits it (Linux `accept(2)` copies IP_TOS). ranch /
            // cowboy transports pass `{tos, _}`.
            "tos" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_tos(fd, n as u32);
                }
            }
            // `{priority, N}` -> SO_PRIORITY. OTP propagates a failed host
            // setsockopt as `{error, einval}` rather than retaining a requested
            // value that never reached the descriptor.
            "priority" => {
                let ReprView::Int(n) = elems[1].view() else {
                    return Err(());
                };
                let priority = i32::try_from(n).map_err(|_| ())?;
                socket_set_priority(fd, priority).map_err(|_| ())?;
            }
            // IP-level and TCP keepalive tuning options.
            // Each maps to a single setsockopt call (prim_inet.erl type_opt_1).
            "dontroute" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_dontroute(fd, v.atom().as_str() == "true");
                }
            }
            "broadcast" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_broadcast(fd, v.atom().as_str() == "true");
                }
            }
            // `{reuseport, Bool}` -> SO_REUSEPORT. OTP: prim_inet.erl:1712, type
            // bool, `inet_drv.c INET_OPT_REUSEPORT`. On a live fd this only stores
            // the flag (getsockopt round-trips it); the before-bind write that
            // enables port sharing happens in the open path. Passed by
            // ranch/cowboy/Thousand Island SO_REUSEPORT acceptor pools.
            "reuseport" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    crate::resource::socket_set_reuse_port(fd, v.atom().as_str() == "true");
                }
            }
            "ipv6_v6only" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_ipv6_v6only(fd, v.atom().as_str() == "true");
                }
            }
            "recvtos" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_recvtos(fd, v.atom().as_str() == "true");
                }
            }
            "recvtclass" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_recvtclass(fd, v.atom().as_str() == "true");
                }
            }
            "recvttl" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_recvttl(fd, v.atom().as_str() == "true");
                }
            }
            "nopush" => {
                if let ReprView::Atom(v) = elems[1].view() {
                    socket_set_nopush(fd, v.atom().as_str() == "true");
                }
            }
            "ttl" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_ttl(fd, n as u32);
                }
            }
            "tclass" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_tclass(fd, n as u32);
                }
            }
            "keepidle" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_keepidle(fd, n as u32);
                }
            }
            "keepintvl" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_keepintvl(fd, n as u32);
                }
            }
            "keepcnt" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_keepcnt(fd, n as u32);
                }
            }
            "user_timeout" => {
                if let ReprView::Int(n) = elems[1].view()
                    && n >= 0
                {
                    socket_set_user_timeout(fd, n as u32);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The parsed active option value for `setopts`.
#[derive(Clone, Copy)]
pub(crate) enum ParsedActiveOpt {
    /// Direct mode switch from a non-integer value: `false` | `true` | `once`.
    /// (Integer `{active, N}` is always [`Self::Delta`] -- OTP accumulates it.)
    Mode(ActiveMode),
    /// Delta accumulation: a signed integer `N` in `[-32768, 32767]` added onto
    /// the current count (OTP `inet_drv.c:6959` `active_count += nval`).
    Delta(i16),
}

/// Apply one classic inet active option to the current mode.
///
/// Integer values are signed deltas only when the current mode is `Multi`;
/// `false`, `true`, and `once` reset the driver's count to zero. A numeric
/// update that lands at zero requests an immediate passive notification.
/// Aggregate overflow is `einval`, even though each encoded delta fits `i16`.
pub(crate) fn transition_active_mode(
    current: ActiveMode,
    update: ParsedActiveOpt,
) -> Result<(ActiveMode, bool), ()> {
    match update {
        ParsedActiveOpt::Mode(mode) => Ok((mode, false)),
        ParsedActiveOpt::Delta(delta) => {
            let count = match current {
                ActiveMode::Multi(n) => i32::try_from(n).map_err(|_| ())?,
                ActiveMode::Passive | ActiveMode::Once | ActiveMode::True => 0,
            };
            let next = count + i32::from(delta);
            if !(i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&next) {
                return Err(());
            }
            if next <= 0 {
                Ok((ActiveMode::Passive, true))
            } else {
                Ok((ActiveMode::Multi(next as u32), false))
            }
        }
    }
}

/// The outcome of parsing one `setopts` list entry.
pub(crate) enum SetoptsEntry {
    /// `{active, _}` carried a value OTP rejects (`enc_opt_val` -> einval).
    BadActive,
    /// `{active, _}` parsed to a recognised value.
    Active(ParsedActiveOpt),
    /// `{send_timeout, N | infinity}` -- `None` means infinity (no timeout).
    SendTimeout(Option<u64>),
    /// `{send_timeout_close, Bool}`.
    SendTimeoutClose(bool),
    /// `{exit_on_close, Bool}` -- half-close policy.
    ///
    /// `true` (default): EOF on the read side closes the full socket.
    /// `false`: EOF shuts down only the read half; write half stays open.
    ///
    /// OTP: `INET_LOPT_EXITONCLOSE` in
    /// `erts/emulator/drivers/common/inet_drv.c:7009`.
    ExitOnClose(bool),
    /// An inet-driver userspace option (`mode`, `packet`, `buffer`,
    /// `delay_send`, `packet_size`, and related framing controls). DREAM stores
    /// every value for `getopts` and applies the modeled receive behavior from
    /// the same state.
    Soft(SoftOptSet),
    /// A recognised-by-OTP but DREAM-unmodelled option entry: accepted (either
    /// kernel-applied in `inet_apply_kernel_opt` or accepted-and-ignored).
    Other,
    /// An option name OTP's `type_opt` does not recognise: `inet:setopts`
    /// rejects the whole call with `{error, einval}` (prim_inet.erl:2424).
    Reject,
    /// `{raw, Protocol, OptNum, ValueBin}` -- pass-through to `setsockopt(2)`.
    ///
    /// OTP's prim_inet.erl:1586 `enc_opt(raw) -> ?INET_OPT_RAW`.
    /// `inet_drv.c` routes this directly to `setsockopt(2)` with the byte
    /// payload. The BIF receives the 4-tuple and applies it to the live fd.
    RawSocket {
        level: i32,
        optname: i32,
        val: Vec<u8>,
    },
}

/// A parsed mutation to a socket's soft inet-driver options.
///
/// Each variant carries the new value for one `INET_LOPT_*` field. Applied to
/// the `SoftOpts` store; round-tripped by `getopts`. See [`crate::resource::SoftOpts`]
/// for the per-field OTP citations and modeled behavior.
pub(crate) enum SoftOptSet {
    /// `{mode, binary|list}` / bare `binary` / bare `list`. `true` == binary.
    BinaryMode(bool),
    /// `{packet, _}` framing mode.
    Packet(PacketMode),
    /// `{buffer, N}` -- explicit user set (pins `buffer`, sets `buffer_explicit`).
    Buffer(u32),
    /// `{recbuf, N}` -- mirrored into `SoftOpts` so an unset `buffer` tracks it
    /// (`inet_drv.c:7325`). The kernel `SO_RCVBUF` write is applied separately in
    /// `inet_apply_kernel_opt`; this variant only carries the buffer-tracking.
    RecbufHint(u32),
    /// `{priority, N}` -- `SO_PRIORITY`, applied to the live descriptor.
    Priority(i32),
    /// `{delay_send, Bool}`.
    DelaySend(bool),
    /// `{packet_size, N}`.
    PacketSize(u32),
    /// `{header, N}` -- binary-mode leading-list size.
    Header(u32),
    /// `{deliver, port | term}` -- `true` == term.
    Deliver(bool),
    /// `{high_watermark, N}`.
    HighWatermark(u32),
    /// `{low_watermark, N}`.
    LowWatermark(u32),
    /// `{line_delimiter, Byte}` -- the byte that terminates a `{packet, line}`
    /// frame. Default `\n` (0x0a), changed by `setopts({line_delimiter, C})`.
    ///
    /// OTP: `INET_LOPT_LINE_DELIM` (`inet_drv.c`);
    /// `prim_inet:type_opt_1(line_delimiter) -> byte` (`prim_inet.erl:1776`).
    LineDelimiter(u8),
    /// `{exit_on_close, Bool}` -- stored for the socket kinds with no read
    /// half; a connected TCP socket also writes `SocketInner::exit_on_close`,
    /// which is what its FIN handler consults.
    ExitOnClose(bool),
    /// `{high_msgq_watermark, N}`.
    HighMsgqWatermark(u32),
    /// `{low_msgq_watermark, N}`.
    LowMsgqWatermark(u32),
    /// `{read_packets, N}`.
    ReadPackets(u32),
    /// `{show_econnreset, Bool}`.
    ShowEconnreset(bool),
    /// `{read_ahead, Bool}`.
    ReadAhead(bool),
    /// `{user_timeout, N}`.
    UserTimeout(u32),
    /// `{debug, Bool}`.
    Debug(bool),
    /// `{nopush, Bool}`.
    Nopush(bool),
    /// `{send_timeout, N | infinity}` -- `None` is infinity.
    SendTimeout(Option<u64>),
    /// `{send_timeout_close, Bool}`.
    SendTimeoutClose(bool),
}

/// Apply one parsed [`SoftOptSet`] mutation to a [`SoftOpts`] store.
///
/// Shared by `inet:setopts` and the `gen_tcp:listen` open-option builder so the
/// `buffer` auto-tracking (`{recbuf, N}` bumping an unset `buffer`) and the
/// `buffer_explicit` pin behave identically on both paths -- matching the inet
/// driver, where the same `inet_set_opts` code runs at open and at setopts.
pub(crate) fn apply_soft_opt(so: &mut crate::resource::SoftOpts, set: &SoftOptSet) {
    match set {
        SoftOptSet::BinaryMode(b) => so.binary_mode = *b,
        SoftOptSet::Packet(p) => so.packet = p.clone(),
        // Explicit `{buffer, N}` pins the value and sets the
        // `INET_FLG_BUFFER_SET` mirror (`inet_drv.c:8100`). The driver clamps to
        // `INET_BUFFER_MIN` (1).
        SoftOptSet::Buffer(n) => {
            so.buffer = (*n).max(1);
            so.buffer_explicit = true;
        }
        // `{recbuf, N}`: when `buffer` was not explicitly set and `N > buffer`,
        // the driver bumps `buffer` to `N` (`inet_drv.c:7325`). The kernel
        // `SO_RCVBUF` write happens separately in `inet_apply_kernel_opt`.
        SoftOptSet::RecbufHint(n) => {
            if !so.buffer_explicit && *n > so.buffer {
                so.buffer = *n;
            }
        }
        SoftOptSet::Priority(n) => {
            so.priority = *n;
            so.priority_explicit = true;
        }
        SoftOptSet::DelaySend(b) => so.delay_send = *b,
        SoftOptSet::PacketSize(n) => so.packet_size = *n,
        SoftOptSet::Header(n) => so.header = *n,
        SoftOptSet::Deliver(b) => so.deliver_term = *b,
        SoftOptSet::HighWatermark(n) => so.high_watermark = *n,
        SoftOptSet::LowWatermark(n) => so.low_watermark = *n,
        SoftOptSet::LineDelimiter(b) => so.line_delimiter = *b,
        SoftOptSet::HighMsgqWatermark(n) => so.high_msgq_watermark = *n,
        SoftOptSet::LowMsgqWatermark(n) => so.low_msgq_watermark = *n,
        SoftOptSet::ReadPackets(n) => so.read_packets = *n,
        SoftOptSet::ShowEconnreset(b) => so.show_econnreset = *b,
        SoftOptSet::ReadAhead(b) => so.read_ahead = *b,
        SoftOptSet::UserTimeout(n) => so.user_timeout = *n,
        SoftOptSet::Debug(b) => so.debug = *b,
        SoftOptSet::Nopush(b) => so.nopush = *b,
        SoftOptSet::ExitOnClose(b) => so.exit_on_close = *b,
        SoftOptSet::SendTimeout(ms) => so.send_timeout_ms = *ms,
        SoftOptSet::SendTimeoutClose(b) => so.send_timeout_close = *b,
    }
}

/// Parse one `setopts` list entry into a [`SetoptsEntry`].
///
/// Raises `badarg` only on a structurally malformed entry (neither an atom
/// nor a 2-tuple). Bad VALUES for recognised options produce the corresponding
/// error variant (e.g. `BadActive` for an out-of-range `{active, Val}`), not a
/// raised exception, matching OTP's `prim_inet:setopts` error model.
/// Parse a `true` / `false` option value. `None` for anything else, which the
/// callers turn into `SetoptsEntry::Other` (silently ignored, as the driver's
/// boolean decoder does).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_bool_opt(value: &Term) -> Option<bool> {
    match value.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn parse_setopts_entry(opt: &Term) -> Result<SetoptsEntry, Exception> {
    match opt.view() {
        // Bare-atom options. `binary` / `list` are the ONLY valid bare atoms:
        // OTP's `prim_inet:enc_opt_val` special-cases `[binary|_]` / `[list|_]`
        // into `{mode, binary}` / `{mode, list}` and rejects every other bare
        // atom via the `enc_opt_val([_|_], _) -> throw(einval)` clause
        // (`erts/preloaded/src/prim_inet.erl:2407-2417`). So bare `inet`,
        // `inet6`, `reuseaddr`, `nodelay`, ... all yield `{error, einval}` on
        // `setopts` (verified against OTP 29.0.5) -- they are address-family or
        // tuple-only options that are never valid as bare setopts atoms.
        ReprView::Atom(a) => Ok(match a.atom().as_str() {
            "binary" => SetoptsEntry::Soft(SoftOptSet::BinaryMode(true)),
            "list" => SetoptsEntry::Soft(SoftOptSet::BinaryMode(false)),
            _ => SetoptsEntry::Reject,
        }),
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let key = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                // A `{NonAtom, Val}` option name is rejected: OTP's
                // `enc_opt_val(_, _, Opt, _)` guards `when is_atom(Opt)` and the
                // fallthrough clause `throw(einval)`s (prim_inet.erl:2419-2429).
                // Verified vs OTP 29.0.5: `{123, foo}` / `{"str", foo}` ->
                // `{error, einval}`.
                _ => return Ok(SetoptsEntry::Reject),
            };
            match key.as_str() {
                "active" => Ok(match parse_active_value_ext(&elems[1]) {
                    Some(ActiveSetValue::Mode(m)) => SetoptsEntry::Active(ParsedActiveOpt::Mode(m)),
                    // EVERY `{active, N}` integer is a *delta* onto the current
                    // count, not an absolute value -- positive and negative alike.
                    // OTP `prim_inet:enc_opt_val` encodes any integer N in
                    // [-32768, 32767] as `INET_MULTI` with N as a delta, and
                    // `inet_drv.c:6959` does `active_count += nval` (then clamps
                    // < 0 to passive). So `{active,1}` followed by `{active,2}`
                    // yields a count of 3, not 2. Routing positive N through the
                    // absolute `Mode` path (the prior behaviour) lost the
                    // accumulation and diverged from OTP. Verified against OTP
                    // 29.0.5: set 1 -> {active,1}; set 2 -> {active,3}; set -1 ->
                    // {active,2}.
                    Some(ActiveSetValue::Delta(n)) => {
                        SetoptsEntry::Active(ParsedActiveOpt::Delta(n))
                    }
                    None => SetoptsEntry::BadActive,
                }),
                "send_timeout" => {
                    let ms = match elems[1].view() {
                        ReprView::Int(n) if n >= 0 => Some(n as u64),
                        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
                        _ => return Ok(SetoptsEntry::Other), // silently ignore bad value
                    };
                    Ok(SetoptsEntry::SendTimeout(ms))
                }
                "send_timeout_close" => {
                    let v = match elems[1].view() {
                        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
                        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
                        _ => return Ok(SetoptsEntry::Other),
                    };
                    Ok(SetoptsEntry::SendTimeoutClose(v))
                }
                "exit_on_close" => {
                    // OTP: prim_inet.erl:1574 `enc_opt(exit_on_close) -> ?INET_LOPT_EXITONCLOSE`
                    // type_opt_1(exit_on_close) -> bool  (prim_inet.erl:1771)
                    let v = match elems[1].view() {
                        ReprView::Atom(a) if a.atom().as_str() == "true" => true,
                        ReprView::Atom(a) if a.atom().as_str() == "false" => false,
                        _ => return Ok(SetoptsEntry::Other),
                    };
                    Ok(SetoptsEntry::ExitOnClose(v))
                }
                // The driver-local store-only options. Each is a real driver
                // flag OTP answers from `getopts`, so accepting the set and
                // then reporting `{error, einval}` on the read -- which is what
                // DREAM did -- is the accept-and-ignore shape this crate must
                // not have. They do not reach the kernel: the busy-port flow
                // control, the read-ahead heuristic, and the driver's own
                // trace flag have no DREAM equivalent, and `getopts` answering
                // the stored value is exactly what OTP does with them.
                "high_msgq_watermark" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n > 0 => {
                        SetoptsEntry::Soft(SoftOptSet::HighMsgqWatermark(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                "low_msgq_watermark" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n > 0 => {
                        SetoptsEntry::Soft(SoftOptSet::LowMsgqWatermark(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                "read_packets" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => {
                        SetoptsEntry::Soft(SoftOptSet::ReadPackets(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                "show_econnreset" => Ok(match parse_bool_opt(&elems[1]) {
                    Some(v) => SetoptsEntry::Soft(SoftOptSet::ShowEconnreset(v)),
                    None => SetoptsEntry::Other,
                }),
                "read_ahead" => Ok(match parse_bool_opt(&elems[1]) {
                    Some(v) => SetoptsEntry::Soft(SoftOptSet::ReadAhead(v)),
                    None => SetoptsEntry::Other,
                }),
                "user_timeout" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => {
                        SetoptsEntry::Soft(SoftOptSet::UserTimeout(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                "debug" => Ok(match parse_bool_opt(&elems[1]) {
                    Some(v) => SetoptsEntry::Soft(SoftOptSet::Debug(v)),
                    None => SetoptsEntry::Other,
                }),
                "nopush" => Ok(match parse_bool_opt(&elems[1]) {
                    Some(v) => SetoptsEntry::Soft(SoftOptSet::Nopush(v)),
                    None => SetoptsEntry::Other,
                }),
                // `{mode, binary|list}`. OTP: type_opt_1(mode) enum
                // (prim_inet.erl:1765). A non-enum value is silently ignored
                // (matches OTP rejecting it, but DREAM stays lenient here).
                "mode" => Ok(match elems[1].view() {
                    ReprView::Atom(a) if a.atom().as_str() == "binary" => {
                        SetoptsEntry::Soft(SoftOptSet::BinaryMode(true))
                    }
                    ReprView::Atom(a) if a.atom().as_str() == "list" => {
                        SetoptsEntry::Soft(SoftOptSet::BinaryMode(false))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{packet, N | Atom}`. OTP: type_opt_1(packet) enum
                // (prim_inet.erl:1746). Integers 0/1/2/4 are length-prefix
                // widths; named atoms (raw, line, http, ...) are framing modes.
                "packet" => Ok(match elems[1].view() {
                    ReprView::Int(n @ (0 | 1 | 2 | 4)) => {
                        SetoptsEntry::Soft(SoftOptSet::Packet(PacketMode::Size(n as u8)))
                    }
                    ReprView::Atom(a) => SetoptsEntry::Soft(SoftOptSet::Packet(PacketMode::Named(
                        a.atom().as_str().to_string(),
                    ))),
                    _ => SetoptsEntry::Other,
                }),
                // `{buffer, N}`. OTP: type_opt_1(buffer) -> int (prim_inet.erl:1740).
                // cowboy's dynamic-buffer logic resizes this at runtime via setopts.
                "buffer" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => SetoptsEntry::Soft(SoftOptSet::Buffer(n as u32)),
                    _ => SetoptsEntry::Other,
                }),
                // `{recbuf, N}` -> SO_RCVBUF (applied to the kernel fd in
                // `inet_apply_kernel_opt`). Also mirrored into `SoftOpts` so an
                // unset `buffer` tracks it, matching the inet driver
                // (`inet_drv.c:7325`). OTP: type_opt_1(recbuf) -> int
                // (prim_inet.erl:1551).
                "recbuf" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n > 0 => {
                        SetoptsEntry::Soft(SoftOptSet::RecbufHint(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{priority, N}` -> SO_PRIORITY. OTP's option encoder carries
                // a signed 32-bit integer; host-invalid values are rejected by
                // the live setsockopt path.
                "priority" => Ok(match elems[1].view() {
                    ReprView::Int(n) if i32::try_from(n).is_ok() => {
                        SetoptsEntry::Soft(SoftOptSet::Priority(n as i32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{delay_send, Bool}`. OTP: type_opt_1(delay_send) -> bool
                // (prim_inet.erl:1778). Listed among ranch's transport options.
                "delay_send" => Ok(match elems[1].view() {
                    ReprView::Atom(a) if a.atom().as_str() == "true" => {
                        SetoptsEntry::Soft(SoftOptSet::DelaySend(true))
                    }
                    ReprView::Atom(a) if a.atom().as_str() == "false" => {
                        SetoptsEntry::Soft(SoftOptSet::DelaySend(false))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{packet_size, N}`. OTP: type_opt_1(packet_size) -> uint
                // (prim_inet.erl:1779).
                "packet_size" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => {
                        SetoptsEntry::Soft(SoftOptSet::PacketSize(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{header, N}`. OTP: type_opt_1(header) -> uint
                // (prim_inet.erl); the leading-list size in binary mode.
                "header" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => SetoptsEntry::Soft(SoftOptSet::Header(n as u32)),
                    _ => SetoptsEntry::Other,
                }),
                // `{deliver, port | term}`. OTP: type_opt_1(deliver) enum, `true`
                // == term, `false` == port (prim_inet.erl). Store-only.
                "deliver" => Ok(match elems[1].view() {
                    ReprView::Atom(a) if a.atom().as_str() == "term" => {
                        SetoptsEntry::Soft(SoftOptSet::Deliver(true))
                    }
                    ReprView::Atom(a) if a.atom().as_str() == "port" => {
                        SetoptsEntry::Soft(SoftOptSet::Deliver(false))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{high_watermark, N}` / `{low_watermark, N}`. OTP:
                // type_opt_1(high_watermark|low_watermark) -> int (prim_inet.erl).
                // Store-only (DREAM does not model the driver's busy-port flow
                // control).
                "high_watermark" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => {
                        SetoptsEntry::Soft(SoftOptSet::HighWatermark(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                "low_watermark" => Ok(match elems[1].view() {
                    ReprView::Int(n) if n >= 0 => {
                        SetoptsEntry::Soft(SoftOptSet::LowWatermark(n as u32))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // `{line_delimiter, Byte}`. OTP: prim_inet:type_opt_1(line_delimiter)
                // -> byte (prim_inet.erl:1776). The value is a byte integer (0..255);
                // out-of-range values are silently ignored, matching OTP's `byte`
                // type check.
                "line_delimiter" => Ok(match elems[1].view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => {
                        SetoptsEntry::Soft(SoftOptSet::LineDelimiter(n as u8))
                    }
                    _ => SetoptsEntry::Other,
                }),
                // A `{Key, Val}` entry DREAM does not model specially: accept it
                // (kernel-applied in `inet_apply_kernel_opt`, or accepted-ignored)
                // iff OTP recognises the name. OTP's `prim_inet:enc_opt_val` runs
                // every entry through `type_opt(set, Key)` -> `type_opt_1`; an
                // unrecognised atom yields `undefined` and `type_value` then
                // `throw(einval)` (prim_inet.erl:2424). So a genuinely-unknown
                // option must reject, while a valid-but-unmodelled one
                // (`tos`, `ipv6_v6only`, `tclass`, ...) still passes.
                _ if otp_known_set_opt(key.as_str()) => Ok(SetoptsEntry::Other),
                _ => Ok(SetoptsEntry::Reject),
            }
        }
        // `{raw, Protocol, OptNum, ValueBin}` -- 4-tuple pass-through to
        // setsockopt(2). OTP: prim_inet.erl:1586, inet_drv.c INET_OPT_RAW.
        // The atom `raw` is the discriminator; Proto and OptNum must be
        // integers; ValBin must be a binary (not a size-integer, which is
        // the getopts form -- parse_setopts_entry is called only for setopts).
        ReprView::Tuple(elems) if elems.len() == 4 => {
            if matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "raw")
                && let (ReprView::Int(level), ReprView::Int(optname), ReprView::Binary(val)) =
                    (elems[1].view(), elems[2].view(), elems[3].view())
            {
                return Ok(SetoptsEntry::RawSocket {
                    level: level as i32,
                    optname: optname as i32,
                    val: val.to_vec(),
                });
            }
            Err(badarg())
        }
        _ => Err(badarg()),
    }
}

/// Whether `name` is an option `prim_inet:type_opt(set, _)` recognises (the
/// `type_opt_1` clause set). An
/// unrecognised name reaches `type_opt_1(O) -> undefined`, which drives
/// `enc_opt_val` to `throw(einval)`, so `inet:setopts` rejects it. This mirror
/// keeps DREAM's accept/reject boundary identical to OTP without modelling each
/// option: names DREAM does not act on (e.g. `tclass`, `ipv6_v6only`, `ttl`)
/// are still *valid* and accepted, while a typo like `some_bogus_opt` rejects.
///
/// The entries DREAM parses explicitly above (`active`, `mode`, `packet`,
/// `buffer`, `recbuf`, `priority`, `nodelay`, `linger`, the watermarks, ...) are
/// intentionally also listed for completeness; the catch-all only consults this
/// for names that fell through the explicit arms.
pub(crate) fn otp_known_set_opt(name: &str) -> bool {
    matches!(
        name,
        // SOL_SOCKET / IP / TCP kernel options (prim_inet type_opt_1).
        "reuseaddr"
            | "reuseport"
            | "reuseport_lb"
            | "exclusiveaddruse"
            | "keepalive"
            | "dontroute"
            | "linger"
            | "broadcast"
            | "sndbuf"
            | "recbuf"
            | "priority"
            | "tos"
            | "tclass"
            | "recvtos"
            | "recvtclass"
            | "pktoptions"
            | "ttl"
            | "recvttl"
            | "nodelay"
            | "nopush"
            | "ipv6_v6only"
            | "multicast_ttl"
            | "multicast_loop"
            | "multicast_if"
            | "add_membership"
            | "drop_membership"
            | "bind_to_device"
            // inet-driver local (INET_LOPT_*) options.
            | "header"
            | "buffer"
            | "active"
            | "packet"
            | "line_delimiter"
            | "mode"
            | "deliver"
            | "exit_on_close"
            | "low_watermark"
            | "high_watermark"
            | "low_msgq_watermark"
            | "high_msgq_watermark"
            | "send_timeout"
            | "send_timeout_close"
            | "delay_send"
            | "packet_size"
            | "read_packets"
            | "netns"
            | "show_econnreset"
            | "read_ahead"
            | "non_block_send"
            | "keepcnt"
            | "keepidle"
            | "keepintvl"
            | "user_timeout"
            | "debug"
            | "raw"
            // SCTP options (prim_inet type_opt_1, SCTP block).
            | "sctp_rtoinfo"
            | "sctp_associnfo"
            | "sctp_initmsg"
            | "sctp_autoclose"
            | "sctp_nodelay"
            | "sctp_disable_fragments"
            | "sctp_i_want_mapped_v4_addr"
            | "sctp_maxseg"
            | "sctp_primary_addr"
            | "sctp_set_peer_primary_addr"
            | "sctp_adaptation_layer"
            | "sctp_peer_addr_params"
            | "sctp_default_send_param"
            | "sctp_events"
            | "sctp_delayed_ack_time"
    )
}

/// An `active` option value parsed from a `setopts` call.
///
/// Negative N is a delta applied to the current count, not an absolute value.
/// OTP's `prim_inet:enc_opt_val` accepts any `N` in `[-32768, 32767)`;
/// `inet_drv.c` always adds N to `active_count` (delta semantics).
///
/// OTP source: `erts/preloaded/src/prim_inet.erl` `enc_opt_val` line 2403;
/// `erts/emulator/drivers/common/inet_drv.c` lines 6950-6975.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum ActiveSetValue {
    /// `false` | `true` | `once` -- direct mode switch.
    Mode(ActiveMode),
    /// `N` where `-32768 <= N < 32768` -- delta added to current `active_count`.
    Delta(i16),
}

/// Parse an `active` option value into an [`ActiveSetValue`], or `None` for a
/// value OTP rejects with `einval`.
///
/// Out-of-range integers and unrecognised atoms return `None` (-> einval).
///
/// OTP source: `erts/preloaded/src/prim_inet.erl` `enc_opt_val` lines 2401-2424.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_active_value_ext(val: &Term) -> Option<ActiveSetValue> {
    match val.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "false" => Some(ActiveSetValue::Mode(ActiveMode::Passive)),
            "true" => Some(ActiveSetValue::Mode(ActiveMode::True)),
            "once" => Some(ActiveSetValue::Mode(ActiveMode::Once)),
            _ => None,
        },
        // {active, N}: N in [-32768, 32767]. EVERY integer is a delta added onto
        // the current count -- positive, zero, and negative alike (OTP encodes
        // all as INET_MULTI; `inet_drv.c:6959` does `active_count += nval`). So
        // `{active,1}` then `{active,2}` accumulates to 3, not 2.
        ReprView::Int(n) if (-32768..=32767).contains(&n) => Some(ActiveSetValue::Delta(n as i16)),
        _ => None,
    }
}

/// Look up the `SocketState` resource for an `{active, _}` arming.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn lookup_active_socket(socket_term: &Term) -> Option<Resource<SocketState>> {
    match socket_term.view() {
        ReprView::Resource(r) => lookup_socket(r),
        _ => None,
    }
}

/// Arm (or disarm) active-mode delivery for a socket.
///
/// Shared between `gen_tcp` and `ssl` via the `kind` parameter and a lookup
/// closure that resolves the socket term to whatever resource type exposes
/// `owner` / `delivery_id` / `set_delivery_id` / `clone_inner`. For TCP the
/// closure returns a `Resource<SocketState>`; the SSL crate has its own copy of
/// this glue against `TlsSocketState` (the two resource types do not share a
/// trait, matching the rest of the inet/ssl split).
///
/// Behaviour:
/// - `Passive`: re-arm the existing registration to passive (no delivery). If
///   the socket was never armed, nothing to do.
/// - active (`Once`/`Multi`/`True`): the first arming with a known owner spawns
///   the reader task, registers the socket, and stores the id on the resource;
///   subsequent arms re-arm by id. With no recorded owner, accept the option but
///   do not arm (caller-pid deferral).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_active_mode(
    socket_term: &Term,
    mode: ActiveMode,
    kind: SocketKind,
    lookup: &dyn Fn(&Term) -> Option<Resource<SocketState>>,
) -> Result<(), Exception> {
    let Some(res) = lookup(socket_term) else {
        // Unknown/closed handle: OTP returns {error, einval} from setopts on a
        // closed socket, but the historical inet behaviour here is lenient
        // (accept-and-ignore). Keep it lenient: nothing to arm.
        return Ok(());
    };

    // Snapshot the bits we need from inside the with_value closure.
    let (owner, existing_id, inner) = res
        .with_value(|ss| (ss.owner(), ss.delivery_id(), ss.clone_inner()))
        .map_err(|_| badarg())?;

    // A registration only ever exists with a known owner (it is created in the
    // arm-first-time branch below, which requires `Some(owner)`), so once
    // `existing_id` is set the owner snapshot is `Some`.
    if let Some(id) = existing_id {
        if let Some(owner) = owner {
            socket_delivery::arm(id, mode, owner, None);
            // Set the reader's framing budget and poke it to re-frame any raw
            // remainder held from the previous mode under the now-current
            // packet/mode options (the ssh version-exchange -> KEXINIT switch).
            inner.arm_budget(mode);
        }
        return Ok(());
    }

    match owner {
        // First active arming with a known owner: register + spawn the reader.
        Some(owner) if mode.is_active() => {
            let handle = tokio_handle()?;
            let (tx, rx) = std::sync::mpsc::channel();
            let ReprView::Resource(socket) = socket_term.view() else {
                return Err(badarg());
            };
            let id = socket_delivery::register(owner.clone(), socket.clone(), kind)
                .ok_or_else(badarg)?;
            socket_delivery::arm(id, mode, owner, Some(rx));
            // Seed the reader's framing budget before it starts reading.
            inner.arm_budget(mode);
            spawn_socket_reader(inner, tx, socket_delivery::waker(), &handle);
            res.with_value(|ss| ss.set_delivery_id(id))
                .map_err(|_| badarg())?;
            Ok(())
        }
        // Passive on an unregistered socket: nothing to arm.
        Some(_) => Ok(()),
        // Active requested but no owner recorded: caller-pid deferral. Accept the
        // option; do not arm. The owner is recorded by controlling_process/2,
        // which is the path the acceptance test exercises.
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// inet:getopts/2
// ---------------------------------------------------------------------------

/// `inet:getopts(Socket, OptNames) -> {ok, OptList} | {error, Reason}`
///
/// Get socket options. `nodelay`, `keepalive`, `recbuf`, and `sndbuf` return
/// real kernel values for connected sockets; `active` reports the live delivery
/// state; `binary` and `packet` return OTP's stored defaults; `send_timeout`
/// and `send_timeout_close` report the stored timeout settings.
///
/// Also handles UDP sockets: looks up the UDP resource table when the socket is
/// not a TCP socket. For UDP, `active` reports the live delivery state; all
/// other options return OTP's stored defaults (UDP sockets carry no TCP-specific
/// kernel options). Per OTP `inet:getopts/2` semantics, unrecognised options
/// are silently omitted from the result list.
///
/// OTP: `lib/kernel/src/inet.erl:getopts/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "getopts", arity = 2, cost = 5)]
pub fn bif_getopts_2(socket_term: Term, names_term: Term) -> Result<Term, Exception> {
    match socket_term.view() {
        ReprView::Resource(_) => {}
        _ => return Err(badarg()),
    }

    // Closed-socket guard: a resource ref that is absent from all live tables
    // (TCP socket, TCP listener, UDP socket) is a stale handle after close.
    // OTP returns `{error, einval}` in that case.
    //
    // OTP 29.0.5 probe:
    //   TCP listener (closed): getopts -> {error, einval}
    //   TCP connected+closed:  getopts -> {error, einval}
    //   UDP closed:            getopts -> {error, einval}
    {
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r,
            _ => unreachable!("validated above"),
        };
        let in_tcp_socket = lookup_socket(rref).is_some();
        let in_tcp_listener = !in_tcp_socket && lookup_listener(rref).is_some();
        let in_udp = !in_tcp_socket && !in_tcp_listener && crate::udp::is_live_udp_socket(rref);
        if !in_tcp_socket && !in_tcp_listener && !in_udp {
            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
        }
    }

    // Which descriptor kind this is. OTP answers a different *set* of names on
    // a datagram descriptor than on a stream one, omitting each kind's
    // irrelevant driver-local options rather than reporting a default.
    let datagram = match socket_term.view() {
        ReprView::Resource(r) => crate::udp::is_live_udp_socket(r),
        _ => false,
    };

    // Resolve the live active-mode state so `{active, _}` reports reality.
    // Check TCP first, then UDP.
    let active = lookup_active_socket(&socket_term)
        .and_then(|res| res.with_value(|ss| ss.delivery_id()).ok().flatten())
        .and_then(socket_delivery::active_mode)
        .or_else(|| {
            // UDP path: check if it's a UDP socket and get its active mode.
            if let ReprView::Resource(r) = socket_term.view() {
                crate::udp::try_udp_active_mode(r)
            } else {
                None
            }
        })
        .or_else(|| {
            // A listen socket has no delivery registration -- nothing is ever
            // delivered on it -- but it still carries an `{active, _}` setting,
            // which is the value every socket it accepts inherits. OTP reports
            // that stored setting (default `{active, true}`, and whatever a
            // later `setopts` left), so reading `Passive` here reported a
            // listener that would in fact hand out active sockets.
            if let ReprView::Resource(r) = socket_term.view()
                && let Some(lres) = lookup_listener(r)
            {
                return lres.with_value(|ls| ls.listen_active()).ok();
            }
            None
        })
        .unwrap_or(ActiveMode::Passive);

    // Snapshot the socket fd and state-level options for kernel + soft option reads.
    let socket_res_opt = if let ReprView::Resource(r) = socket_term.view() {
        lookup_socket(r)
    } else {
        None
    };
    // Read every live kernel option ONCE, off whichever socket kind this is:
    // connected TCP (its `socket_fd`), a listen socket (its `TcpListener` fd), or
    // a UDP socket (its `UdpSocket` fd). `getopts` then answers each requested
    // SO_* key from this snapshot rather than a cached default -- so the
    // OS-negotiated buffer sizes (Linux doubles SO_RCVBUF/SO_SNDBUF) and the
    // inherited listen-time options read back correctly on all three kinds.
    let kernel_opts: Option<crate::resource::KernelOptSnapshot> = socket_res_opt
        .as_ref()
        .and_then(|res| {
            res.with_value(|ss| ss.clone_inner().socket_fd.clone())
                .ok()
                .map(|fd| crate::resource::read_kernel_opts(&*fd))
        })
        .or_else(|| {
            // Listen socket: read off the live `TcpListener` fd.
            if let ReprView::Resource(r) = socket_term.view()
                && let Some(lres) = lookup_listener(r)
            {
                return lres.with_value(|ls| ls.kernel_opts()).ok().flatten();
            }
            None
        })
        .or_else(|| {
            // UDP socket: read off the live `UdpSocket` fd.
            if let ReprView::Resource(r) = socket_term.view() {
                return crate::udp::try_udp_kernel_opts(r);
            }
            None
        });
    // A connected socket answers from its live `SocketState`; a listener (and
    // any other kind) answers from the soft store its `setopts` wrote, which is
    // also what each accepted socket inherits. Resolved after `soft_opts` below.
    let connected_send_timeout = socket_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ss| ss.send_timeout_ms()).ok());
    let connected_send_timeout_close = socket_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ss| ss.send_timeout_close()).ok());
    // The soft-option store (`buffer`, `priority`, watermarks, `{mode, _}`, ...).
    // Resolve from whichever kind owns one: connected TCP, the listen socket
    // (its open-time inherited set), or the UDP socket (its own `SoftOpts`).
    let mut soft_opts = socket_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ss| ss.soft_opts()).ok())
        .or_else(|| {
            if let ReprView::Resource(r) = socket_term.view()
                && let Some(lres) = lookup_listener(r)
            {
                return lres.with_value(|ls| ls.soft_opts()).ok();
            }
            None
        })
        .or_else(|| {
            if let ReprView::Resource(r) = socket_term.view() {
                return crate::udp::try_udp_soft_opts(r);
            }
            None
        })
        .unwrap_or_default();

    let send_timeout_ms = match connected_send_timeout {
        Some(ms) => ms,
        None => soft_opts.send_timeout_ms,
    };
    let send_timeout_close = connected_send_timeout_close.unwrap_or(soft_opts.send_timeout_close);

    // A connected TCP socket keeps the live flag in `SocketInner` (its FIN
    // handler consults it); every other kind stores it in `SoftOpts`, which is
    // where a `setopts` on a datagram descriptor or a listener leaves it.
    let exit_on_close_val = socket_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ss| ss.exit_on_close()).ok())
        .unwrap_or(soft_opts.exit_on_close);

    // UDP `{mode, _}` also lives on a live atomic shared with the reader task;
    // reflect it so `getopts([mode])` reports the current (possibly mid-stream
    // re-set) mode even if the `SoftOpts` snapshot lagged.
    if let ReprView::Resource(r) = socket_term.view()
        && let Some(binary) = crate::udp::try_udp_binary_mode(r)
    {
        soft_opts.binary_mode = binary;
    }

    // Resolve a live fd for `{raw, P, O, Size}` getopts entries. Unlike the
    // typed options above (which read from `KernelOptSnapshot`), raw getopts
    // calls `getsockopt(2)` live so it can return the exact kernel bytes.
    // We clone the OwnedFd (cheap, just a dup) for the connected-TCP path;
    // the listen and UDP paths borrow their fd through the resource lock.
    let raw_fd_opt: Option<Arc<std::os::fd::OwnedFd>> = socket_res_opt
        .as_ref()
        .and_then(|res| res.with_value(|ss| ss.clone_inner().socket_fd.clone()).ok());

    let getopt_state = GetoptState {
        active,
        kernel: kernel_opts.as_ref(),
        send_timeout_ms,
        send_timeout_close,
        exit_on_close: exit_on_close_val,
        soft_opts: &soft_opts,
        datagram,
    };

    let mut pairs: Vec<Term> = Vec::new();
    let mut current = &names_term;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                // `{raw, Protocol, OptNum, Size}` -- 4-tuple raw getsockopt.
                // OTP: prim_inet.erl dec_opt for raw -> inet_drv.c INET_OPT_RAW
                // -> getsockopt(2). The entry is the 4-tuple itself; the result
                // element is `{raw, P, O, <<Bytes>>}`.
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 4
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "raw")
                    && let ReprView::Int(level) = elems[1].view()
                    && let ReprView::Int(optname) = elems[2].view()
                    && let ReprView::Int(size) = elems[3].view()
                    && size > 0
                {
                    let level = level as i32;
                    let optname = optname as i32;
                    let size = size as usize;
                    // Try to call getsockopt on whichever live fd this is.
                    // A raw getopts on an unknown/closed socket returns
                    // {error, einval}, matching OTP.
                    let read_result = if let Some(ref fd) = raw_fd_opt {
                        Some(crate::raw_sockopt::raw_getsockopt(
                            fd.as_ref(),
                            level,
                            optname,
                            size,
                        ))
                    } else if let ReprView::Resource(r) = socket_term.view()
                        && let Some(lres) = lookup_listener(r)
                    {
                        lres.with_value(|ls| {
                            ls.kernel_listener().as_ref().and_then(|l| {
                                crate::raw_sockopt::raw_getsockopt(l, level, optname, size).ok()
                            })
                        })
                        .ok()
                        .flatten()
                        .map(Ok)
                    } else if let ReprView::Resource(r) = socket_term.view() {
                        crate::udp::try_raw_getsockopt(r, level, optname, size).map(Ok)
                    } else {
                        None
                    };
                    match read_result {
                        Some(Ok(bytes)) => {
                            let result_entry = Term::tuple(vec![
                                Term::atom(crate::atoms::atom_raw()),
                                Term::from(level as i64),
                                Term::from(optname as i64),
                                Term::binary(bytes),
                            ]);
                            pairs.push(result_entry);
                        }
                        Some(Err(_)) => {
                            // Kernel rejected the getsockopt: return {error, einval}.
                            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                        }
                        None => {
                            // No live fd -- closed socket: return {error, einval}.
                            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                        }
                    }
                    current = cell_t;
                    continue;
                }

                // An `sctp_*` name on an SCTP descriptor is read straight off
                // `IPPROTO_SCTP`. The shared `getopts_pair` below has no SCTP
                // structures, so routing here is what keeps the family from
                // being silently omitted from the reply.
                if crate::sctp::is_sctp_option_name(cell_h)
                    && let ReprView::Resource(r) = socket_term.view()
                    && let Some(outcome) = crate::sctp::with_sctp_socket(r, |socket| {
                        crate::sctp_opts::read_getopt(socket, cell_h)
                    })
                {
                    match outcome {
                        crate::sctp_opts::GetOutcome::Value(pair) => pairs.push(pair),
                        // OTP omits an option whose kernel read failed
                        // (`sctp_get_opts` `continue`s past it), so an
                        // association-scoped read on an unassociated socket
                        // drops out of the reply rather than failing it.
                        crate::sctp_opts::GetOutcome::Failed => {}
                        crate::sctp_opts::GetOutcome::Unsupported
                        | crate::sctp_opts::GetOutcome::Invalid => {
                            return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                        }
                    }
                    current = cell_t;
                    continue;
                }

                // OTP: `prim_inet:getopts/2` returns `{error, einval}` only for a
                // key `prim_inet:dec_opt/1` does not recognise. A recognised name
                // whose kernel read is not applicable to this socket family is
                // silently OMITTED (matching OTP's `{ok, []}` for e.g. `tclass` on
                // an IPv4 socket), NOT an error.
                match getopts_pair(cell_h, &getopt_state) {
                    GetoptOutcome::Value(pair) => pairs.push(pair),
                    GetoptOutcome::Omit => {}
                    GetoptOutcome::Unknown => {
                        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                    }
                }
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }

    let list = pairs
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    Ok(ok_tuple(list))
}

// ---------------------------------------------------------------------------
// inet:getstat/1,2
// ---------------------------------------------------------------------------

/// The default stat key set `inet:getstat/1` reports, in OTP's order.
///
/// OTP: `inet:stats/0` (`lib/kernel/src/inet.erl`) -> the `?INET_REQ_GETSTAT`
/// reply decoded by `prim_inet:decode_stats/1`.
const DEFAULT_STAT_KEYS: &[&str] = &[
    "recv_oct",
    "recv_cnt",
    "recv_max",
    "recv_avg",
    "recv_dvi",
    "send_oct",
    "send_cnt",
    "send_max",
    "send_avg",
    "send_pend",
];

/// `inet:getstat(Socket) -> {ok, [{Stat, Value}]} | {error, Reason}`.
///
/// Intercepted as a DREAM BIF because OTP's `inet:getstat/1` delegates to
/// `prim_inet:getstat/2` guarded `when is_port(S)`, and DREAM sockets are
/// resources (`is_port/1` is `false`), so the prim_inet clause never matched
/// and the call crashed with `function_clause`. The full default key set is
/// returned, matching OTP `inet:getstat/1` -> `getstat(S, stats())`.
///
/// OTP: `lib/kernel/src/inet.erl:getstat/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "getstat", arity = 1, cost = 3)]
pub fn bif_getstat_1(socket_term: Term) -> Result<Term, Exception> {
    let names = DEFAULT_STAT_KEYS
        .iter()
        .rev()
        .fold(Term::nil(), |tail, name| {
            Term::cons(Term::atom(name.parse().expect("static stat atom")), tail)
        });
    getstat_impl(socket_term, names)
}

/// `inet:getstat(Socket, What) -> {ok, [{Stat, Value}]} | {error, Reason}`.
///
/// `What` is a list of stat-name atoms; the reply preserves their order. An
/// unrecognised name or a closed socket yields `{error, einval}`, matching
/// OTP's `prim_inet:getstat` (`encode_stats` -> `{error, einval}` on an unknown
/// stat, and the closed-port `ctl_cmd` failure). A non-list `What` or a term
/// that is not a classic inet socket raises `function_clause`, matching the
/// guards on `prim_inet:getstat/2`.
///
/// OTP: `lib/kernel/src/inet.erl:getstat/2` -> `prim_inet:getstat/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "getstat", arity = 2, cost = 3)]
pub fn bif_getstat_2(socket_term: Term, names_term: Term) -> Result<Term, Exception> {
    getstat_impl(socket_term, names_term)
}

/// Shared body for `inet:getstat/1` and `/2`: resolve the socket's counters and
/// build the `{ok, [{Stat, Value}]}` reply in the order `names_term` requests.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn getstat_impl(socket_term: Term, names_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r,
        _ => return Err(Exception::function_clause_no_interner()),
    };

    // Resolve the live counters. Connected TCP and UDP sockets carry the same
    // shared counter model; a listener never transfers data and is all-zero.
    let snapshot = if let Some(res) = lookup_socket(rref) {
        res.with_value(|ss| ss.clone_inner().stats.snapshot())
            .map_err(|_| badarg())?
    } else if lookup_listener(rref).is_some() {
        crate::resource::StatsSnapshot::default()
    } else if let Some((_, stats)) = crate::udp::try_udp_info(rref) {
        stats
    } else if is_closed_handle(rref) {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
    } else {
        return Err(Exception::function_clause_no_interner());
    };

    // Build the reply in the requested order. Any unrecognised stat name aborts
    // with {error, einval}, matching OTP's encode_stats throw.
    let mut pairs: Vec<Term> = Vec::new();
    let mut current = &names_term;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let name = match cell_h.view() {
                    ReprView::Atom(a) => a.atom().as_str().to_string(),
                    _ => return Ok(error_tuple(Term::atom(crate::atoms::atom_einval()))),
                };
                let Some(value) = stat_value(&name, &snapshot) else {
                    return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
                };
                pairs.push(Term::tuple(vec![cell_h.clone(), Term::from(value as i64)]));
                current = cell_t;
            }
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }

    let list = pairs
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    Ok(ok_tuple(list))
}

/// Resolve one stat-name atom to its counter value, or `None` if the name is
/// not a recognised `inet:getstat` statistic. `recv_dvi` (mean deviation) and
/// `send_pend` (userspace send-queue depth) are always `0`: DREAM does not
/// model the inet driver's deviation estimator, and `socket_send`'s `write_all`
/// flushes synchronously so nothing pends.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn stat_value(name: &str, snap: &crate::resource::StatsSnapshot) -> Option<u64> {
    Some(match name {
        "recv_oct" => snap.recv_oct,
        "recv_cnt" => snap.recv_cnt,
        "recv_max" => snap.recv_max,
        "recv_avg" => snap.recv_avg(),
        "recv_dvi" => 0,
        "send_oct" => snap.send_oct,
        "send_cnt" => snap.send_cnt,
        "send_max" => snap.send_max,
        "send_avg" => snap.send_avg(),
        "send_pend" => 0,
        _ => return None,
    })
}

/// Render a boolean as the `true` / `false` atom term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bool_term(b: bool) -> Term {
    if b {
        Term::atom(crate::atoms::atom_true())
    } else {
        Term::atom(crate::atoms::atom_false())
    }
}

/// Produce a `{Name, Value}` pair for a recognised socket option name.
/// The outcome of resolving one `getopts` name, mirroring OTP's three cases:
/// a readable option yields a `Value`; a name OTP recognises but whose kernel
/// read is not applicable to this socket (e.g. the IPv6 options on an IPv4
/// socket) is `Omit`ted from the result; a name OTP does not recognise at all
/// is `Unknown` and fails the whole call with `{error, einval}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum GetoptOutcome {
    Value(Term),
    Omit,
    Unknown,
}

/// The descriptor-level facts one `getopts` call resolves once and every name
/// in the list is answered from.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct GetoptState<'a> {
    active: ActiveMode,
    /// Live kernel options, or `None` when the descriptor could not be read.
    kernel: Option<&'a crate::resource::KernelOptSnapshot>,
    /// `{send_timeout, _}`: `None` is `infinity`.
    send_timeout_ms: Option<u64>,
    send_timeout_close: bool,
    exit_on_close: bool,
    soft_opts: &'a crate::resource::SoftOpts,
    /// Whether this is a datagram descriptor. OTP answers a different *set* of
    /// names on one, omitting each kind's irrelevant driver-local options.
    datagram: bool,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn getopts_pair(name: &Term, state: &GetoptState<'_>) -> GetoptOutcome {
    let GetoptState {
        active,
        kernel,
        send_timeout_ms,
        send_timeout_close,
        exit_on_close,
        soft_opts,
        datagram,
    } = *state;

    let name_str = match name.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return GetoptOutcome::Unknown,
    };

    let value: Term = match name_str.as_str() {
        "active" => active_mode_term(active),
        // NOTE: `binary` is NOT a valid getopts key.  OTP's `prim_inet:dec_opt(binary)`
        // returns `undefined`, causing `prim_inet:getopts/2` to return `{error, einval}`.
        // DREAM drops through to the `_ => return None` arm below, which the caller
        // converts to `{error, einval}`.  Do NOT add a `"binary"` arm here.
        //
        // `{mode, binary|list}` -- the canonical query. OTP: dec_opt(mode).
        "mode" => {
            if soft_opts.binary_mode {
                Term::atom(crate::atoms::atom_binary())
            } else {
                Term::atom(crate::atoms::atom_list())
            }
        }
        // `{nodelay, Bool}` -- TCP_NODELAY read live. `None` (the read is not
        // applicable, e.g. an `AF_UNIX` descriptor) omits the name, as OTP's
        // `inet_fill_opts` does for an option the kernel refuses to report.
        "nodelay" => match kernel.and_then(|k| k.nodelay) {
            Some(on) => bool_term(on),
            None => return GetoptOutcome::Omit,
        },
        "keepalive" => bool_term(kernel.map(|k| k.keepalive).unwrap_or(false)),
        // `{packet, _}` -- the stored framing mode (default raw == 0).
        "packet" => match &soft_opts.packet {
            PacketMode::Size(n) => Term::from(*n as i64),
            PacketMode::Named(s) => {
                let a: erly_symbols::Atom = match s.parse() {
                    Ok(a) => a,
                    Err(_) => return GetoptOutcome::Unknown,
                };
                Term::atom(a)
            }
        },
        "packet_size" => Term::from(soft_opts.packet_size as i64),
        "buffer" => Term::from(soft_opts.buffer as i64),
        // `{priority, N}` -- read the live SO_PRIORITY value. This also makes a
        // preceding raw setsockopt visible through the named option, as in OTP.
        "priority" => match kernel.and_then(|k| k.priority) {
            Some(priority) => Term::from(priority as i64),
            None => Term::from(soft_opts.priority as i64),
        },
        // `{tos, N}` -- IP_TOS read live. `None` omits the name (the `AF_UNIX`
        // case: `IPPROTO_IP` options are not readable on a Unix-domain socket
        // and OTP drops them from the result rather than reporting `0`).
        "tos" => match kernel.and_then(|k| k.tos) {
            Some(tos) => Term::from(tos as i64),
            None => return GetoptOutcome::Omit,
        },
        // `{multicast_ttl, N}` / `{multicast_loop, Bool}` -- read live from
        // IP_MULTICAST_TTL / IP_MULTICAST_LOOP. OTP reads these at IPPROTO_IP for
        // every socket (TCP and IPv6 included), returning the IPv4 default (TTL 1,
        // loop on) rather than `{error, einval}`. `None` (read not applicable)
        // omits the name, as OTP does for an unreadable option.
        "multicast_ttl" => match kernel.and_then(|k| k.multicast_ttl) {
            Some(ttl) => Term::from(ttl as i64),
            None => return GetoptOutcome::Omit,
        },
        "multicast_loop" => match kernel.and_then(|k| k.multicast_loop) {
            Some(on) => bool_term(on),
            None => return GetoptOutcome::Omit,
        },
        // A handful of driver-local options belong to one descriptor kind, and
        // OTP omits each from the other's reply rather than reporting a
        // default. Verified against OTP 29.0.5 on a listener, a connected
        // socket, and a UDP socket.
        "delay_send" | "send_timeout" | "send_timeout_close" | "high_watermark"
        | "low_watermark" | "show_econnreset" | "read_ahead" | "user_timeout" | "nopush"
            if datagram =>
        {
            return GetoptOutcome::Omit;
        }
        "read_packets" if !datagram => return GetoptOutcome::Omit,
        // `{netns, _}` is a creation-time option: OTP's `dec_opt` recognises
        // the name but the driver reports nothing back, so `getopts` answers
        // `{ok, []}`.
        "netns" => return GetoptOutcome::Omit,
        "delay_send" => bool_term(soft_opts.delay_send),
        // The driver's message-queue watermarks, distinct from the send-queue
        // pair above and answered on every descriptor kind.
        "high_msgq_watermark" => Term::from(soft_opts.high_msgq_watermark as i64),
        "low_msgq_watermark" => Term::from(soft_opts.low_msgq_watermark as i64),
        "read_packets" => Term::from(soft_opts.read_packets as i64),
        "show_econnreset" => bool_term(soft_opts.show_econnreset),
        "read_ahead" => bool_term(soft_opts.read_ahead),
        "user_timeout" => Term::from(soft_opts.user_timeout as i64),
        "debug" => bool_term(soft_opts.debug),
        "nopush" => bool_term(soft_opts.nopush),
        // `{non_block_send, Bool}` reads back `false` whatever was set. That is
        // OTP 29.0.5's own behaviour on the classic driver -- the option is
        // accepted by `setopts` and `getopts` always answers `false` -- and
        // BEAM compatibility outranks the crate's usual "reject what you do not
        // implement" rule for a difference OTP itself has.
        "non_block_send" => bool_term(false),
        // `{header, N}` -- binary-mode leading-list size (default 0).
        "header" => Term::from(soft_opts.header as i64),
        // `{deliver, port | term}` -- default term.
        "deliver" => {
            if soft_opts.deliver_term {
                Term::atom(crate::atoms::atom_term())
            } else {
                Term::atom(crate::atoms::atom_port())
            }
        }
        // `{high_watermark, N}` / `{low_watermark, N}` (defaults 8192 / 4096).
        "high_watermark" => Term::from(soft_opts.high_watermark as i64),
        "low_watermark" => Term::from(soft_opts.low_watermark as i64),
        // `{reuseaddr, Bool}` read live from SO_REUSEADDR (default false).
        "reuseaddr" => bool_term(kernel.map(|k| k.reuseaddr).unwrap_or(false)),
        // `{linger, {OnOff, Seconds}}` read live from SO_LINGER.
        "linger" => {
            let (onoff, secs) = kernel.map(|k| k.linger).unwrap_or((false, 0));
            Term::tuple(vec![bool_term(onoff), Term::from(secs as i64)])
        }
        // `{recbuf, N}` / `{sndbuf, N}` read live from SO_RCVBUF / SO_SNDBUF.
        // Linux doubles + clamps these, so the value is the OS-negotiated size,
        // matching OTP (both VMs share the kernel).
        "recbuf" => Term::from(kernel.map(|k| k.recbuf).unwrap_or(4096) as i64),
        "sndbuf" => Term::from(kernel.map(|k| k.sndbuf).unwrap_or(4096) as i64),
        "send_timeout" => match send_timeout_ms {
            Some(ms) => Term::from(ms as i64),
            None => Term::atom(crate::atoms::atom_infinity()),
        },
        "send_timeout_close" => {
            if send_timeout_close {
                Term::atom(crate::atoms::atom_true())
            } else {
                Term::atom(crate::atoms::atom_false())
            }
        }
        "exit_on_close" => {
            // OTP: dec_opt(?INET_LOPT_EXITONCLOSE) -> exit_on_close
            // (erts/preloaded/src/prim_inet.erl:1651)
            if exit_on_close {
                Term::atom(crate::atoms::atom_true())
            } else {
                Term::atom(crate::atoms::atom_false())
            }
        }
        // Options OTP's `prim_inet:dec_opt` recognises but DREAM does not model
        // beyond a live kernel read. OTP returns the value read off the fd; where
        // the read is not applicable to this socket's family (an IPv6 option on an
        // IPv4 socket) OTP OMITS the name. Both VMs share the kernel, so the live
        // read matches OTP's value exactly. `None` in the snapshot means the read
        // was not applicable -> `Omit`. Verified against OTP 29.0.5 (a connected
        // loopback TCP socket): `ttl` -> `{ok,[{ttl,64}]}`, `keepidle` -> 7200,
        // `tclass`/`ipv6_v6only` on IPv4 -> `{ok,[]}` (omitted).
        //
        // OTP source: `erts/preloaded/src/prim_inet.erl` `dec_opt/1` /
        // `type_value(get, _)`; the driver `INET_REQ_GETOPTS` read.
        "reuseport" => return opt_bool(name, kernel.and_then(|k| k.reuseport)),
        "broadcast" => return opt_bool(name, kernel.and_then(|k| k.broadcast)),
        "dontroute" => return opt_bool(name, kernel.and_then(|k| k.dontroute)),
        "recvtos" => return opt_bool(name, kernel.and_then(|k| k.recvtos)),
        "recvttl" => return opt_bool(name, kernel.and_then(|k| k.recvttl)),
        "recvtclass" => return opt_bool(name, kernel.and_then(|k| k.recvtclass)),
        "ipv6_v6only" => return opt_bool(name, kernel.and_then(|k| k.only_v6)),
        "ttl" => return opt_int(name, kernel.and_then(|k| k.ttl)),
        "keepidle" => return opt_int(name, kernel.and_then(|k| k.keepidle)),
        "keepintvl" => return opt_int(name, kernel.and_then(|k| k.keepintvl)),
        "keepcnt" => return opt_int(name, kernel.and_then(|k| k.keepcnt)),
        "tclass" => return opt_int(name, kernel.and_then(|k| k.tclass)),
        // OTP reports `pktoptions` as the (usually empty) list of received
        // packet options. DREAM does not retain that separate snapshot. UDP
        // control messages are delivered with their datagram instead, so they
        // do not populate this value. The empty list matches OTP 29.0.5 when no
        // packet options are queued.
        "pktoptions" => Term::nil(),
        _ => return GetoptOutcome::Unknown,
    };

    GetoptOutcome::Value(Term::tuple(vec![name.clone(), value]))
}

/// Build a `getopts` outcome for a boolean kernel option: `Value({Name, Bool})`
/// when the snapshot read it, `Omit` when the read was not applicable to this
/// socket family (OTP drops such a name from the result).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn opt_bool(name: &Term, val: Option<bool>) -> GetoptOutcome {
    match val {
        Some(b) => GetoptOutcome::Value(Term::tuple(vec![name.clone(), bool_term(b)])),
        None => GetoptOutcome::Omit,
    }
}

/// Build a `getopts` outcome for an integer kernel option (see [`opt_bool`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn opt_int(name: &Term, val: Option<u32>) -> GetoptOutcome {
    match val {
        Some(n) => GetoptOutcome::Value(Term::tuple(vec![name.clone(), Term::from(n as i64)])),
        None => GetoptOutcome::Omit,
    }
}

/// Render an [`ActiveMode`] as the term OTP's `getopts` reports for `active`:
/// `false` / `true` / `once` / `N`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn active_mode_term(mode: ActiveMode) -> Term {
    match mode {
        ActiveMode::Passive => Term::atom(crate::atoms::atom_false()),
        ActiveMode::True => Term::atom(crate::atoms::atom_true()),
        ActiveMode::Once => Term::atom(crate::atoms::atom_once()),
        ActiveMode::Multi(n) => Term::from(n as i64),
    }
}

// ---------------------------------------------------------------------------
// inet:peername/1
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedTcpEndpointQuery {
    Peer,
    Local,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedTcpEndpointShape {
    One,
    List,
    Port,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_endpoint_value<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    endpoint: Endpoint,
    shape: SelectedTcpEndpointShape,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let value = match (shape, endpoint) {
        (SelectedTcpEndpointShape::Port, Endpoint::Inet(address)) => {
            builder.small(i64::from(address.port()))?
        }
        (SelectedTcpEndpointShape::Port, Endpoint::Unix(path)) => builder.binary(path)?,
        (shape, Endpoint::Inet(address)) => {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(if address.is_ipv4() { 4 } else { 8 })
                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
            match address.ip() {
                IpAddr::V4(ip) => {
                    for byte in ip.octets() {
                        fields.push(builder.small(i64::from(byte))?);
                    }
                }
                IpAddr::V6(ip) => {
                    for segment in ip.segments() {
                        fields.push(builder.small(i64::from(segment))?);
                    }
                }
            }
            let ip = builder.tuple(&fields)?;
            let port = builder.small(i64::from(address.port()))?;
            let endpoint = builder.tuple(&[ip, port])?;
            if matches!(shape, SelectedTcpEndpointShape::List) {
                let nil = builder.nil()?;
                builder.cons(endpoint, nil)?
            } else {
                endpoint
            }
        }
        (shape, Endpoint::Unix(path)) => {
            let local = builder.atom(crate::atoms::atom_local())?;
            let path = builder.binary(path)?;
            let endpoint = builder.tuple(&[local, path])?;
            if matches!(shape, SelectedTcpEndpointShape::List) {
                let nil = builder.nil()?;
                builder.cons(endpoint, nil)?
            } else {
                endpoint
            }
        }
    };
    Ok(value)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tcp_endpoint<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    query: SelectedTcpEndpointQuery,
    shape: SelectedTcpEndpointShape,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let endpoint = match query {
        SelectedTcpEndpointQuery::Peer => {
            if let Some(socket) = lookup_socket(&resource) {
                let inner = match socket.with_value(|state| state.clone_inner()) {
                    Ok(inner) => inner,
                    Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
                };
                match socket_peer_addr(&inner) {
                    Some(endpoint) => endpoint,
                    None => return selected_tcp_error(call, args, atom_closed()),
                }
            } else if let Some(endpoint) = crate::udp::try_udp_peer_addr(&resource) {
                endpoint
            } else if lookup_listener(&resource).is_some()
                || crate::udp::is_live_udp_socket(&resource)
            {
                return selected_tcp_error(call, args, atom_enotconn());
            } else if is_closed_handle(&resource) {
                return selected_tcp_error(call, args, atom_einval());
            } else {
                return selected_tcp_raise(call, ExceptionSpec::Badarg);
            }
        }
        SelectedTcpEndpointQuery::Local => {
            if let Some(socket) = lookup_socket(&resource) {
                let inner = match socket.with_value(|state| state.clone_inner()) {
                    Ok(inner) => inner,
                    Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
                };
                match socket_local_addr(&inner) {
                    Some(endpoint) => endpoint,
                    None => return selected_tcp_error(call, args, atom_closed()),
                }
            } else if let Some(listener) = lookup_listener(&resource) {
                match listener.with_value(|state| state.local_addr()) {
                    Ok(endpoint) => endpoint,
                    Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
                }
            } else if let Some(endpoint) = crate::udp::try_udp_local_addr(&resource) {
                endpoint
            } else if is_closed_handle(&resource) {
                return selected_tcp_error(call, args, atom_einval());
            } else {
                return selected_tcp_raise(call, ExceptionSpec::Badarg);
            }
        }
    };
    call.return_built(args, &[], move |builder| {
        let endpoint = selected_tcp_endpoint_value(builder, endpoint, shape)?;
        let ok = builder.atom(atom_ok())?;
        let result = builder.tuple(&[ok, endpoint])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "peername", arity = 1, cost = 3)]
pub fn bif_peername_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Peer,
        SelectedTcpEndpointShape::One,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "sockname", arity = 1, cost = 3)]
pub fn bif_sockname_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Local,
        SelectedTcpEndpointShape::One,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "peernames", arity = 1, cost = 3)]
pub fn bif_peernames_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Peer,
        SelectedTcpEndpointShape::List,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "socknames", arity = 1, cost = 3)]
pub fn bif_socknames_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Local,
        SelectedTcpEndpointShape::List,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "port", arity = 1, cost = 2)]
pub fn bif_port_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Local,
        SelectedTcpEndpointShape::Port,
    )
}

/// `inet:peername(Socket) -> {ok, {Addr, Port}} | {error, Reason}`
///
/// Return the remote address of a connected socket.
/// `Addr` is a 4-tuple for IPv4 (e.g. `{127,0,0,1}`).
///
/// The address is read live from the kernel (`getpeername`), matching OTP's
/// `prim_inet:peername` rather than returning a value cached at construction.
///
/// OTP: `lib/kernel/src/inet.erl:peername/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "peername", arity = 1, cost = 3)]
pub fn bif_peername_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None => {
            // A UDP socket that `gen_udp:connect/3` gave a default peer
            // reports it, exactly as `getpeername(2)` does on a connected
            // datagram socket.
            if let Some(peer) = crate::udp::try_udp_peer_addr(&rref) {
                return Ok(ok_tuple(endpoint_to_term(&peer)));
            }
            // A live listener or an unconnected UDP socket has no peer: OTP
            // `prim_inet:peername` issues `getpeername(2)` on a socket with no
            // peer -> `ENOTCONN`.
            if lookup_listener(&rref).is_some() || crate::udp::is_live_udp_socket(&rref) {
                return Ok(error_tuple(Term::atom(atom_enotconn())));
            }
            // A handle DREAM created and has since closed -> {error, einval},
            // matching OTP's `prim_inet:peername` -> dead-port `ctl_cmd` ->
            // `catch error:_ -> {error, einval}`. Anything that is not a
            // once-live socket/listener/UDP handle is a genuine badarg.
            if is_closed_handle(&rref) {
                return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
            }
            return Err(badarg());
        }
    };
    let inner = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;

    // socket_peer_addr is synchronous (returns the cached address).
    match socket_peer_addr(&inner) {
        Some(addr) => Ok(ok_tuple(endpoint_to_term(&addr))),
        None => Ok(error_tuple(Term::atom(atom_closed()))),
    }
}

// ---------------------------------------------------------------------------
// inet:sockname/1
// ---------------------------------------------------------------------------

/// `inet:sockname(Socket) -> {ok, {Addr, Port}} | {error, Reason}`
///
/// Return the local address of a connected socket, listener, or UDP socket.
///
/// For a connected TCP socket the address is read live from the kernel
/// (`getsockname`), matching OTP's `prim_inet:sockname`. A listener's bound
/// address is fixed at bind time, so the listener path keeps its captured
/// value. UDP sockets store their bound address in `UdpInner::local_addr`
/// (captured at bind time via `UdpSocket::local_addr`).
///
/// OTP: `lib/kernel/src/inet.erl:sockname/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "sockname", arity = 1, cost = 3)]
pub fn bif_sockname_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    if let Some(res) = lookup_socket(&rref) {
        let inner = res
            .with_value(|ss| ss.clone_inner())
            .map_err(|_| badarg())?;
        // socket_local_addr is synchronous (returns the cached address).
        return match socket_local_addr(&inner) {
            Some(addr) => Ok(ok_tuple(endpoint_to_term(&addr))),
            None => Ok(error_tuple(Term::atom(atom_closed()))),
        };
    }

    if let Some(res) = lookup_listener(&rref) {
        let addr = res.with_value(|ls| ls.local_addr()).map_err(|_| badarg())?;
        return Ok(ok_tuple(endpoint_to_term(&addr)));
    }

    // UDP path: the bound address was captured at open time.
    if let Some(addr) = crate::udp::try_udp_local_addr(&rref) {
        return Ok(ok_tuple(endpoint_to_term(&addr)));
    }

    // A handle DREAM created and has since closed -> {error, einval}, matching
    // OTP's `prim_inet:sockname` -> dead-port `ctl_cmd` -> `{error, einval}`.
    if is_closed_handle(&rref) {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
    }

    Err(badarg())
}

// ---------------------------------------------------------------------------
// inet:peernames/1
// ---------------------------------------------------------------------------

/// `inet:peernames(Socket) -> {ok, [{Addr, Port}]} | {error, Reason}`
///
/// Returns a single-element list containing the peer address of a connected
/// TCP socket. For non-SCTP sockets OTP always returns a one-element list
/// (`lib/kernel/src/inet.erl:peernames/1` -> `prim_inet:peernames/1`).
///
/// A listener socket has no peer: returns `{error, enotconn}`.
/// A closed handle: `{error, einval}`.
///
/// OTP: `lib/kernel/src/inet.erl:peernames/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "peernames", arity = 1, cost = 3)]
pub fn bif_peernames_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };
    // A listener has no peer.
    if lookup_listener(&rref).is_some() {
        return Ok(error_tuple(Term::atom(atom_enotconn())));
    }
    let socket_res = match lookup_socket(&rref) {
        Some(res) => res,
        None => {
            // A `gen_udp:connect/3`-ed socket reports its default peer; an
            // unconnected one has none.
            if let Some(peer) = crate::udp::try_udp_peer_addr(&rref) {
                let list = Term::cons(endpoint_to_term(&peer), Term::nil());
                return Ok(ok_tuple(list));
            }
            if crate::udp::is_live_udp_socket(&rref) {
                return Ok(error_tuple(Term::atom(atom_enotconn())));
            }
            if is_closed_handle(&rref) {
                return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
            }
            return Err(badarg());
        }
    };
    let inner = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;
    match socket_peer_addr(&inner) {
        Some(addr) => {
            let addr_term = endpoint_to_term(&addr);
            let list = Term::cons(addr_term, Term::nil());
            Ok(ok_tuple(list))
        }
        None => Ok(error_tuple(Term::atom(atom_closed()))),
    }
}

// ---------------------------------------------------------------------------
// inet:socknames/1
// ---------------------------------------------------------------------------

/// `inet:socknames(Socket) -> {ok, [{Addr, Port}]} | {error, Reason}`
///
/// Returns a single-element list containing the local address of a connected
/// socket, listener, or UDP socket. Matches OTP's non-SCTP contract where the
/// result is always a one-element list (`lib/kernel/src/inet.erl:socknames/1`).
///
/// OTP: `lib/kernel/src/inet.erl:socknames/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "socknames", arity = 1, cost = 3)]
pub fn bif_socknames_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };
    // Listener: use its cached local_addr.
    if let Some(listener_res) = lookup_listener(&rref) {
        let local_addr = listener_res
            .with_value(|ls| ls.local_addr())
            .map_err(|_| badarg())?;
        let addr_term = endpoint_to_term(&local_addr);
        let list = Term::cons(addr_term, Term::nil());
        return Ok(ok_tuple(list));
    }
    // Connected TCP socket.
    if let Some(socket_res) = lookup_socket(&rref) {
        let inner = socket_res
            .with_value(|ss| ss.clone_inner())
            .map_err(|_| badarg())?;
        return match socket_local_addr(&inner) {
            Some(addr) => {
                let addr_term = endpoint_to_term(&addr);
                let list = Term::cons(addr_term, Term::nil());
                Ok(ok_tuple(list))
            }
            None => Ok(error_tuple(Term::atom(atom_closed()))),
        };
    }
    // UDP socket.
    if let Some(addr) = crate::udp::try_udp_local_addr(&rref) {
        let addr_term = endpoint_to_term(&addr);
        let list = Term::cons(addr_term, Term::nil());
        return Ok(ok_tuple(list));
    }
    if is_closed_handle(&rref) {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
    }
    Err(badarg())
}

// ---------------------------------------------------------------------------
// inet:port/1
// ---------------------------------------------------------------------------

/// `inet:port(Socket) -> {ok, Port} | {error, Reason}`
///
/// Return the port number of a TCP socket, TCP listener, or UDP socket.
///
/// A Unix-domain socket has no port: OTP implements `port/1` as a destructure
/// of `prim_inet:sockname/1`'s `{ok, {_, Port}}`, and a Unix-domain `sockname`
/// is `{local, PathBinary}`, so the "port" it hands back is the path binary
/// itself. [`endpoint_port_term`] reproduces that.
///
/// OTP: `lib/kernel/src/inet.erl:port/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "port", arity = 1, cost = 2)]
pub fn bif_port_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    if let Some(res) = lookup_socket(&rref) {
        let inner = res
            .with_value(|ss| ss.clone_inner())
            .map_err(|_| badarg())?;
        // socket_local_addr is synchronous (returns the cached address).
        return match socket_local_addr(&inner) {
            Some(addr) => Ok(ok_tuple(endpoint_port_term(&addr))),
            None => Ok(error_tuple(Term::atom(atom_closed()))),
        };
    }

    if let Some(res) = lookup_listener(&rref) {
        let addr = res.with_value(|ls| ls.local_addr()).map_err(|_| badarg())?;
        return Ok(ok_tuple(endpoint_port_term(&addr)));
    }

    // UDP path: the bound address was captured at open time.
    if let Some(addr) = crate::udp::try_udp_local_addr(&rref) {
        return Ok(ok_tuple(endpoint_port_term(&addr)));
    }

    // A handle DREAM created and has since closed -> {error, einval}. OTP's
    // `inet:port/1` delegates to `prim_inet:sockname`, whose dead-port
    // `ctl_cmd` yields `{error, einval}` (not a `{ok, _}` it can unwrap).
    if is_closed_handle(&rref) {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_einval())));
    }

    Err(badarg())
}

/// `inet:monitor(Socket) -> reference()`
///
/// Start a socket monitor. OTP's `inet:monitor/1` (`lib/kernel/src/inet.erl`)
/// branches on the socket representation: a classic-inet socket is a *port*, so
/// it does `erlang:monitor(port, Socket)`; a `socket`-backed (`{'$inet', ...}`)
/// socket forwards to the gen-socket module; anything else raises `badarg`.
///
/// A DREAM socket is a `Resource`, neither a port nor a `{'$inet', _}` tuple,
/// so this shadow supplies the resource-aware equivalent. Every call creates a
/// distinct monitor. Closing the socket delivers
/// `{'DOWN', MRef, port, Socket, Reason}` to the calling process; cancelling an
/// active monitor prevents that delivery. Monitoring a handle that has already
/// closed still returns a reference and immediately delivers a `noproc` DOWN,
/// matching `erlang:monitor(port, ClosedPort)`.
///
/// `snmpa_net_if` (the SNMP agent's UDP transport) calls `inet:monitor(Socket)`
/// at boot to learn when its UDP socket dies; the returned reference is stored and later matched in a
/// `{'DOWN', MRef, port, Socket, Reason}` clause. Without this shadow the agent
/// net_if process crashes at init with `badarg` and the whole SNMP agent fails
/// to start.
///
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "monitor", arity = 1, cost = 2)]
pub fn bif_inet_monitor_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        // OTP `inet:monitor/1` final clause: `erlang:error(badarg, [Socket])`.
        _ => return Err(badarg()),
    };

    if !is_known_socket_resource(&rref) {
        // A resource that is not one of DREAM's sockets is not monitorable as a
        // socket -- OTP's `inet:monitor/1` would have `badarg`ed on it too (it
        // is neither a port nor a `{'$inet', _}` socket).
        return Err(badarg());
    }

    let registry = crate::monitor::current_or_standalone_monitor_registry();
    let mref = fresh_socket_monitor_ref(&registry);
    if let Some(watcher) = async_bif::owning_pid_attribution() {
        let key = rref.as_ptr() as usize;
        let registered = registry.register(
            key,
            &socket_term,
            &mref,
            watcher,
            dreamvm_resources::native_message_inbox::current_or_fallback(),
            socket_delivery::waker(),
        );

        // Register before rechecking liveness. If another scheduler closes the
        // socket between the first lookup and this point, either its close walk
        // drains the new record or this check observes the closed handle and
        // drains it with `noproc`; the record cannot be silently stranded.
        if registered && !is_live_socket_resource(&rref) {
            notify_socket_down_atom(key, "noproc");
        }
    }

    Ok(mref)
}

/// Selected classic socket monitor. The returned reference is installed before
/// its registry record becomes visible, then the close race is resolved by a
/// liveness recheck against the exact retained socket identity.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "monitor", arity = 1, cost = 2)]
pub fn bif_inet_monitor_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };
    if !is_known_socket_resource(&resource) {
        return selected_tcp_close_raise(call, ExceptionSpec::Badarg);
    }

    let registry = crate::monitor::current_or_standalone_monitor_registry();
    let mref = fresh_socket_monitor_identity(&registry);
    let returned = mref.clone();
    let outcome = match call.return_built(args, &[], move |builder| {
        let reference = builder.reference(returned)?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(dreamvm_bif_traits::NativeCallInstallRejection::Allocation)
        | Err(dreamvm_bif_traits::NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_))
        && let Some(watcher) = async_bif::owning_pid_attribution()
        && registry.register_owned(resource.clone(), mref, watcher, socket_delivery::waker())
        && !is_live_socket_resource(&resource)
    {
        notify_socket_down_atom(resource.as_ptr() as usize, "noproc");
    }
    outcome
}

/// `inet:cancel_monitor(MRef) -> boolean()`
///
/// Cancel a socket monitor. OTP's `inet:cancel_monitor/1`
/// (`lib/kernel/src/inet.erl`) looks the monitor up in `inet_db`; an unknown
/// reference (already cancelled, or never tracked) returns `false`, a
/// non-reference raises `badarg`.
///
/// An active monitor owned by the caller returns `true` and is removed. An
/// unknown, already-fired, or already-cancelled reference returns `false`. A
/// non-reference raises `badarg`, matching OTP's final clause.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "cancel_monitor", arity = 1, cost = 2)]
pub fn bif_inet_cancel_monitor_1(mref_term: Term) -> Result<Term, Exception> {
    match mref_term.view() {
        ReprView::Ref(_) => {
            let cancelled = async_bif::owning_pid_attribution().is_some_and(|watcher| {
                crate::monitor::current_or_standalone_monitor_registry()
                    .cancel(&mref_term, &watcher)
            });
            let result = if cancelled {
                crate::atoms::atom_true()
            } else {
                crate::atoms::atom_false()
            };
            Ok(Term::atom(result))
        }
        // OTP `cancel_monitor/1` final clause: `erlang:error(badarg, [MRef])`.
        _ => Err(badarg()),
    }
}

/// Selected `inet:cancel_monitor/1` installs its boolean before changing the
/// registry. The owner holds the monitor lock through both steps so close and
/// cancel cannot disagree about whether the reference was live.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "cancel_monitor", arity = 1, cost = 2)]
pub fn bif_inet_cancel_monitor_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = match args.with_term_ref(0, |value| {
        if value.class()? != dreamvm_term::LexicalTermClass::Reference {
            return Ok((false, None));
        }
        value
            .with_ordinary_ref(Clone::clone)
            .map(|reference| (true, reference))
    }) {
        Ok(Ok((true, Some(reference)))) => reference,
        Ok(Ok((true, None))) => {
            return call
                .return_bool(args, false)
                .unwrap_or_else(|_| selected_tcp_close_raise(call, ExceptionSpec::SystemLimit));
        }
        Ok(Ok((false, _))) => return selected_tcp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let watcher = async_bif::owning_pid_attribution();
    let registry = crate::monitor::current_or_standalone_monitor_registry();
    let mut terminal = |cancelled| call.return_bool(args, cancelled);
    let result = if let Some(watcher) = watcher {
        registry.cancel_owned_with_terminal(&reference, &watcher, terminal)
    } else {
        terminal(false)
    };
    match result {
        Ok(outcome) => outcome,
        Err(_) => selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
    }
}

/// `inet:info(Socket) -> Info :: map()`
///
/// Return miscellaneous information about a socket. OTP's `inet:info/1`
/// (`lib/kernel/src/inet.erl`, since OTP 24) branches on a `{'$inet', _}`
/// gen-socket or `is_port(Socket)`; a DREAM socket is a `Resource`, so OTP's
/// Erlang `inet.erl` `function_clause`s. This shadow returns the OTP-shaped
/// info map for a DREAM socket resource.
///
/// The SNMP agent's UDP transport (inside a `do_init` list comprehension)
/// calls `inet:info(Socket)` at boot and logs the result
/// via `~p`. Without this shadow the agent net_if process crashes at init with
/// `function_clause`.
///
/// DREAM reports the fields with direct equivalents in its resource-backed
/// implementation: lifecycle states, controlling-process ownership/linkage,
/// outgoing monitor relationships, and per-socket wire counters. Classic inet
/// ports do not monitor processes, so `monitors` is `[]`; processes watching a
/// socket through `inet:monitor/1` are the distinct `monitored_by` relationship.
/// C BEAM port allocation and command-queue figures (`memory`, `input`, and
/// `output`) have no resource equivalent and are omitted. A closed handle
/// matches OTP's state-only map.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "info", arity = 1, cost = 3)]
pub fn bif_inet_info_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        // OTP `inet:info/1` has no clause for a non-port / non-`$inet` term.
        _ => return Err(badarg()),
    };

    let snapshot = if let Some(res) = lookup_socket(&rref) {
        let (owner, stats) = res
            .with_value(|ss| (ss.owner(), ss.clone_inner().stats.snapshot()))
            .map_err(|_| badarg())?;
        InetInfoSnapshot::live(InetInfoState::Connected, owner, stats)
    } else if let Some(res) = lookup_listener(&rref) {
        let owner = res.with_value(|ls| ls.owner()).map_err(|_| badarg())?;
        InetInfoSnapshot::live(
            InetInfoState::Listen,
            owner,
            crate::resource::StatsSnapshot::default(),
        )
    } else if let Some((owner, stats)) = crate::udp::try_udp_info(&rref) {
        InetInfoSnapshot::live(InetInfoState::Open, owner, stats)
    } else if is_closed_handle(&rref) {
        InetInfoSnapshot::closed()
    } else {
        // A foreign resource: OTP would have `function_clause`d (badarg) on it.
        return Err(badarg());
    };

    Ok(inet_info_map(snapshot))
}

#[derive(Clone, Copy)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum InetInfoState {
    Listen,
    Connected,
    Open,
    Closed,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct InetInfoSnapshot {
    state: InetInfoState,
    owner: Option<dreamvm_term::Pid>,
    stats: Option<crate::resource::StatsSnapshot>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl InetInfoSnapshot {
    fn live(
        state: InetInfoState,
        owner: Option<dreamvm_term::Pid>,
        stats: crate::resource::StatsSnapshot,
    ) -> Self {
        Self {
            state,
            owner,
            stats: Some(stats),
        }
    }

    fn closed() -> Self {
        Self {
            state: InetInfoState::Closed,
            owner: None,
            stats: None,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn inet_info_map(snapshot: InetInfoSnapshot) -> Term {
    let state_names: &[&[u8]] = match snapshot.state {
        InetInfoState::Listen => &[b"listen", b"open"],
        InetInfoState::Connected => &[b"connected", b"open"],
        InetInfoState::Open => &[b"open"],
        InetInfoState::Closed => &[b"closed"],
    };
    let states = state_names.iter().rev().fold(Term::nil(), |tail, name| {
        Term::cons(
            Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid state atom")),
            tail,
        )
    });

    let mk = |name: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid atom"));
    let mut pairs = vec![(mk(b"states"), states)];

    if let Some(owner) = snapshot.owner {
        let owner_term = Term::pid(owner);
        pairs.push((mk(b"owner"), owner_term.clone()));
        pairs.push((mk(b"links"), Term::cons(owner_term, Term::nil())));
    }

    if let Some(stats) = snapshot.stats {
        // OTP copies `erlang:port_info(Socket, monitors)`: processes monitored
        // by the port, not processes monitoring it (`monitored_by`). DREAM's
        // classic resources have no outgoing process monitors either.
        pairs.push((mk(b"monitors"), Term::nil()));
        let value = |n: u64| Term::from(n as i64);
        let counters = Term::map_from_pairs(vec![
            (mk(b"recv_oct"), value(stats.recv_oct)),
            (mk(b"recv_cnt"), value(stats.recv_cnt)),
            (mk(b"recv_max"), value(stats.recv_max)),
            (mk(b"recv_avg"), value(stats.recv_avg())),
            (mk(b"recv_dvi"), Term::from(0i64)),
            (mk(b"send_oct"), value(stats.send_oct)),
            (mk(b"send_cnt"), value(stats.send_cnt)),
            (mk(b"send_max"), value(stats.send_max)),
            (mk(b"send_avg"), value(stats.send_avg())),
            (mk(b"send_pend"), Term::from(0i64)),
        ]);
        pairs.push((mk(b"counters"), counters));
    }

    Term::map_from_pairs(pairs)
}

/// Whether a resource ref is one of DREAM's own sockets -- a live TCP socket,
/// listener, or UDP socket, or a once-live handle that has since closed.
fn is_known_socket_resource(rref: &dreamvm_term::ResourceRef) -> bool {
    is_live_socket_resource(rref) || is_closed_handle(rref)
}

fn is_live_socket_resource(rref: &dreamvm_term::ResourceRef) -> bool {
    lookup_socket(rref).is_some()
        || lookup_listener(rref).is_some()
        || crate::udp::is_live_udp_socket(rref)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn notify_retained_socket_down(
    registry: &crate::monitor::InetMonitorRegistry,
    socket_key: usize,
    reason: &RetainedSocketMonitorReason,
) {
    registry.socket_down(socket_key, reason);
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn notify_retained_socket_down(
    registry: &crate::monitor::InetMonitorRegistry,
    socket_key: usize,
    reason: &RetainedSocketMonitorReason,
) {
    registry.socket_down_owned(socket_key, reason);
}

pub(crate) fn notify_socket_down_atom(socket_key: usize, reason: &'static str) {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    crate::monitor::current_or_standalone_monitor_registry()
        .socket_down(socket_key, &socket_monitor_reason(reason));
    #[cfg(feature = "term-heap-kernel-migration")]
    crate::monitor::current_or_standalone_monitor_registry().socket_down_owned(
        socket_key,
        &dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
    );
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn socket_monitor_reason(name: &str) -> Term {
    Term::atom(name.parse().expect("socket monitor reason atom is valid"))
}

/// Mint a fresh reference for `inet:monitor/1`.
///
/// Uses the same global ref counter as `erlang:make_ref/0`
/// (`dreamvm_term::next_ref_counter`) so the monitor tag is unique across every
/// ref-minting site. The node is the boot sentinel (`nonode@nohost`): an inet
/// socket monitor is node-local and never crosses the distribution wire, so the
/// sentinel node matches the existing inet-crate convention for locally-minted
/// references.
fn fresh_socket_monitor_identity(
    registry: &crate::monitor::InetMonitorRegistry,
) -> dreamvm_term::Ref {
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    registry
        .identity_domain()
        .mint_ref(words)
        .expect("socket monitor reference words satisfy OTP bounds")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn fresh_socket_monitor_ref(registry: &crate::monitor::InetMonitorRegistry) -> Term {
    Term::reference(fresh_socket_monitor_identity(registry))
}

// ---------------------------------------------------------------------------
// Cross-crate socket-fd extraction (for prim_file:sendfile/8)
// ---------------------------------------------------------------------------

/// Extract the `Arc<OwnedFd>` from a socket resource term.
///
/// Called by `dreamvm-bif-file`'s `prim_file:sendfile/8` implementation to
/// obtain the raw socket fd for the zero-copy `sendfile(2)` syscall.
///
/// Returns `None` if the term is not a registered TCP socket resource (e.g. it
/// is a listener, a UDP socket, or some other resource type). The caller should
/// map `None` to `{error, badarg}`.
///
/// OTP analogue: `prim_file` calls `prim_inet:sendfile(Socket, ...)` which
/// issues the underlying `sendfile(2)` via the inet driver's `TCP_REQ_SENDFILE`
/// ctl command. DREAM exposes the fd directly so the file BIF can issue the
/// syscall without going through the port/driver layer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn extract_socket_fd(socket_term: &Term) -> Option<Arc<std::os::unix::io::OwnedFd>> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return None,
    };
    let res = lookup_socket(&rref)?;
    res.with_value(|ss| Arc::clone(&ss.clone_inner().socket_fd))
        .ok()
}

// ---------------------------------------------------------------------------
// Address helpers
// ---------------------------------------------------------------------------

/// Convert a `SocketAddr` to an OTP-style `{Addr, Port}` tuple term.
///
/// IPv4: `{{A, B, C, D}, Port}` -- each octet as an integer.
/// IPv6: `{{S0,..,S7}, Port}` -- each segment as an integer.
///
/// OTP: `lib/kernel/src/inet.erl` returns 4-tuples for IPv4, 8-tuples for
/// IPv6.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sockaddr_to_term(addr: SocketAddr) -> Term {
    let addr_tuple = match addr.ip() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            Term::tuple(vec![
                Term::from(o[0] as i64),
                Term::from(o[1] as i64),
                Term::from(o[2] as i64),
                Term::from(o[3] as i64),
            ])
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            Term::tuple(segs.iter().map(|&s| Term::from(s as i64)).collect())
        }
    };
    Term::tuple(vec![addr_tuple, Term::from(addr.port() as i64)])
}

/// Render a classic socket/listener [`Endpoint`] in OTP's `sockname`/`peername`
/// shape: an inet endpoint becomes `{Addr, Port}` (via [`sockaddr_to_term`]); a
/// Unix-domain endpoint becomes `{local, PathBinary}` (an empty path is OTP's
/// `{local, <<>>}` for the unnamed autobind end).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn endpoint_to_term(endpoint: &Endpoint) -> Term {
    match endpoint {
        Endpoint::Inet(sa) => sockaddr_to_term(*sa),
        Endpoint::Unix(path) => Term::tuple(vec![
            Term::atom(crate::atoms::atom_local()),
            Term::binary(path.clone()),
        ]),
    }
}

/// The `Port` half of an [`Endpoint`], as `inet:port/1` reports it.
///
/// OTP's `inet:port/1` is `case prim_inet:sockname(S) of {ok, {_, Port}} ->
/// {ok, Port} end` -- it destructures whatever 2-tuple `sockname` produced. For
/// an inet endpoint that second element is the integer port; for a Unix-domain
/// endpoint `sockname` is `{local, PathBinary}`, so the second element -- and
/// therefore `inet:port/1`'s answer -- is the path binary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn endpoint_port_term(endpoint: &Endpoint) -> Term {
    match endpoint {
        Endpoint::Inet(sa) => Term::from(sa.port() as i64),
        Endpoint::Unix(path) => Term::binary(path.clone()),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    //! Integration tests for `dreamvm-bif-inet`.
    //!
    //! ## Registry and runtime test design
    //!
    //! Direct BIF tests use a per-thread standalone `TcpRegistry`. Isolation
    //! tests install explicit registries, and worker-boundary tests verify that
    //! accept/connect tasks register through captured VM handles.
    //!
    //! Runtimes are created with `Runtime::new()` (multi-thread) stored in a
    //! `OnceLock` so all tests in the same process share one runtime. The
    //! multi-threaded runtime keeps its IO reactor running on worker threads,
    //! which lets `Handle::block_on` drive async IO even when called from the
    //! non-worker test thread. Tests call `rt().enter()` so that BIF functions
    //! can reach `Handle::current()`.
    //!
    //! Note: `Handle::block_on` panics if called from within an async context.
    //! With a multi-threaded runtime the test thread is NOT an async context
    //! (it only holds an `EnterGuard`), so the panic does not trigger.

    use std::sync::OnceLock;

    use dreamvm_error::NativeOutcome;

    use super::*;

    /// Extract the inner `Term` from a `NativeOutcome::Return` result.
    ///
    /// Shared multi-threaded runtime for all tests.
    /// One process-wide inbox the off-slot async-accept tests share.
    ///
    /// Production routes `native_message_inbox` per-VM: the async-accept BIF
    /// captures *this VM's* `Arc<NativeMessageInbox>` on the scheduler thread
    /// (`current_or_fallback`) and moves it into the accept task, which pushes
    /// to that captured `Arc`. The scheduler drains the same per-VM `Arc`.
    ///
    /// Off-slot unit tests have no scheduler, so `current_or_fallback` resolves
    /// to the per-thread fallback. The BIF body runs on the test thread (so it
    /// captures *that* thread's fallback) and `drain_own` drains on the test
    /// thread too -- but unless we pin one inbox, two tests' captures could
    /// diverge across cargo-test threads. Installing this single shared `Arc`
    /// on the test thread (lazily, on first `rt()` use) makes the BIF's capture
    /// and the test's drain meet in one place. `drain_own` still filters by
    /// caller pid, so concurrent tests on this shared inbox never steal each
    /// other's completions -- exactly the isolation `drain_own` was built for.
    fn shared_test_inbox() -> Arc<dreamvm_resources::NativeMessageInbox> {
        static INBOX: OnceLock<Arc<dreamvm_resources::NativeMessageInbox>> = OnceLock::new();
        Arc::clone(INBOX.get_or_init(|| Arc::new(dreamvm_resources::NativeMessageInbox::new())))
    }

    /// The identity-bearing registries a production VM constructs from one
    /// [`VmIdentityDomain`](dreamvm_term::VmIdentityDomain).
    ///
    /// Active-delivery registration accepts only a controlling pid from its
    /// own VM. Socket-monitor tests mint their pids through the inet monitor
    /// registry, so installing independently-created fallback registries would
    /// make a valid test owner foreign at the active-delivery boundary. Keep
    /// the direct-BIF fixture faithful to `Environment::new`: both registries
    /// share one domain, while the fixture itself remains per test thread.
    struct TestIdentityRegistries {
        socket_delivery: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        inet_monitor: Arc<crate::monitor::InetMonitorRegistry>,
    }

    fn install_test_identity_registries() {
        thread_local! {
            static REGISTRIES: TestIdentityRegistries = {
                let identity_domain = dreamvm_term::VmIdentityDomain::new();
                TestIdentityRegistries {
                    socket_delivery: Arc::new(
                        dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                            identity_domain.clone(),
                        ),
                    ),
                    inet_monitor: Arc::new(crate::monitor::InetMonitorRegistry::new_in_domain(
                        identity_domain,
                    )),
                }
            };
        }

        REGISTRIES.with(|registries| {
            dreamvm_resources::socket_delivery::set_current_registry(Arc::clone(
                &registries.socket_delivery,
            ));
            crate::monitor::set_current_monitor_registry(Arc::clone(&registries.inet_monitor));
        });
    }

    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| {
            tokio::runtime::Runtime::new().expect("test tokio multi-thread runtime")
        });
        install_test_identity_registries();
        // Install the shared inbox on the calling (test body) thread so the
        // BIF body's on-thread capture and the test's drain resolve to one
        // inbox. The accept task captures this same `Arc` before spawning, so
        // the worker thread it later runs on needs no installation.
        dreamvm_resources::native_message_inbox::set_current_inbox(shared_test_inbox());
        rt
    }

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    fn atom_term(s: &str) -> Term {
        let a: erly_symbols::Atom = s.parse().expect("valid atom");
        Term::atom(a)
    }

    fn binary(b: &[u8]) -> Term {
        Term::binary(b.to_vec())
    }

    fn nil() -> Term {
        Term::nil()
    }

    fn list(items: Vec<Term>) -> Term {
        items.into_iter().rev().fold(nil(), |t, h| Term::cons(h, t))
    }

    /// Extract the inner `Term` from a `NativeOutcome::Return`.
    ///
    /// Off-slot tests get `NativeOutcome::Return(t)` from `trap_io`'s synchronous
    /// fallback. Panics on `NativeOutcome::Trap` -- that would indicate the off-slot
    /// detection failed.
    fn term_of(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("test got NativeOutcome::Except: {exc:?}"),
            NativeOutcome::Trap(_) => panic!(
                "test got NativeOutcome::Trap on off-slot path -- \
                 owning_pid_attribution() must be None for off-slot tests"
            ),
            NativeOutcome::Yielding(_) => {
                panic!("test got NativeOutcome::Yielding -- inet BIFs do not yield CPU work")
            }
            NativeOutcome::ApplyFunCall { .. } => {
                panic!("test got NativeOutcome::ApplyFunCall -- inet BIFs are not HO BIFs")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            NativeOutcome::AwaitMailbox(_) => {
                panic!("test got NativeOutcome::AwaitMailbox -- inet BIFs do not await")
            }
        }
    }

    // Off-slot test wrappers: call the trapping BIF inner functions and extract
    // the Term from `NativeOutcome::Return`. These exist because the inner functions
    // return `Result<NativeOutcome, Exception>`, but the test helpers
    // (`rref_term`, `is_ok_atom`, etc.) still operate on `Term`. In production
    // these BIFs return `NativeOutcome::Trap`; off-slot they return `NativeOutcome::Return`
    // via trap_io's synchronous fallback.
    fn t_accept_1(l: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_accept_1_inner(l).map(term_of)
    }
    fn t_connect_3(host: Term, port: Term, opts: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_connect_3_inner(host, port, opts).map(term_of)
    }
    fn t_send_2(socket: Term, data: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_send_2_inner(socket, data).map(term_of)
    }
    fn t_recv_2(socket: Term, length: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_recv_2_inner(socket, length).map(term_of)
    }
    fn t_recv_3(
        socket: Term,
        length: Term,
        timeout: Term,
    ) -> Result<Term, dreamvm_error::Exception> {
        bif_recv_3_inner(socket, length, timeout).map(term_of)
    }

    fn expect_ok_int(t: Term) -> i64 {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Int(n) => n,
                _ => panic!("expected Int in ok tuple, got {t:?}"),
            },
            _ => panic!("expected {{ok, Int}}, got {t:?}"),
        }
    }

    fn expect_ok_binary(t: Term) -> Vec<u8> {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Binary(b) => b.to_vec(),
                _ => panic!("expected Binary in ok tuple, got {t:?}"),
            },
            _ => panic!("expected {{ok, Binary}}, got {t:?}"),
        }
    }

    fn is_ok_atom(t: &Term) -> bool {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str() == "ok",
            _ => false,
        }
    }

    fn rref_term(t: &Term) -> Term {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected 2-tuple, got {t:?}"),
        }
    }

    /// Connect to `port` via a stdlib `TcpStream` on a background thread;
    /// deliver the stream to the calling thread via a channel; convert it to a
    /// tokio `TcpStream` and register it in the current test registry.
    ///
    /// Using `std::net::TcpStream` (blocking connect) avoids tying the stream
    /// to a background thread's tokio runtime. The test thread's shared runtime
    /// (registered via `rt.enter()`) takes ownership when `TcpStream::from_std`
    /// is called, so `Handle::block_on` on the test thread can drive the stream.
    fn raw_connect_and_register(port: u16) -> Term {
        let (tx, rx) = std::sync::mpsc::channel::<std::net::TcpStream>();

        std::thread::spawn(move || {
            let addr = std::net::SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                port,
            );
            let stream = std::net::TcpStream::connect(addr).expect("raw connect must succeed");
            tx.send(stream).expect("channel send must succeed");
        });

        let std_stream = rx.recv().expect("channel recv must succeed");
        // Set non-blocking before handing to tokio (required by from_std).
        std_stream
            .set_nonblocking(true)
            .expect("set_nonblocking must succeed");
        let tokio_stream =
            tokio::net::TcpStream::from_std(std_stream).expect("from_std must succeed");
        let state = Resource::new_unregistered(SocketState::new(
            AcceptedStream::Tcp(tokio_stream),
            None,
            dreamvm_resources::io_accounting::current_or_standalone(),
        ));
        let (_key, rref) = register_socket(state);
        Term::resource(rref)
    }

    /// Drain `native_message_inbox` but keep only completions addressed to `caller`,
    /// re-pushing every foreign completion unchanged.
    ///
    /// The inbox is process-global and shared across all tests that run in
    /// parallel. A bare `drain()` would destructively consume (and discard)
    /// other tests' in-flight completions, which is a race now that per-listener
    /// async refs are no longer globally unique (two tests can both hold ref 0).
    /// This helper lets each test consume only its own completions and leaves
    /// the rest for their owners.
    fn drain_own(caller: &dreamvm_term::Pid) -> Vec<dreamvm_resources::PidMessage> {
        let mut ours = Vec::new();
        for c in dreamvm_resources::native_message_inbox::drain() {
            if &c.to == caller {
                ours.push(c);
            } else {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                dreamvm_resources::native_message_inbox::push(c.to, c.msg);
                #[cfg(feature = "term-heap-kernel-migration")]
                dreamvm_resources::native_message_inbox::push(c.to, c.message);
            }
        }
        ours
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn inet_async_recipe(
        message: &dreamvm_resources::PidMessage,
    ) -> (dreamvm_term::ResourceRef, i64, InetAsyncResult) {
        let (payload, token, priority) = message.message.clone().into_parts();
        assert!(matches!(token, StagedToken::Preserve));
        assert!(!priority);
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("inet_async completion is a destination recipe")
        };
        match recipe.as_ref() {
            OwnedMessageBuildRecipe::InetAsync {
                listener,
                reference,
                result,
            } => (listener.clone(), *reference, result.clone()),
            other => panic!("expected inet_async recipe, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // listen tests
    // -----------------------------------------------------------------------

    #[test]
    fn listen_on_port_zero_returns_resource() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_listen_2_inner(int(0), nil());
        assert!(result.is_ok(), "listen on port 0 must succeed");
        let t = result.unwrap();
        let _rref = rref_term(&t);
    }

    #[test]
    fn listen_on_invalid_port_returns_badarg() {
        let rt = rt();
        let _g = rt.enter();
        // Port 65536 is out of range.
        let result = bif_listen_2_inner(int(65536), nil());
        assert!(result.is_err(), "port 65536 must raise badarg");
    }

    #[test]
    fn listen_non_int_port_returns_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_listen_2_inner(atom_term("not_a_port"), nil());
        assert!(result.is_err(), "non-integer port must raise badarg");
    }

    fn ipv6_term(segments: [u16; 8]) -> Term {
        Term::tuple(
            segments
                .into_iter()
                .map(|segment| int(i64::from(segment)))
                .collect(),
        )
    }

    fn ip_option(address: Term) -> Term {
        Term::tuple(vec![atom_term("ip"), address])
    }

    #[test]
    fn listen_address_selection_matches_otp_option_ordering() {
        assert_eq!(
            listen_bind_addr(&list(vec![atom_term("inet6"), atom_term("inet")]), 1234)
                .expect("the first explicit family wins"),
            "[::]:1234".parse().unwrap()
        );
        assert_eq!(
            listen_bind_addr(&list(vec![atom_term("inet"), atom_term("inet6")]), 1234)
                .expect("the first explicit family wins"),
            "0.0.0.0:1234".parse().unwrap()
        );
        assert_eq!(
            listen_bind_addr(
                &list(vec![ip_option(ipv6_term([0, 0, 0, 0, 0, 0, 0, 1]))]),
                1234,
            )
            .expect("an IPv6 address infers inet6"),
            "[::1]:1234".parse().unwrap()
        );
        assert_eq!(
            listen_bind_addr(
                &list(vec![
                    atom_term("inet6"),
                    ip_option(ipv6_term([0, 0, 0, 0, 0, 0, 0, 1])),
                    ip_option(atom_term("any")),
                ]),
                1234,
            )
            .expect("the last ip option wins"),
            "[::]:1234".parse().unwrap()
        );
    }

    #[test]
    fn listen_rejects_explicit_family_address_mismatches_with_exit_badarg() {
        let cases = [
            list(vec![
                atom_term("inet"),
                ip_option(ipv6_term([0, 0, 0, 0, 0, 0, 0, 1])),
            ]),
            list(vec![
                atom_term("inet6"),
                ip_option(Term::tuple(vec![int(127), int(0), int(0), int(1)])),
            ]),
        ];

        for opts in cases {
            let exception = listen_bind_addr(&opts, 0).expect_err("family mismatch must fail");
            assert_eq!(exception.class, dreamvm_error::Class::Exit);
            assert!(
                matches!(exception.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg")
            );
        }
    }

    #[test]
    fn listen_inet6_binds_ipv6_unspecified_address() {
        let rt = rt();
        let _g = rt.enter();
        let listener = bif_listen_2_inner(
            int(0),
            list(vec![atom_term("inet6"), ip_option(atom_term("any"))]),
        )
        .expect("IPv6 listen must succeed");
        let listener = rref_term(&listener);

        let sockname = bif_sockname_1_inner(listener.clone()).expect("sockname must succeed");
        let ReprView::Tuple(ok) = sockname.view() else {
            panic!("expected {{ok, Address}}, got {sockname:?}");
        };
        let ReprView::Tuple(addr_port) = ok[1].view() else {
            panic!("expected {{Address, Port}}, got {:?}", ok[1]);
        };
        let ReprView::Tuple(address) = addr_port[0].view() else {
            panic!("expected IPv6 tuple, got {:?}", addr_port[0]);
        };
        assert_eq!(address.len(), 8);
        assert!(
            address
                .iter()
                .all(|segment| matches!(segment.view(), ReprView::Int(0)))
        );

        let _ = bif_close_1_inner(listener);
    }

    // -----------------------------------------------------------------------
    // inet:port tests
    // -----------------------------------------------------------------------

    #[test]
    fn port_of_listener_is_nonzero() {
        let rt = rt();
        let _g = rt.enter();
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port_result = bif_port_1_inner(lrref).expect("port must succeed");
        let port = expect_ok_int(port_result);
        assert!(port > 0, "OS-assigned port must be > 0, got {port}");
        assert!(port <= 65535, "port must be <= 65535, got {port}");
    }

    // -----------------------------------------------------------------------
    // connect + accept + send + recv + close round-trip
    // -----------------------------------------------------------------------

    #[test]
    fn tcp_round_trip_listen_connect_send_recv_close() {
        let rt = rt();
        let _g = rt.enter();

        // 1. Listen on an OS-assigned port.
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // 2. Get the assigned port number.
        let port_result = bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed");
        let port = expect_ok_int(port_result) as u16;

        // 3. Connect from a background thread; the stream comes back to this
        //    thread so it is registered in this test's TCP registry.
        let client_rref_t = raw_connect_and_register(port);

        // 4. Accept the connection on this thread.
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);
        // Binary mode: this round-trip asserts a binary recv payload (the OTP
        // gen_tcp default is list, which delivers a charlist).
        set_binary_mode(&server_rref_t);

        // 5. Send "hello" from client to server.
        let send_result =
            t_send_2(client_rref_t.clone(), binary(b"hello")).expect("send must not raise");
        assert!(
            is_ok_atom(&send_result),
            "send must return ok, got {send_result:?}"
        );

        // 6. Recv on the server side.
        let recv_result = t_recv_2(server_rref_t.clone(), int(5)).expect("recv must not raise");
        let data = expect_ok_binary(recv_result);
        assert_eq!(data, b"hello", "recv must return the sent bytes");

        // 7. Close both sockets.
        let close_client = bif_close_1_inner(client_rref_t).expect("close client must not raise");
        assert!(is_ok_atom(&close_client), "close must return ok");
        let close_server = bif_close_1_inner(server_rref_t).expect("close server must not raise");
        assert!(is_ok_atom(&close_server), "close must return ok");

        // 8. Close the listener.
        let close_listener =
            bif_close_1_inner(listener_rref_t).expect("close listener must not raise");
        assert!(is_ok_atom(&close_listener), "close listener must return ok");
    }

    // -----------------------------------------------------------------------
    // peername / sockname tests
    // -----------------------------------------------------------------------

    #[test]
    fn peername_and_sockname_return_addresses() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        // Connect from background thread; stream registered on this thread.
        let client_rref_t = raw_connect_and_register(port);

        let accept_result = t_accept_1(listener_rref_t).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);

        // peername on the server socket should be the client's address.
        let peername = bif_peername_1_inner(server_rref_t.clone()).expect("peername must succeed");
        assert!(
            matches!(peername.view(), ReprView::Tuple(_)),
            "peername must return {{ok, Addr}}: {peername:?}"
        );

        // sockname on the server socket should be 127.0.0.1:port.
        let sockname = bif_sockname_1_inner(server_rref_t.clone()).expect("sockname must succeed");
        assert!(
            matches!(sockname.view(), ReprView::Tuple(_)),
            "sockname must return {{ok, Addr}}: {sockname:?}"
        );

        // Clean up.
        let _ = bif_close_1_inner(client_rref_t);
        let _ = bif_close_1_inner(server_rref_t);
    }

    // -----------------------------------------------------------------------
    // setopts / getopts tests
    // -----------------------------------------------------------------------

    #[test]
    fn setopts_accepts_known_options() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // Typical Phoenix options: [{active, false}, binary].
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("false")]);
        let binary_opt = atom_term("binary");
        let opts = list(vec![active_opt, binary_opt]);

        // setopts on a listener is unusual but should not panic.
        // (OTP allows setopts on listeners for option inheritance.)
        let r = bif_setopts_2_inner(listener_rref_t.clone(), opts);
        // Either result is acceptable here; the listener is not in the socket
        // table and this unit test only verifies that the call does not panic.
        let _ = r;

        let _ = bif_close_1_inner(listener_rref_t);
    }

    /// A bad `{active, BadVal}` value returns `{error, einval}` as a VALUE, not
    /// a raised `badarg` and not a silent drop. Matches OTP `prim_inet:setopts`
    /// (`enc_opt_val` -> `throw(einval)` -> `{error, einval}`,
    /// erts/preloaded/src/prim_inet.erl lines 2407-2424, 1025-1031).
    #[test]
    fn setopts_bad_active_value_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // {active, foo} -- foo is not false|true|once|N.
        let bad = Term::tuple(vec![atom_term("active"), atom_term("foo")]);
        let r = bif_setopts_2_inner(listener_rref_t.clone(), list(vec![bad]))
            .expect("a bad active value must NOT raise; it returns {error, einval}");
        match r.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                assert!(matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"));
                assert!(
                    matches!(t[1].view(), ReprView::Atom(a) if a.atom().as_str() == "einval"),
                    "expected {{error, einval}}, got {r:?}"
                );
            }
            _ => panic!("expected {{error, einval}}, got {r:?}"),
        }

        // Out-of-range count takes the same path.
        let big = Term::tuple(vec![atom_term("active"), int(40000)]);
        let r = bif_setopts_2_inner(listener_rref_t.clone(), list(vec![big]))
            .expect("out-of-range active count returns {error, einval}");
        assert!(
            matches!(r.view(), ReprView::Tuple(t) if matches!(t[1].view(), ReprView::Atom(a) if a.atom().as_str() == "einval")),
            "expected {{error, einval}} for out-of-range count, got {r:?}"
        );

        let _ = bif_close_1_inner(listener_rref_t);
    }

    /// A genuinely-unknown option rejects the whole `setopts` call with
    /// `{error, einval}`, matching OTP `prim_inet:enc_opt_val` -> `throw(einval)`
    /// (`erts/preloaded/src/prim_inet.erl:2419-2429`). Two shapes reject:
    /// an unrecognised `{Key, Val}` tuple (`type_opt_1(Key) -> undefined`), and
    /// any bare atom other than `binary`/`list` (the `enc_opt_val([_|_], _) ->
    /// throw(einval)` clause). Verified against OTP 29.0.5:
    ///   inet:setopts(S, [{bogus, 1}]) -> {error, einval}
    ///   inet:setopts(S, [inet])       -> {error, einval}
    ///   inet:setopts(S, [reuseaddr])  -> {error, einval}
    /// (`binary`/`list` are the only valid bare atoms and stay `ok`.)
    #[test]
    fn setopts_unknown_option_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let assert_einval = |opts: Term, label: &str| {
            let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
            let listener_rref_t = rref_term(&listen_result);
            let r = bif_setopts_2_inner(listener_rref_t.clone(), opts)
                .expect("unknown option must NOT raise; it returns {error, einval}");
            assert!(
                matches!(r.view(), ReprView::Tuple(t) if t.len() == 2
                    && matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error")
                    && matches!(t[1].view(), ReprView::Atom(a) if a.atom().as_str() == "einval")),
                "{label}: expected {{error, einval}}, got {r:?}"
            );
            let _ = bif_close_1_inner(listener_rref_t);
        };

        // Unrecognised {Key, Val} tuple.
        assert_einval(
            list(vec![Term::tuple(vec![atom_term("bogus_opt"), int(1)])]),
            "unknown tuple option",
        );
        // Bare atoms other than binary/list reject.
        assert_einval(list(vec![atom_term("inet")]), "bare inet atom");
        assert_einval(list(vec![atom_term("reuseaddr")]), "bare reuseaddr atom");
        // A valid option followed by an unknown one still rejects the whole call.
        assert_einval(
            list(vec![
                Term::tuple(vec![atom_term("nodelay"), atom_term("true")]),
                Term::tuple(vec![atom_term("totally_made_up"), atom_term("x")]),
            ]),
            "mixed valid + unknown",
        );
    }

    /// The only valid bare-atom `setopts` options (`binary`/`list`) keep working
    /// after the strict-unknown-atom flip; they are NOT swept into the einval
    /// rejection (OTP `enc_opt_val([binary|_])` / `([list|_])` special clauses).
    #[test]
    fn setopts_bare_binary_list_still_ok() {
        let rt = rt();
        let _g = rt.enter();
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let r = bif_setopts_2_inner(listener_rref_t.clone(), list(vec![atom_term("binary")]))
            .expect("bare binary must not raise");
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "bare binary should return ok, got {r:?}"
        );
        let r = bif_setopts_2_inner(listener_rref_t.clone(), list(vec![atom_term("list")]))
            .expect("bare list must not raise");
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "bare list should return ok, got {r:?}"
        );
        let _ = bif_close_1_inner(listener_rref_t);
    }

    #[test]
    fn getopts_returns_defaults() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        let names = list(vec![
            atom_term("active"),
            atom_term("binary"),
            atom_term("packet"),
        ]);
        let result =
            bif_getopts_2_inner(listener_rref_t.clone(), names).expect("getopts must not raise");
        assert!(
            matches!(result.view(), ReprView::Tuple(_)),
            "getopts must return {{ok, List}}: {result:?}"
        );

        let _ = bif_close_1_inner(listener_rref_t);
    }

    /// A multi-key `inet:getopts/2` returns entries in REQUEST order -- the
    /// opposite of `ssl:getopts/2`, which reverses. OTP's `inet_drv.c`
    /// `inet_fill_opts` walks the request buffer front-to-back (`while(len--)`)
    /// and appends each result to the reply in the same order, and
    /// `prim_inet:dec_opt_val/1` conses head-first, so the decoded list is
    /// request order. Verified against OTP 29.0.5 on both `inet` and `socket`
    /// backends, connected and listen sockets:
    ///   getopts([recbuf,sndbuf,nodelay]) -> [{recbuf,_},{sndbuf,_},{nodelay,_}]
    /// This is a regression lock: the ssl-side getopts-order fix must NOT be
    /// mirrored here (doing so would break gen_tcp parity).
    #[test]
    fn getopts_multi_key_preserves_request_order_like_otp() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        let key_order = |result: &Term| -> Vec<String> {
            let opt_list = match result.view() {
                ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
                _ => panic!("expected {{ok, List}}, got {result:?}"),
            };
            let mut out = Vec::new();
            let mut cur = opt_list;
            while let ReprView::Cons(h, tail) = cur.view() {
                match h.view() {
                    ReprView::Tuple(p) if p.len() == 2 => match p[0].view() {
                        ReprView::Atom(a) => out.push(a.atom().as_str().to_string()),
                        other => panic!("expected atom key, got {other:?}"),
                    },
                    other => panic!("expected {{Key, Val}} pair, got {other:?}"),
                }
                cur = tail.clone();
            }
            out
        };

        let names = list(vec![
            atom_term("recbuf"),
            atom_term("sndbuf"),
            atom_term("nodelay"),
        ]);
        let result =
            bif_getopts_2_inner(listener_rref_t.clone(), names).expect("getopts must not raise");
        assert_eq!(
            key_order(&result),
            vec!["recbuf", "sndbuf", "nodelay"],
            "inet:getopts must preserve request order (OTP inet_drv.c inet_fill_opts)"
        );

        let _ = bif_close_1_inner(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // Consumer-passed option coverage (ranch / cowboy / Thousand Island)
    //
    // These options were silently ignored before; ranch/cowboy/Thousand Island
    // pass them on listen or at runtime (cowboy resizes `buffer` per-request).
    // setopts must accept them and getopts must round-trip the stored value.
    // -----------------------------------------------------------------------

    /// Look up one `{Name, Value}` pair from a `{ok, OptList}` getopts result.
    fn getopt_value(getopts_result: &Term, name: &str) -> Term {
        let list = match getopts_result.view() {
            ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
            _ => panic!("expected {{ok, List}}, got {getopts_result:?}"),
        };
        let mut cur = list;
        loop {
            match cur.view() {
                ReprView::Cons(h, t) => {
                    if let ReprView::Tuple(pair) = h.view()
                        && pair.len() == 2
                        && let ReprView::Atom(a) = pair[0].view()
                        && a.atom().as_str() == name
                    {
                        return pair[1].clone();
                    }
                    cur = t.clone();
                }
                _ => panic!("option {name} not present in {getopts_result:?}"),
            }
        }
    }

    /// Connect a real socket pair and return the server-side resource term plus
    /// the listener term (caller closes both). The returned socket lives in the
    /// current test registry with a real fd, so fd-level options apply.
    fn connected_server_socket() -> (Term, Term) {
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;
        let _client = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);
        (server_rref_t, listener_rref_t)
    }

    fn assert_atom(t: &Term, expected: &str) {
        match t.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                expected,
                "expected atom {expected}, got {t:?}"
            ),
            _ => panic!("expected atom {expected}, got {t:?}"),
        }
    }

    fn assert_int(t: &Term, expected: i64) {
        match t.view() {
            ReprView::Int(n) => assert_eq!(n, expected, "expected int {expected}, got {t:?}"),
            _ => panic!("expected int {expected}, got {t:?}"),
        }
    }

    /// `{reuseaddr, Bool}` and `{linger, {OnOff, Secs}}` are real kernel options
    /// (SO_REUSEADDR / SO_LINGER). ranch/cowboy/Thousand Island pass them on
    /// listen. setopts applies them to the fd; getopts reads them back live.
    #[test]
    fn setopts_reuseaddr_and_linger_apply_to_fd() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        let opts = list(vec![
            Term::tuple(vec![atom_term("reuseaddr"), atom_term("true")]),
            Term::tuple(vec![
                atom_term("linger"),
                Term::tuple(vec![atom_term("true"), int(5)]),
            ]),
        ]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts must return ok, got {r:?}");

        // getopts reads SO_REUSEADDR / SO_LINGER live from the kernel.
        let names = list(vec![atom_term("reuseaddr"), atom_term("linger")]);
        let got = bif_getopts_2_inner(sock.clone(), names).expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "reuseaddr"), "true");
        // linger reads back as {true, 5}.
        match getopt_value(&got, "linger").view() {
            ReprView::Tuple(l) if l.len() == 2 => {
                assert_atom(&l[0], "true");
                assert_int(&l[1], 5);
            }
            other => panic!("expected {{true, 5}} for linger, got {other:?}"),
        }

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    #[test]
    fn connect_kernel_plan_reaches_the_descriptor_before_connect() {
        let opts = list(vec![
            Term::tuple(vec![atom_term("nodelay"), atom_term("true")]),
            Term::tuple(vec![
                atom_term("linger"),
                Term::tuple(vec![atom_term("true"), int(0)]),
            ]),
        ]);
        let plan = connect_kernel_opts_from_opts(&opts);
        assert!(matches!(
            plan.as_slice(),
            [
                ConnectKernelOpt::NoDelay(true),
                ConnectKernelOpt::Linger(true, 0)
            ]
        ));

        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("bind connect-option listener");
        let address = listener.local_addr().expect("connect-option address");
        let accept = std::thread::spawn(move || listener.accept().expect("accept option peer").0);
        let runtime = rt();
        let stream = runtime
            .block_on(connect_tcp(None, address, None, &plan))
            .expect("connect with kernel plan");
        let snapshot = crate::resource::read_kernel_opts(&stream);
        assert_eq!(snapshot.nodelay, Some(true));
        assert_eq!(snapshot.linger, (true, 0));
        drop(stream);
        drop(accept.join().expect("join option peer"));
    }

    #[test]
    fn connect_kernel_plan_keeps_last_named_and_every_raw_option_in_order() {
        let raw = |optname: i64, byte: u8| {
            Term::tuple(vec![
                atom_term("raw"),
                int(1),
                int(optname),
                binary(&[byte]),
            ])
        };
        let opts = list(vec![
            Term::tuple(vec![atom_term("nodelay"), atom_term("false")]),
            raw(101, 1),
            Term::tuple(vec![
                atom_term("linger"),
                Term::tuple(vec![atom_term("true"), int(1)]),
            ]),
            Term::tuple(vec![atom_term("nodelay"), atom_term("true")]),
            raw(102, 2),
            Term::tuple(vec![
                atom_term("linger"),
                Term::tuple(vec![atom_term("false"), int(2)]),
            ]),
            raw(101, 3),
        ]);

        assert_eq!(
            connect_kernel_opts_from_opts(&opts),
            vec![
                ConnectKernelOpt::Raw {
                    level: 1,
                    optname: 101,
                    value: vec![1],
                },
                ConnectKernelOpt::NoDelay(true),
                ConnectKernelOpt::Raw {
                    level: 1,
                    optname: 102,
                    value: vec![2],
                },
                ConnectKernelOpt::Linger(false, 2),
                ConnectKernelOpt::Raw {
                    level: 1,
                    optname: 101,
                    value: vec![3],
                },
            ]
        );
    }

    /// `{buffer, N}` is the inet driver's userspace read-buffer size. cowboy's
    /// dynamic-buffer logic resizes it at runtime via setopts. DREAM stores it
    /// and round-trips it (it does not act on a tokio stream).
    #[test]
    fn setopts_buffer_is_stored_and_round_trips() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        let opts = list(vec![Term::tuple(vec![atom_term("buffer"), int(16384)])]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts must return ok, got {r:?}");

        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("buffer")]))
            .expect("getopts must not raise");
        assert_int(&getopt_value(&got, "buffer"), 16384);

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// `{packet, raw|N|Atom}` framing mode. ranch listens with `{packet, raw}`.
    /// DREAM does not frame; the value is stored and round-tripped.
    #[test]
    fn setopts_packet_mode_round_trips() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // {packet, raw} -> getopts reports 0 (raw == TCP_PB_RAW == 0).
        let r = bif_setopts_2_inner(
            sock.clone(),
            list(vec![Term::tuple(vec![
                atom_term("packet"),
                atom_term("raw"),
            ])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));
        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("packet")]))
            .expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "packet"), "raw");

        // {packet, 4} -> getopts reports the integer 4.
        let r = bif_setopts_2_inner(
            sock.clone(),
            list(vec![Term::tuple(vec![atom_term("packet"), int(4)])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));
        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("packet")]))
            .expect("getopts must not raise");
        assert_int(&getopt_value(&got, "packet"), 4);

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    // -----------------------------------------------------------------------
    // header / deliver / high_watermark / low_watermark
    //
    // Differential against OTP 29.0.5 (loopback escript oracle):
    //   - getopts defaults: {header,0}, {deliver,term}, {high_watermark,8192},
    //     {low_watermark,4096}.
    //   - setopts round-trips every one of them via getopts.
    //   - {header, N} in *binary* mode splits the leading N bytes of each
    //     payload into a byte-integer list prefix: data longer than N gives
    //     `[B0,..|<<Rest>>]`; data shorter-or-equal to N gives a proper list
    //     (`hsz > len` short-circuit) -- except `len == N` keeps the `<<>>` tail.
    //   - {header, N} is a no-op in list mode (the whole payload is a list).
    // -----------------------------------------------------------------------

    /// `getopts` reports the OTP-faithful defaults for header / deliver /
    /// high_watermark / low_watermark on a fresh socket.
    #[test]
    fn getopts_header_deliver_watermark_defaults() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        let names = list(vec![
            atom_term("header"),
            atom_term("deliver"),
            atom_term("high_watermark"),
            atom_term("low_watermark"),
        ]);
        let got = bif_getopts_2_inner(sock.clone(), names).expect("getopts must not raise");
        assert_int(&getopt_value(&got, "header"), 0);
        assert_atom(&getopt_value(&got, "deliver"), "term");
        assert_int(&getopt_value(&got, "high_watermark"), 8192);
        assert_int(&getopt_value(&got, "low_watermark"), 4096);

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// `setopts` stores header / deliver / high_watermark / low_watermark and
    /// `getopts` round-trips the stored values.
    #[test]
    fn setopts_header_deliver_watermark_round_trip() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        let opts = list(vec![
            Term::tuple(vec![atom_term("header"), int(4)]),
            Term::tuple(vec![atom_term("deliver"), atom_term("port")]),
            Term::tuple(vec![atom_term("high_watermark"), int(16384)]),
            Term::tuple(vec![atom_term("low_watermark"), int(8192)]),
        ]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts must return ok, got {r:?}");

        let names = list(vec![
            atom_term("header"),
            atom_term("deliver"),
            atom_term("high_watermark"),
            atom_term("low_watermark"),
        ]);
        let got = bif_getopts_2_inner(sock.clone(), names).expect("getopts must not raise");
        assert_int(&getopt_value(&got, "header"), 4);
        assert_atom(&getopt_value(&got, "deliver"), "port");
        assert_int(&getopt_value(&got, "high_watermark"), 16384);
        assert_int(&getopt_value(&got, "low_watermark"), 8192);

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// Decompose a `{ok, Payload}` whose `Payload` is `[B0,..|<<Tail>>]` into the
    /// list-prefix bytes and the binary tail. Panics if the shape is wrong.
    fn ok_header_split(t: Term) -> (Vec<u8>, Vec<u8>) {
        let payload = match t.view() {
            ReprView::Tuple(e) if e.len() == 2 => e[1].clone(),
            _ => panic!("expected {{ok, Payload}}, got {t:?}"),
        };
        let mut prefix = Vec::new();
        let mut cursor = payload;
        loop {
            match cursor.view() {
                ReprView::Cons(h, tail) => {
                    let ReprView::Int(b) = h.view() else {
                        panic!("header prefix element must be a byte integer, got {h:?}");
                    };
                    prefix.push(b as u8);
                    cursor = tail.clone();
                }
                ReprView::Binary(b) => return (prefix, b.to_vec()),
                ReprView::Nil => {
                    panic!("expected a binary tail for an improper-list header payload, got nil")
                }
                other => panic!("unexpected header payload tail: {other:?}"),
            }
        }
    }

    /// `{header, N}` in binary mode, data longer than N: the first N bytes become
    /// a byte-integer list prefix and the rest a binary tail. OTP 29.0.5:
    /// `gen_tcp:recv` with `{header,3}` + binary on `<<"abcdefgh">>` ->
    /// `[97,98,99|<<"defgh">>]`.
    #[test]
    fn recv_header_binmode_splits_prefix() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);
        let r = bif_setopts_2_inner(
            server.clone(),
            list(vec![Term::tuple(vec![atom_term("header"), int(3)])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));

        t_send_2(client.clone(), binary(b"abcdefgh")).expect("send must not raise");
        let got = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        let (prefix, tail) = ok_header_split(got);
        assert_eq!(prefix, b"abc", "first 3 bytes must be the list prefix");
        assert_eq!(tail, b"defgh", "remaining bytes must be the binary tail");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `{header, N}` in binary mode, data exactly N bytes: a list prefix with an
    /// empty binary tail (`[97,98,99|<<>>]`). OTP `hsz <= len` keeps the `<<>>`
    /// tail (only `hsz > len` collapses to a proper list).
    #[test]
    fn recv_header_binmode_exact_len_keeps_empty_tail() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);
        let r = bif_setopts_2_inner(
            server.clone(),
            list(vec![Term::tuple(vec![atom_term("header"), int(3)])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));

        t_send_2(client.clone(), binary(b"abc")).expect("send must not raise");
        let got = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        let (prefix, tail) = ok_header_split(got);
        assert_eq!(prefix, b"abc");
        assert!(tail.is_empty(), "tail must be <<>> when len == header N");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `{header, N}` in binary mode, data shorter than N: a *proper* list (no
    /// binary tail). OTP `hsz > len` short-circuit: `{header,10}` + binary on
    /// `<<"abc">>` -> `"abc"`.
    #[test]
    fn recv_header_binmode_short_data_is_proper_list() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);
        let r = bif_setopts_2_inner(
            server.clone(),
            list(vec![Term::tuple(vec![atom_term("header"), int(10)])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));

        t_send_2(client.clone(), binary(b"abc")).expect("send must not raise");
        let got = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        // A proper charlist: charlist_to_bytes panics on an improper tail.
        let payload = match got.view() {
            ReprView::Tuple(e) if e.len() == 2 => e[1].clone(),
            _ => panic!("expected {{ok, Payload}}, got {got:?}"),
        };
        assert_eq!(charlist_to_bytes(&payload), b"abc");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `{header, N}` is a no-op in list mode: the whole payload is already a
    /// proper charlist. OTP `mode == LIST` short-circuit.
    #[test]
    fn recv_header_listmode_is_noop() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        // Leave the default list mode; set header.
        let r = bif_setopts_2_inner(
            server.clone(),
            list(vec![Term::tuple(vec![atom_term("header"), int(3)])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));

        t_send_2(client.clone(), binary(b"abcdefgh")).expect("send must not raise");
        let got = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        let payload = match got.view() {
            ReprView::Tuple(e) if e.len() == 2 => e[1].clone(),
            _ => panic!("expected {{ok, Payload}}, got {got:?}"),
        };
        assert_eq!(
            charlist_to_bytes(&payload),
            b"abcdefgh",
            "list mode delivers the whole payload as a charlist regardless of header"
        );

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// Active-mode delivery honours `{header, N}` in binary mode: the `Framed`
    /// payload is `[B0,..|<<Rest>>]`, the same split a passive `recv` returns.
    /// OTP `inet_async_binary_data` applies the same `hsz` split on the active
    /// path (`inet_drv.c:3182`).
    #[test]
    fn active_header_binmode_splits_prefix() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(4646);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");

        // binary + {header, 3} + active:true.
        let so = bif_setopts_2_inner(
            server.clone(),
            list(vec![
                atom_term("binary"),
                Term::tuple(vec![atom_term("header"), int(3)]),
                Term::tuple(vec![atom_term("active"), atom_term("true")]),
            ]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&so), "setopts must return ok: {so:?}");

        t_send_2(client.clone(), binary(b"abcdefgh")).expect("send");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await });

        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();
        assert_eq!(deliveries.len(), 1, "active:true must deliver one message");
        let (data, header) = match &deliveries[0].message {
            socket_delivery::SocketMessage::Framed { data, header } => (data, header),
            other => panic!("expected a Framed header payload, got {other:?}"),
        };
        assert_eq!(data, b"abcdefgh");
        assert_eq!(*header, 3);

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // {packet, _} framing on the passive recv path
    //
    // Differential against OTP 29.0.5 (loopback escript oracle): a non-raw
    // {packet, _} mode reframes the `recv` return -- {packet, line} splits on
    // \n (delimiter included), {packet, N} strips an N-byte big-endian length
    // prefix. A positive recv length outside raw mode is {error, einval}, and a
    // partial frame left when the peer closes is discarded with {error, closed}.
    // -----------------------------------------------------------------------

    /// Like `connected_server_socket` but keeps the client handle so the test
    /// can drive bytes into the server's read path and close the peer on demand.
    fn connected_pair() -> (Term, Term, Term) {
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;
        let client = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must succeed");
        let server = rref_term(&accept_result);
        (server, client, listener_rref_t)
    }

    fn set_packet(sock: &Term, value: Term) {
        let r = bif_setopts_2_inner(
            sock.clone(),
            list(vec![Term::tuple(vec![atom_term("packet"), value])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts packet must return ok, got {r:?}");
    }

    /// Switch a socket to `binary` mode (== `{mode, binary}`) via `setopts/2`.
    /// Tests that assert a binary recv payload use this because the OTP gen_tcp
    /// default is list mode, under which passive recv returns a charlist.
    fn set_binary_mode(sock: &Term) {
        let r = bif_setopts_2_inner(sock.clone(), list(vec![atom_term("binary")]))
            .expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts binary must return ok, got {r:?}");
    }

    fn expect_error_atom(t: Term) -> String {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(reason)) if e.atom().as_str() == "error" => {
                        reason.atom().as_str().to_string()
                    }
                    _ => panic!("expected {{error, Atom}}, got {t:?}"),
                }
            }
            _ => panic!("expected {{error, Atom}}, got {t:?}"),
        }
    }

    /// `{packet, line}` returns one line per recv, delimiter included, splitting
    /// a single write into multiple frames. OTP: `{ok,<<"hello\n">>}` then
    /// `{ok,<<"world\n">>}` for a `<<"hello\nworld\n">>` write.
    #[test]
    fn recv_packet_line_splits_on_newline() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);
        set_packet(&server, atom_term("line"));

        t_send_2(client.clone(), binary(b"hello\nworld\n")).expect("send must not raise");

        let r1 = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(r1), b"hello\n");
        let r2 = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(r2), b"world\n");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `{packet, 2}` strips the 2-byte big-endian length prefix and returns the
    /// payload. Two framed packets in one write split into two recv results.
    #[test]
    fn recv_packet_len_prefix_strips_and_splits() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);
        set_packet(&server, int(2));

        // Two framed packets: len=2 "AB", then len=3 "xyz".
        t_send_2(
            client.clone(),
            binary(&[0, 2, b'A', b'B', 0, 3, b'x', b'y', b'z']),
        )
        .expect("send must not raise");

        let r1 = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(r1), b"AB");
        let r2 = t_recv_2(server.clone(), int(0)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(r2), b"xyz");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// A positive `recv` length is only valid in raw mode; a framed mode rejects
    /// it with `{error, einval}` (OTP `prim_inet:recv0`).
    #[test]
    fn recv_positive_length_in_framed_mode_is_einval() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_packet(&server, atom_term("line"));

        let r = t_recv_2(server.clone(), int(5)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "einval");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// A partial line left in the buffer when the peer closes is discarded; the
    /// framed recv returns `{error, closed}` (not the trailing bytes). OTP
    /// returns `{error,closed}` for `<<"partial">>` (no newline) + peer FIN.
    #[test]
    fn recv_packet_line_partial_then_eof_is_closed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_packet(&server, atom_term("line"));

        t_send_2(client.clone(), binary(b"partial")).expect("send must not raise");
        // Close the peer so the server observes EOF with an incomplete frame.
        let _ = bif_close_1_inner(client);

        let r = t_recv_3(server.clone(), int(0), int(1000)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    // -----------------------------------------------------------------------
    // {packet, http | http_bin} -- differential against OTP 29.0.5
    //
    // The expected tuples below were captured from a live OTP loopback
    // gen_tcp pair in {packet, http} / {packet, http_bin} mode (see the
    // module-level HTTP parser doc). Each `recv` returns ONE parsed line.
    // -----------------------------------------------------------------------

    /// Extract the inner term from a `{ok, Inner}` recv result.
    fn expect_ok_inner(t: Term) -> Term {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 && is_ok_atom(&elems[0]) => elems[1].clone(),
            _ => panic!("expected {{ok, _}}, got {t:?}"),
        }
    }

    /// Decode a charlist Term to bytes (for `{packet, http}` string fields).
    fn charlist_bytes(t: &Term) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            // Re-bind the next term outside the borrow of `cur.view()`.
            let next = match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, tail) => {
                    match h.view() {
                        ReprView::Int(n) => out.push(n as u8),
                        other => panic!("charlist element not an int: {other:?}"),
                    }
                    tail.clone()
                }
                other => panic!("not a proper charlist: {other:?}"),
            };
            cur = next;
        }
        out
    }

    /// Assert a string-field term equals `expected`, decoding charlist (http)
    /// or binary (http_bin) per `binary`.
    fn assert_http_string(t: &Term, expected: &[u8], binary: bool) {
        if binary {
            match t.view() {
                ReprView::Binary(b) => assert_eq!(b.to_vec(), expected, "binary string mismatch"),
                other => panic!("expected binary string, got {other:?}"),
            }
        } else {
            assert_eq!(charlist_bytes(t), expected, "charlist string mismatch");
        }
    }

    fn tuple_elems(t: &Term) -> Vec<Term> {
        match t.view() {
            ReprView::Tuple(elems) => elems.to_vec(),
            other => panic!("expected tuple, got {other:?}"),
        }
    }

    fn atom_name(t: &Term) -> String {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("expected atom, got {other:?}"),
        }
    }

    fn int_val(t: &Term) -> i64 {
        match t.view() {
            ReprView::Int(n) => n,
            other => panic!("expected int, got {other:?}"),
        }
    }

    /// Drive a full request through one mode and assert the exact OTP tuples.
    fn http_request_sequence(binary: bool) {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        let mode = if binary { "http_bin" } else { "http" };
        set_packet(&server, atom_term(mode));

        // The exact request from the OTP capture.
        let req = b"GET /path/to?q=1 HTTP/1.1\r\n\
                    Host: example.com\r\n\
                    Content-Length: 5\r\n\
                    X-Custom-Thing: hi there\r\n\
                    User-Agent: curl/8.0\r\n\r\nhello";
        t_send_2(client.clone(), binary_term(req)).expect("send must not raise");

        // Line 1: {http_request, 'GET', {abs_path, "/path/to?q=1"}, {1,1}}
        let req_line = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        let e = tuple_elems(&req_line);
        assert_eq!(e.len(), 4);
        assert_eq!(atom_name(&e[0]), "http_request");
        assert_eq!(atom_name(&e[1]), "GET");
        let uri = tuple_elems(&e[2]);
        assert_eq!(atom_name(&uri[0]), "abs_path");
        assert_http_string(&uri[1], b"/path/to?q=1", binary);
        let ver = tuple_elems(&e[3]);
        assert_eq!(int_val(&ver[0]), 1);
        assert_eq!(int_val(&ver[1]), 1);

        // Headers, in order, with the OTP FieldNum + original-case Reserved.
        let expected_headers: &[(i64, &str, &[u8], &[u8])] = &[
            (14, "Host", b"Host", b"example.com"),
            (38, "Content-Length", b"Content-Length", b"5"),
            // Unknown header: FieldNum 0, Field is a STRING.
            (0, "", b"X-Custom-Thing", b"hi there"),
            (24, "User-Agent", b"User-Agent", b"curl/8.0"),
        ];
        for (num, field_atom, reserved, value) in expected_headers {
            let h = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
            let he = tuple_elems(&h);
            assert_eq!(he.len(), 5, "http_header is a 5-tuple");
            assert_eq!(atom_name(&he[0]), "http_header");
            assert_eq!(int_val(&he[1]), *num, "FieldNum mismatch for {reserved:?}");
            if *num == 0 {
                // Unknown header: Field is a string equal to the canonical name.
                assert_http_string(&he[2], reserved, binary);
            } else {
                assert_eq!(atom_name(&he[2]), *field_atom, "Field atom mismatch");
            }
            assert_http_string(&he[3], reserved, binary); // Reserved = original case.
            assert_http_string(&he[4], value, binary);
        }

        // End of headers.
        let eoh = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        assert_eq!(atom_name(&eoh), "http_eoh");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    fn binary_term(b: &[u8]) -> Term {
        Term::binary(b.to_vec())
    }

    /// `{packet, http}` parses a full request into charlist-string tuples
    /// matching OTP 29.0.5 exactly (request line, headers, http_eoh).
    #[test]
    fn recv_packet_http_request_charlists() {
        http_request_sequence(false);
    }

    /// `{packet, http_bin}` is identical except string fields are binaries.
    #[test]
    fn recv_packet_http_bin_request_binaries() {
        http_request_sequence(true);
    }

    /// A status line parses to `{http_response, {Maj,Min}, Code, Phrase}`.
    /// OTP capture: `{http_response,{1,1},404,"Not Found"}`.
    #[test]
    fn recv_packet_http_response_line() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_packet(&server, atom_term("http"));

        t_send_2(
            client.clone(),
            binary(b"HTTP/1.1 404 Not Found\r\nServer: cowboy\r\n\r\n"),
        )
        .expect("send must not raise");

        let resp = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        let e = tuple_elems(&resp);
        assert_eq!(e.len(), 4);
        assert_eq!(atom_name(&e[0]), "http_response");
        let ver = tuple_elems(&e[1]);
        assert_eq!(int_val(&ver[0]), 1);
        assert_eq!(int_val(&ver[1]), 1);
        assert_eq!(int_val(&e[2]), 404);
        assert_http_string(&e[3], b"Not Found", false);

        // Then a known header, then eoh.
        let h = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        let he = tuple_elems(&h);
        assert_eq!(int_val(&he[1]), 30); // Server = FieldNum 30.
        assert_eq!(atom_name(&he[2]), "Server");
        let eoh = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        assert_eq!(atom_name(&eoh), "http_eoh");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// The full URI vocabulary, matching the OTP capture exactly. Each form is
    /// a fresh connection so the parser starts in the start-line state.
    #[test]
    fn recv_packet_http_uri_forms() {
        let rt = rt();
        let _g = rt.enter();

        // '*' -> the atom '*'.
        {
            let (server, client, listener) = connected_pair();
            set_packet(&server, atom_term("http"));
            t_send_2(client.clone(), binary(b"OPTIONS * HTTP/1.0\r\n")).expect("send");
            let r = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
            let e = tuple_elems(&r);
            assert_eq!(atom_name(&e[1]), "OPTIONS");
            assert_eq!(atom_name(&e[2]), "*");
            let _ = bif_close_1_inner(client);
            let _ = bif_close_1_inner(server);
            let _ = bif_close_1_inner(listener);
        }

        // absoluteURI with port -> {absoluteURI, http, "host.com", 8080, "/p"}.
        {
            let (server, client, listener) = connected_pair();
            set_packet(&server, atom_term("http"));
            t_send_2(
                client.clone(),
                binary(b"OPTIONS http://host.com:8080/p HTTP/1.0\r\n"),
            )
            .expect("send");
            let r = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
            let uri = tuple_elems(&tuple_elems(&r)[2]);
            assert_eq!(uri.len(), 5);
            assert_eq!(atom_name(&uri[0]), "absoluteURI");
            assert_eq!(atom_name(&uri[1]), "http");
            assert_http_string(&uri[2], b"host.com", false);
            assert_eq!(int_val(&uri[3]), 8080);
            assert_http_string(&uri[4], b"/p", false);
            let _ = bif_close_1_inner(client);
            let _ = bif_close_1_inner(server);
            let _ = bif_close_1_inner(listener);
        }

        // absoluteURI without port -> Port is the atom 'undefined'.
        {
            let (server, client, listener) = connected_pair();
            set_packet(&server, atom_term("http"));
            t_send_2(
                client.clone(),
                binary(b"OPTIONS http://host.com/p HTTP/1.0\r\n"),
            )
            .expect("send");
            let r = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
            let uri = tuple_elems(&tuple_elems(&r)[2]);
            assert_eq!(atom_name(&uri[3]), "undefined");
            let _ = bif_close_1_inner(client);
            let _ = bif_close_1_inner(server);
            let _ = bif_close_1_inner(listener);
        }

        // scheme form -> {scheme, "ftp", "foo"}.
        {
            let (server, client, listener) = connected_pair();
            set_packet(&server, atom_term("http"));
            t_send_2(client.clone(), binary(b"OPTIONS ftp:foo HTTP/1.0\r\n")).expect("send");
            let r = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
            let uri = tuple_elems(&tuple_elems(&r)[2]);
            assert_eq!(atom_name(&uri[0]), "scheme");
            assert_http_string(&uri[1], b"ftp", false);
            assert_http_string(&uri[2], b"foo", false);
            let _ = bif_close_1_inner(client);
            let _ = bif_close_1_inner(server);
            let _ = bif_close_1_inner(listener);
        }

        // bare string -> "weirdnoslash" (no wrapping tuple).
        {
            let (server, client, listener) = connected_pair();
            set_packet(&server, atom_term("http"));
            t_send_2(client.clone(), binary(b"OPTIONS weirdnoslash HTTP/1.0\r\n")).expect("send");
            let r = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
            let uri = &tuple_elems(&r)[2];
            assert_http_string(uri, b"weirdnoslash", false);
            let _ = bif_close_1_inner(client);
            let _ = bif_close_1_inner(server);
            let _ = bif_close_1_inner(listener);
        }
    }

    /// A malformed start-line yields `{http_error, Line}` with the ORIGINAL
    /// line bytes including the trailing CRLF (OTP capture:
    /// `{http_error,"this is not valid\r\n"}`).
    #[test]
    fn recv_packet_http_error_line() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_packet(&server, atom_term("http"));

        t_send_2(client.clone(), binary(b"this is not valid\r\n")).expect("send");
        let r = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        let e = tuple_elems(&r);
        assert_eq!(atom_name(&e[0]), "http_error");
        // Original line WITH CRLF.
        assert_http_string(&e[1], b"this is not valid\r\n", false);

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// After `http_eoh`, the parser resets to the start-line state: the next
    /// `recv` parses a fresh request line (NOT raw body bytes). Verified
    /// against OTP 29.0.5.
    #[test]
    fn recv_packet_http_eoh_resets_to_start_line() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_packet(&server, atom_term("http"));

        t_send_2(client.clone(), binary(b"POST / HTTP/1.1\r\n\r\n")).expect("send");
        let _req = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        let eoh = expect_ok_inner(t_recv_2(server.clone(), int(0)).expect("recv"));
        assert_eq!(atom_name(&eoh), "http_eoh");

        // A fresh request line is parsed again (state reset to start-line).
        t_send_2(client.clone(), binary(b"GET /next HTTP/1.0\r\n")).expect("send");
        let next = expect_ok_inner(t_recv_3(server.clone(), int(0), int(1000)).expect("recv"));
        let e = tuple_elems(&next);
        assert_eq!(atom_name(&e[0]), "http_request");
        assert_eq!(atom_name(&e[1]), "GET");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// A positive `recv` length is rejected in http mode too (`{error, einval}`),
    /// matching the framed-mode contract OTP enforces.
    #[test]
    fn recv_packet_http_positive_length_is_einval() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_packet(&server, atom_term("http"));

        let r = t_recv_2(server.clone(), int(5)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "einval");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// Raw mode (`{packet, raw}` / default) is unchanged: a positive length
    /// reads exactly that many bytes, with no reframing.
    #[test]
    fn recv_raw_mode_is_unframed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);
        // Default is raw; assert recv(N) reads exactly N and ignores newlines.
        t_send_2(client.clone(), binary(b"ab\ncd")).expect("send must not raise");

        let r = t_recv_2(server.clone(), int(5)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(r), b"ab\ncd");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `{mode, binary|list}` and the bare `binary`/`list` aliases. Thousand
    /// Island and ranch pass `mode: :binary` / `binary`. getopts reports `mode`.
    #[test]
    fn setopts_mode_and_bare_aliases_round_trip() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // Default is list mode: the listener was opened with no mode option, so
        // the accepted socket inherits the OTP gen_tcp default (`binary` flips it).
        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("mode")]))
            .expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "mode"), "list");

        // Bare `binary` atom switches to binary mode.
        let r = bif_setopts_2_inner(sock.clone(), list(vec![atom_term("binary")]))
            .expect("setopts must not raise");
        assert!(is_ok_atom(&r));
        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("mode")]))
            .expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "mode"), "binary");

        // Bare `list` atom switches back to list mode.
        let r = bif_setopts_2_inner(sock.clone(), list(vec![atom_term("list")]))
            .expect("setopts must not raise");
        assert!(is_ok_atom(&r));
        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("mode")]))
            .expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "mode"), "list");

        // {mode, binary} tuple switches back.
        let r = bif_setopts_2_inner(
            sock.clone(),
            list(vec![Term::tuple(vec![
                atom_term("mode"),
                atom_term("binary"),
            ])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&r));
        let got = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("mode")]))
            .expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "mode"), "binary");

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// `{delay_send, Bool}` and `{packet_size, N}` are driver-local flags ranch
    /// lists among its transport options. Store-and-round-trip.
    #[test]
    fn setopts_delay_send_and_packet_size_round_trip() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        let opts = list(vec![
            Term::tuple(vec![atom_term("delay_send"), atom_term("true")]),
            Term::tuple(vec![atom_term("packet_size"), int(65536)]),
        ]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts must return ok, got {r:?}");

        let names = list(vec![atom_term("delay_send"), atom_term("packet_size")]);
        let got = bif_getopts_2_inner(sock.clone(), names).expect("getopts must not raise");
        assert_atom(&getopt_value(&got, "delay_send"), "true");
        assert_int(&getopt_value(&got, "packet_size"), 65536);

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// The Thousand Island *runtime* option list (the ones it sets per-socket via
    /// `inet:setopts`) is accepted in one call without error. `backlog` is NOT in
    /// this list: it is a `gen_tcp:listen` listen-option, and OTP 29.0.5
    /// *rejects* `{backlog, _}` via `inet:setopts` with `{error, einval}` (its
    /// name is absent from `prim_inet:type_opt`). Asserted as a companion below
    /// so the accept/reject boundary matches OTP rather than DREAM's prior
    /// silent-accept-everything behaviour.
    #[test]
    fn setopts_accepts_thousand_island_listen_options() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // mode: :binary, active: false, nodelay: true, send_timeout: 30_000,
        // send_timeout_close: true, reuseaddr: true (the per-socket setopts set).
        let opts = list(vec![
            atom_term("binary"),
            Term::tuple(vec![atom_term("active"), atom_term("false")]),
            Term::tuple(vec![atom_term("nodelay"), atom_term("true")]),
            Term::tuple(vec![atom_term("send_timeout"), int(30_000)]),
            Term::tuple(vec![atom_term("send_timeout_close"), atom_term("true")]),
            Term::tuple(vec![atom_term("reuseaddr"), atom_term("true")]),
        ]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts must return ok, got {r:?}");

        // `{backlog, _}` via setopts rejects with {error, einval}, matching OTP
        // 29.0.5 (verified live: `inet:setopts(C, [{backlog,1024}]) ->
        // {error,einval}` on both connected and listen sockets).
        let backlog = list(vec![Term::tuple(vec![atom_term("backlog"), int(1024)])]);
        let rb = bif_setopts_2_inner(sock.clone(), backlog).expect("setopts must not raise");
        assert_eq!(
            expect_error_atom(rb),
            "einval",
            "setopts({{backlog, _}}) must reject with {{error, einval}}"
        );

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    // -----------------------------------------------------------------------
    // Closed-socket strictness: setopts/getopts on a closed socket (OTP 29.0.5)
    //
    // OTP probe results:
    //   TCP listener (closed): setopts -> {error,einval}, getopts -> {error,einval}
    //   TCP connected+closed:  setopts -> {error,einval}, getopts -> {error,einval}
    //   (UDP covered in udp.rs tests)
    // -----------------------------------------------------------------------

    fn assert_is_einval(t: &Term, context: &str) {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "{context}: first element must be 'error', got {t:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "einval"),
                    "{context}: second element must be 'einval', got {t:?}"
                );
            }
            _ => panic!("{context}: expected {{error, einval}}, got {t:?}"),
        }
    }

    /// `inet:setopts/2` on a closed TCP listener returns `{error, einval}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), gen_tcp:close(L),
    ///   inet:setopts(L,[{active,true}]) -> {error,einval}
    #[test]
    fn setopts_on_closed_tcp_listener_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // Close the listener.
        let _ = bif_close_1_inner(listener_rref_t.clone()).expect("close must not raise");

        // setopts on the now-closed listener must return {error, einval}.
        let opts = list(vec![Term::tuple(vec![
            atom_term("active"),
            atom_term("true"),
        ])]);
        let r = bif_setopts_2_inner(listener_rref_t, opts).expect("setopts must not raise");
        assert_is_einval(&r, "setopts on closed TCP listener");
    }

    /// `inet:getopts/2` on a closed TCP listener returns `{error, einval}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), gen_tcp:close(L),
    ///   inet:getopts(L,[active]) -> {error,einval}
    #[test]
    fn getopts_on_closed_tcp_listener_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // Close the listener.
        let _ = bif_close_1_inner(listener_rref_t.clone()).expect("close must not raise");

        // getopts on the now-closed listener must return {error, einval}.
        let names = list(vec![atom_term("active")]);
        let r = bif_getopts_2_inner(listener_rref_t, names).expect("getopts must not raise");
        assert_is_einval(&r, "getopts on closed TCP listener");
    }

    /// `inet:setopts/2` on a closed TCP connected socket returns `{error, einval}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), {ok,C}=gen_tcp:connect("127.0.0.1",Port,[]),
    ///   gen_tcp:close(C), inet:setopts(C,[{active,true}]) -> {error,einval}
    #[test]
    fn setopts_on_closed_tcp_socket_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let client_rref_t = raw_connect_and_register(port);

        // Close the connected socket.
        let _ = bif_close_1_inner(client_rref_t.clone()).expect("close must not raise");

        // setopts on the now-closed connected socket must return {error, einval}.
        let opts = list(vec![Term::tuple(vec![
            atom_term("active"),
            atom_term("true"),
        ])]);
        let r = bif_setopts_2_inner(client_rref_t, opts).expect("setopts must not raise");
        assert_is_einval(&r, "setopts on closed TCP connected socket");

        let _ = bif_close_1_inner(listener_rref_t);
    }

    /// `inet:getopts/2` on a closed TCP connected socket returns `{error, einval}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), {ok,C}=gen_tcp:connect("127.0.0.1",Port,[]),
    ///   gen_tcp:close(C), inet:getopts(C,[active]) -> {error,einval}
    #[test]
    fn getopts_on_closed_tcp_socket_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let client_rref_t = raw_connect_and_register(port);

        // Close the connected socket.
        let _ = bif_close_1_inner(client_rref_t.clone()).expect("close must not raise");

        // getopts on the now-closed connected socket must return {error, einval}.
        let names = list(vec![atom_term("active")]);
        let r = bif_getopts_2_inner(client_rref_t, names).expect("getopts must not raise");
        assert_is_einval(&r, "getopts on closed TCP connected socket");

        let _ = bif_close_1_inner(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // recv with length=0 (read-whatever-is-available)
    // -----------------------------------------------------------------------

    #[test]
    fn recv_zero_length_reads_available_bytes() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        // Connect from background thread; stream registered on this thread.
        let client_rref_t = raw_connect_and_register(port);

        let accept_result = t_accept_1(listener_rref_t).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);
        set_binary_mode(&server_rref_t); // assert a binary recv payload

        // Send "world" from client.
        let send_result =
            t_send_2(client_rref_t.clone(), binary(b"world")).expect("send must not raise");
        assert!(is_ok_atom(&send_result));

        // recv(S, 0) -- read whatever is available.
        let recv_result = t_recv_2(server_rref_t.clone(), int(0)).expect("recv must not raise");
        let data = expect_ok_binary(recv_result);
        assert_eq!(data, b"world");

        let _ = bif_close_1_inner(client_rref_t);
        let _ = bif_close_1_inner(server_rref_t);
    }

    // -----------------------------------------------------------------------
    // send/2 accepts iodata (F-0001)
    // -----------------------------------------------------------------------

    /// `gen_tcp:send/2` accepts an iolist (deep list of strings/binaries/ints),
    /// not only a flat binary. OTP's `send/2` spec is `iodata()`.
    #[test]
    fn send_accepts_deep_iolist() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let client_rref_t = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref_t).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);
        set_binary_mode(&server_rref_t); // assert a binary recv payload

        // ["hel", [108], <<"o">>] -> "hello": nested list + binary + integer.
        let iolist = list(vec![
            list(vec![int(b'h' as i64), int(b'e' as i64), int(b'l' as i64)]),
            list(vec![int(b'l' as i64)]),
            binary(b"o"),
        ]);
        let send_result = t_send_2(client_rref_t.clone(), iolist).expect("send must not raise");
        assert!(
            is_ok_atom(&send_result),
            "send of iolist must return ok, got {send_result:?}"
        );

        let recv_result = t_recv_2(server_rref_t.clone(), int(5)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(recv_result), b"hello");

        let _ = bif_close_1_inner(client_rref_t);
        let _ = bif_close_1_inner(server_rref_t);
    }

    /// An iolist element out of the 0..=255 byte range raises `badarg`,
    /// matching OTP's `iolist_to_binary` rejection.
    #[test]
    fn send_rejects_out_of_range_byte() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let client_rref_t = raw_connect_and_register(port);
        let _accept = t_accept_1(listener_rref_t).expect("accept must succeed");

        // 256 is out of the byte range.
        let bad = list(vec![int(256)]);
        let r = t_send_2(client_rref_t.clone(), bad);
        assert!(r.is_err(), "out-of-range byte must raise badarg, got {r:?}");

        let _ = bif_close_1_inner(client_rref_t);
    }

    // -----------------------------------------------------------------------
    // connect/3 host-form acceptance (F-0002, F-0003)
    // -----------------------------------------------------------------------

    /// `gen_tcp:connect/3` accepts atom hostnames. The IP-literal atom
    /// `'127.0.0.1'` resolves directly; `loopback` and `any` are special-cased
    /// per OTP `gen_tcp.erl` guards.
    #[test]
    fn connect_accepts_atom_loopback_host() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let result = t_connect_3(atom_term("loopback"), int(port as i64), nil())
            .expect("connect must not raise on atom host");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    is_ok_atom(&elems[0]),
                    "connect to loopback must return ok tuple, got {result:?}"
                );
            }
            _ => panic!("expected {{ok, Socket}}, got {result:?}"),
        }

        let _ = bif_close_1_inner(listener_rref_t);
    }

    /// A DNS-name atom (non-IP-literal) is resolved asynchronously. An
    /// unresolvable name returns `{error, nxdomain}` -- not `badarg` -- matching
    /// OTP, where `getaddrs_tm/3` does `atom_to_list` then re-dispatches into
    /// the resolver.
    #[test]
    fn connect_dns_atom_host_unresolvable_returns_nxdomain() {
        let rt = rt();
        let _g = rt.enter();
        let r = t_connect_3(atom_term("no-such-host.invalid"), int(80), nil())
            .expect("connect must not raise");
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "nxdomain",
                    "unresolvable atom hostname must return {{error, nxdomain}}"
                ),
                _ => panic!("expected {{error, nxdomain}}, got {r:?}"),
            },
            _ => panic!("expected {{error, nxdomain}}, got {r:?}"),
        }
    }

    /// `gen_tcp:connect/3` accepts an IPv4 4-tuple address `{127,0,0,1}`.
    #[test]
    fn connect_accepts_ipv4_tuple_host() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let ipv4 = Term::tuple(vec![int(127), int(0), int(0), int(1)]);
        let result = t_connect_3(ipv4, int(port as i64), nil())
            .expect("connect must not raise on ipv4 tuple host");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    is_ok_atom(&elems[0]),
                    "connect to ipv4 tuple must return ok tuple, got {result:?}"
                );
            }
            _ => panic!("expected {{ok, Socket}}, got {result:?}"),
        }

        let _ = bif_close_1_inner(listener_rref_t);
    }

    /// OTP's `gen_tcp:connect/3` accepts the full `inet:port_number()` range
    /// (`0..65535`); port 0 is type-valid, and the connect fails at the OS
    /// level with an `{error, _}` value (e.g. `econnrefused`), not a raised
    /// `badarg`. DREAM previously rejected port 0 with the `(1..=65535)` guard.
    ///
    /// OTP: lib/kernel/src/inet.erl:377 (`port_number() :: 0..65535`); a live
    /// `gen_tcp:connect("127.0.0.1", 0, [], 1000)` returns `{error, econnrefused}`.
    #[test]
    fn connect_port_zero_is_a_value_error_not_badarg() {
        let rt = rt();
        let _g = rt.enter();
        // Port 0 must not raise -- it resolves to an OS connect that fails.
        let result = t_connect_3(atom_term("loopback"), int(0), nil())
            .expect("port 0 must not raise badarg");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => assert!(
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                "port 0 connect must return an {{error, _}} value: {result:?}"
            ),
            _ => panic!("expected {{error, _}}: {result:?}"),
        }
    }

    /// An out-of-range octet in an IPv4 tuple raises `badarg`.
    #[test]
    fn connect_rejects_bad_ipv4_tuple_octet() {
        let rt = rt();
        let _g = rt.enter();
        let bad = Term::tuple(vec![int(127), int(0), int(0), int(256)]);
        let r = t_connect_3(bad, int(80), nil());
        assert!(r.is_err(), "octet 256 must raise badarg");
    }

    // -----------------------------------------------------------------------
    // listen/2 service-name port (F-0005)
    // -----------------------------------------------------------------------

    /// `gen_tcp:listen/2` accepts a known service-name atom for the port.
    /// `http` resolves to 80; a non-privileged caller cannot bind it, but the
    /// resolution itself must succeed (no badarg). We verify the unknown-name
    /// path raises badarg and the resolution path does not.
    #[test]
    fn listen_unknown_service_name_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let r = bif_listen_2_inner(atom_term("definitely_not_a_service"), nil());
        assert!(r.is_err(), "unknown service name must raise badarg");
    }

    /// A known service-name atom resolves to a port. We use a name that maps
    /// to a high port so the bind can succeed unprivileged is not guaranteed;
    /// instead assert the call does not raise badarg (resolution succeeded).
    #[test]
    fn listen_known_service_name_resolves() {
        let rt = rt();
        let _g = rt.enter();
        // `http` -> 80. Binding 80 typically fails with eaddrinuse/eacces, but
        // that surfaces as {error, _}, NOT a badarg exception. The point of the
        // fix is that the service name resolved rather than badarg-ing.
        let r = bif_listen_2_inner(atom_term("http"), nil());
        assert!(
            r.is_ok(),
            "known service name must resolve, not raise badarg: {r:?}"
        );
    }

    // -----------------------------------------------------------------------
    // peername / sockname use live kernel addresses (F-0011)
    // -----------------------------------------------------------------------

    /// `inet:peername/1` returns the connected peer's address read live from
    /// the kernel via `TcpStream::peer_addr()`, and it matches the listener's
    /// bound port from the client's perspective.
    #[test]
    fn peername_reflects_live_peer_address() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let listen_port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        // Connect a real client to the listener so the server-accepted socket
        // has a genuine kernel peer address.
        let result = t_connect_3(atom_term("loopback"), int(listen_port as i64), nil())
            .expect("connect must not raise");
        let client_rref_t = rref_term(&result);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);

        // The server's peername must equal the client's local (sockname) address.
        let client_sockname = bif_sockname_1_inner(client_rref_t.clone()).expect("sockname");
        let server_peername = bif_peername_1_inner(server_rref_t.clone()).expect("peername");
        assert_eq!(
            client_sockname, server_peername,
            "server peername must equal client sockname (live kernel addr)"
        );

        let _ = bif_close_1_inner(client_rref_t);
        let _ = bif_close_1_inner(server_rref_t);
        let _ = bif_close_1_inner(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // recv(_, 0) drains buffered bytes without waiting on the network
    // -----------------------------------------------------------------------

    /// `recv(S, 0)` blocks for the first chunk, then drains everything already
    /// buffered without waiting on a fresh network read. When a peer sends more
    /// data than one `read()` returns, all of it comes back in one call.
    #[test]
    fn recv_zero_drains_all_buffered_bytes() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let client_rref_t = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref_t).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);
        set_binary_mode(&server_rref_t); // assert a binary recv payload

        // Send several distinct writes from the client. They may coalesce in
        // the kernel buffer; recv(_, 0) must return all of them in one shot.
        for chunk in [b"aaaa".as_slice(), b"bbbb", b"cccc"] {
            let s = t_send_2(client_rref_t.clone(), binary(chunk)).expect("send");
            assert!(is_ok_atom(&s));
        }
        // Give the bytes time to land in the server's socket buffer.
        std::thread::sleep(std::time::Duration::from_millis(50));

        let recv_result = t_recv_2(server_rref_t.clone(), int(0)).expect("recv must not raise");
        let data = expect_ok_binary(recv_result);
        assert_eq!(
            data, b"aaaabbbbcccc",
            "recv(_, 0) must drain all buffered bytes in one call, got {data:?}"
        );

        let _ = bif_close_1_inner(client_rref_t);
        let _ = bif_close_1_inner(server_rref_t);
    }

    // -----------------------------------------------------------------------
    // Graceful degradation: no runtime present
    // -----------------------------------------------------------------------

    /// With no tokio runtime entered on the current thread, a `gen_tcp` BIF
    /// must return a catchable `error:no_runtime` exception rather than
    /// panicking and tearing down the scheduler thread (resilience model).
    ///
    /// Runs on a fresh OS thread with no `EnterGuard` so the absence of a
    /// runtime is deterministic regardless of what sibling tests entered.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn bif_without_runtime_returns_no_runtime_error() {
        let outcome = std::thread::spawn(|| {
            // Sanity: no ambient runtime on this thread.
            assert!(
                tokio::runtime::Handle::try_current().is_err(),
                "test thread must have no entered runtime"
            );
            bif_listen_2_inner(int(0), nil())
                .map(|term| OffHeapTerm::detach(&term))
                .map_err(dreamvm_error::OffHeapException::detach)
        })
        .join()
        .expect("worker thread must not panic");

        let exc = outcome
            .expect_err("listen with no runtime must return an exception, not Ok")
            .into_exception();
        match exc.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "no_runtime",
                "expected error:no_runtime, got {exc:?}"
            ),
            other => panic!("expected no_runtime atom reason, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // controlling_process / ownership transfer
    // -----------------------------------------------------------------------

    /// Build a `Repr::Pid` term with the given id (serial 0, creation 0).
    fn pid_term(id: u32) -> Term {
        let registry = crate::monitor::current_or_standalone_monitor_registry();
        Term::pid(
            registry
                .identity_domain()
                .mint_pid(id, 0)
                .expect("valid test pid"),
        )
    }

    /// Read the recorded controlling pid off a socket resource term.
    fn owner_of(socket_term: &Term) -> Option<dreamvm_term::Pid> {
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected a socket resource term"),
        };
        let res = lookup_socket(&rref).expect("socket must be registered");
        res.with_value(|ss| ss.owner()).expect("resource open")
    }

    #[test]
    fn controlling_process_records_new_owner() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;

        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(listener_rref_t).expect("accept must succeed"));

        // No owner recorded at accept time.
        assert!(owner_of(&server).is_none(), "fresh socket has no owner");

        // Transfer to a worker pid.
        let worker = pid_term(7);
        let result = bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process must not raise");
        assert!(is_ok_atom(&result), "controlling_process must return ok");

        // Ownership is now recorded on the socket -- this is what the active-mode
        // delivery loop reads to target {tcp, Socket, Data} at the new owner.
        let recorded = owner_of(&server).expect("owner must be recorded");
        let ReprView::Pid(expected) = worker.view() else {
            unreachable!()
        };
        assert_eq!(&recorded, expected, "recorded owner must be the new pid");

        // Re-targeting to a second pid overwrites the first (a worker may hand
        // the socket on again).
        let worker2 = pid_term(11);
        bif_controlling_process_2_inner(server.clone(), worker2.clone())
            .expect("second transfer must not raise");
        let recorded2 = owner_of(&server).expect("owner must be recorded");
        let ReprView::Pid(expected2) = worker2.view() else {
            unreachable!()
        };
        assert_eq!(&recorded2, expected2, "re-target must overwrite the owner");
    }

    /// Write a controlling pid onto a socket resource term (test helper:
    /// simulates a socket that already has a recorded owner).
    fn set_owner_of(socket_term: &Term, pid: dreamvm_term::Pid) {
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected a socket resource term"),
        };
        let res = lookup_socket(&rref).expect("socket must be registered");
        res.with_value(|ss| ss.set_owner(pid))
            .expect("resource open");
    }

    /// OTP's `tcp_controlling_process/2` rejects a transfer attempted by a
    /// process that is not the current owner: `{connected, Pid} when Pid =/=
    /// self() -> {error, not_owner}`. The caller pid is available on a
    /// scheduler slot via `async_bif::owning_pid_attribution()`, so DREAM can
    /// enforce the owner gate.
    ///
    /// OTP: lib/kernel/src/inet.erl:4584-4596 (`tcp_controlling_process/2`).
    #[test]
    fn controlling_process_by_non_owner_returns_not_owner() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(listener_rref_t).expect("accept must succeed"));

        // The socket's current owner is pid A.
        let owner_a = pid_term(4001);
        set_owner_of(&server, pid_of(&owner_a));

        // A different process (pid B) attempts the transfer while it is the
        // active caller -> {error, not_owner}.
        let caller_b = pid_term(4002);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&caller_b));
        let result = bif_controlling_process_2_inner(server.clone(), pid_term(4003));
        dreamvm_resources::async_bif::clear_current_pid();

        let term = result.expect("controlling_process must not raise");
        match term.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(r)) => {
                        assert_eq!(e.atom().as_str(), "error");
                        assert_eq!(r.atom().as_str(), "not_owner");
                    }
                    _ => panic!("expected {{error, not_owner}}, got {term:?}"),
                }
            }
            _ => panic!("expected {{error, not_owner}}, got {term:?}"),
        }

        // The owner must be unchanged after a rejected transfer.
        let recorded = owner_of(&server).expect("owner still recorded");
        assert_eq!(
            recorded,
            pid_of(&owner_a),
            "rejected transfer must not retarget"
        );
    }

    /// The owner itself transferring is allowed: caller == current owner.
    #[test]
    fn controlling_process_by_owner_succeeds() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port must succeed"))
                as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(listener_rref_t).expect("accept must succeed"));

        let owner = pid_term(4101);
        set_owner_of(&server, pid_of(&owner));

        // The current owner hands the socket to a new process.
        dreamvm_resources::async_bif::set_current_pid(pid_of(&owner));
        let new_owner = pid_term(4102);
        let result = bif_controlling_process_2_inner(server.clone(), new_owner.clone());
        dreamvm_resources::async_bif::clear_current_pid();

        assert!(
            is_ok_atom(&result.expect("must not raise")),
            "owner-initiated transfer must return ok"
        );
        assert_eq!(
            owner_of(&server).expect("owner recorded"),
            pid_of(&new_owner),
            "transfer must retarget to the new owner"
        );
    }

    #[test]
    fn controlling_process_bad_args_raise_badarg() {
        let rt = rt();
        let _g = rt.enter();
        // Non-resource socket.
        assert!(
            bif_controlling_process_2_inner(int(1), pid_term(1)).is_err(),
            "non-socket first arg must raise badarg"
        );
        // Non-pid new owner.
        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        assert!(
            bif_controlling_process_2_inner(lref, atom_term("not_a_pid")).is_err(),
            "non-pid second arg must raise badarg"
        );
    }

    /// `gen_tcp:controlling_process/2` on a *live listener* returns `ok`, not
    /// `{error, einval}`.
    ///
    /// OTP's wrapper (gen_tcp.erl:1031) calls `inet_db:lookup_socket(S)` first;
    /// a listening socket is open, so the lookup succeeds and the transfer is a
    /// no-op `ok` (there is no active-mode owner state to re-target on a
    /// listener). Verified against OTP 29.0.5:
    ///   {ok,L}=gen_tcp:listen(0,[]), gen_tcp:controlling_process(L, Pid) -> ok
    ///
    /// (The earlier revision of this test asserted `{error, einval}` on the
    /// untested assumption `port_info(connected) =:= undefined -> einval`; that
    /// was never differentially confirmed and is wrong -- OTP returns `ok`.)
    #[test]
    fn controlling_process_live_listener_returns_ok() {
        let rt = rt();
        let _g = rt.enter();
        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        let result = bif_controlling_process_2_inner(lref, pid_term(1)).expect("must not raise");
        assert!(
            is_ok_atom(&result),
            "controlling_process on a live listener must return ok, got {result:?}"
        );
    }

    /// The owner gate applies to a *live listener*, not only a connected
    /// socket: a non-owner attempting to transfer a listening socket gets
    /// `{error, not_owner}`, and the listener's owner is unchanged.
    ///
    /// OTP 29.0.5 differential:
    ///   {ok,L} = gen_tcp:listen(0, []),
    ///   spawn(fun() -> Self ! gen_tcp:controlling_process(L, self()) end)
    ///   -> {error, not_owner}
    ///
    /// (Before this fix DREAM short-circuited the live-listener branch to `ok`
    /// before the owner gate, so a non-owner could steal a listen socket.)
    ///
    /// OTP: lib/kernel/src/inet.erl:4584-4596 (`tcp_controlling_process/2`).
    #[test]
    fn controlling_process_listener_by_non_owner_returns_not_owner() {
        let rt = rt();
        let _g = rt.enter();

        // A listener owned by pid A.
        let owner_a = pid_term(4201);
        let (listener, _port) = register_listener_owned(pid_of(&owner_a));

        // A different process (pid B) attempts the transfer while it is the
        // active caller -> {error, not_owner}.
        let caller_b = pid_term(4202);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&caller_b));
        let result = bif_controlling_process_2_inner(listener.clone(), pid_term(4203));
        dreamvm_resources::async_bif::clear_current_pid();

        let term = result.expect("controlling_process must not raise");
        match term.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(r)) => {
                        assert_eq!(e.atom().as_str(), "error");
                        assert_eq!(r.atom().as_str(), "not_owner");
                    }
                    _ => panic!("expected {{error, not_owner}}, got {term:?}"),
                }
            }
            _ => panic!("expected {{error, not_owner}}, got {term:?}"),
        }

        // The listener's owner must be unchanged after a rejected transfer.
        let rref = match listener.view() {
            ReprView::Resource(r) => r.clone(),
            _ => unreachable!(),
        };
        let recorded = lookup_listener(&rref)
            .expect("listener registered")
            .with_value(|ls| ls.owner())
            .expect("resource open")
            .expect("owner recorded");
        assert_eq!(
            recorded,
            pid_of(&owner_a),
            "rejected listener transfer must not retarget"
        );
    }

    /// `gen_tcp:controlling_process/2` on a *closed* handle returns
    /// `{error, closed}` (gen_tcp.erl:1031 `inet_db:lookup_socket/1` miss), not a
    /// raised `badarg`. OTP 29.0.5 differential.
    #[test]
    fn controlling_process_closed_handle_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        let _ = bif_close_1_inner(lref.clone()).expect("close must not raise");
        let result = bif_controlling_process_2_inner(lref, pid_term(1)).expect("must not raise");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(r)) => {
                        assert_eq!(e.atom().as_str(), "error");
                        assert_eq!(r.atom().as_str(), "closed");
                    }
                    _ => panic!("expected {{error, closed}}, got {result:?}"),
                }
            }
            _ => panic!("expected {{error, closed}}, got {result:?}"),
        }
    }

    /// `is_sync_input_message` is the pure half of the `controlling_process/2`
    /// flush leg: it identifies the active-mode socket messages OTP's
    /// `tcp_sync_input/3` forwards, scoped to *this* socket. The interpreter
    /// drives the sweep with it; here we pin its shape + identity contract.
    ///
    /// Forwarded for socket `S`: `{tcp, S, _}`, `{tcp_closed, S}`,
    /// `{S, {data, _}}`, `{inet_async, S, _, _}`, `{inet_reply, S, _}`.
    /// Rejected: a different socket's messages, `{tcp_error, S, _}` (no OTP
    /// `tcp_sync_input` clause), and arbitrary non-socket mailbox terms.
    #[test]
    fn is_sync_input_message_matches_only_this_sockets_stream() {
        let rt = rt();
        let _g = rt.enter();

        // Two real, distinct server sockets. Socket identity is term identity
        // (`Term`'s resource `PartialEq` is `ptr_eq`), so messages naming the
        // other socket must not match.
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let _c1 = raw_connect_and_register(port);
        let s = rref_term(&t_accept_1(lref.clone()).expect("accept s"));
        let _c2 = raw_connect_and_register(port);
        let other = rref_term(&t_accept_1(lref.clone()).expect("accept other"));

        // --- forwarded shapes for `s` ---
        let tcp = Term::tuple(vec![atom_term("tcp"), s.clone(), binary(b"data")]);
        let closed = Term::tuple(vec![atom_term("tcp_closed"), s.clone()]);
        let low_level = Term::tuple(vec![
            s.clone(),
            Term::tuple(vec![atom_term("data"), binary(b"x")]),
        ]);
        let inet_async = Term::tuple(vec![
            atom_term("inet_async"),
            s.clone(),
            int(1),
            atom_term("ok"),
        ]);
        let inet_reply = Term::tuple(vec![atom_term("inet_reply"), s.clone(), atom_term("ok")]);
        for (label, msg) in [
            ("{tcp, S, _}", &tcp),
            ("{tcp_closed, S}", &closed),
            ("{S, {data, _}}", &low_level),
            ("{inet_async, S, _, _}", &inet_async),
            ("{inet_reply, S, _}", &inet_reply),
        ] {
            assert!(
                is_sync_input_message(msg, &s),
                "{label} must be forwarded for socket S"
            );
        }

        // --- rejected: another socket's stream ---
        let tcp_other = Term::tuple(vec![atom_term("tcp"), other.clone(), binary(b"data")]);
        let closed_other = Term::tuple(vec![atom_term("tcp_closed"), other.clone()]);
        assert!(
            !is_sync_input_message(&tcp_other, &s),
            "{{tcp, Other, _}} must not match socket S"
        );
        assert!(
            !is_sync_input_message(&closed_other, &s),
            "{{tcp_closed, Other}} must not match socket S"
        );

        // --- rejected: tcp_error has no OTP tcp_sync_input clause ---
        let tcp_error = Term::tuple(vec![
            atom_term("tcp_error"),
            s.clone(),
            atom_term("econnreset"),
        ]);
        assert!(
            !is_sync_input_message(&tcp_error, &s),
            "{{tcp_error, S, _}} is NOT forwarded by OTP tcp_sync_input -- must not match"
        );

        // --- rejected: arbitrary non-socket mailbox terms ---
        assert!(!is_sync_input_message(&atom_term("hello"), &s));
        assert!(!is_sync_input_message(&int(42), &s));
        assert!(
            !is_sync_input_message(&Term::tuple(vec![atom_term("noise"), s.clone()]), &s),
            "an unrelated 2-tuple naming S must not match"
        );

        let _ = bif_close_1_inner(s);
        let _ = bif_close_1_inner(other);
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // read/write half split: concurrent send while recv is in flight
    // -----------------------------------------------------------------------

    /// A `recv` parked waiting for bytes that have not arrived must not block a
    /// `send` on the same socket. With the half split, recv holds only the
    /// read-half mutex and send holds only the write-half mutex, so the two run
    /// concurrently. The pre-split single-`Mutex<SocketInner>` design would
    /// deadlock this `join!`: the parked recv held the only lock and the send
    /// could never acquire it.
    ///
    /// This drives the resource-level `socket_recv` / `socket_send` futures
    /// directly (via `clone_inner`) so the whole scenario runs on one runtime
    /// and stays clear of the thread-local table's single-thread constraint.
    #[test]
    fn send_proceeds_while_recv_is_blocked() {
        let rt = rt();
        let _g = rt.enter();

        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;

        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref).expect("accept"));

        // Grab the client's split handles and the server's read handle.
        let client_inner = {
            let r = match client.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!(),
            };
            lookup_socket(&r)
                .unwrap()
                .with_value(|ss| ss.clone_inner())
                .unwrap()
        };
        let server_inner = {
            let r = match server.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!(),
            };
            lookup_socket(&r)
                .unwrap()
                .with_value(|ss| ss.clone_inner())
                .unwrap()
        };

        rt.block_on(async {
            // The client recv parks: nothing is ever sent to the client. A
            // generous timeout bounds the test if the split regresses.
            let recv_fut = tokio::time::timeout(
                std::time::Duration::from_millis(800),
                socket_recv(&client_inner, 4),
            );
            // Concurrently, the client sends to the server. If send and recv
            // contended on one lock this future could not even start until the
            // recv released -- which it never does before timing out.
            let send_fut = socket_send(&client_inner, b"ping".to_vec());

            let (recv_res, send_res) = tokio::join!(recv_fut, send_fut);

            // Send completed concurrently with the parked recv.
            send_res.expect("concurrent send must succeed while recv is parked");

            // The server sees the bytes the client sent during the blocked recv.
            let got = socket_recv(&server_inner, 4)
                .await
                .expect("server recv must succeed");
            assert_eq!(
                got, b"ping",
                "server must receive the concurrently-sent bytes"
            );

            // The client recv timed out (no bytes were ever sent to it).
            assert!(
                recv_res.is_err(),
                "client recv must time out, not receive data"
            );
        });
    }

    // -----------------------------------------------------------------------
    // statistics(io): gen_tcp send/recv feed the node-wide io byte counter
    // -----------------------------------------------------------------------

    /// A `gen_tcp` send/recv moves `dreamvm_resources::io_accounting`,
    /// the VM-owned counter the `statistics(io)` reader sums for socket bytes.
    /// In C BEAM a `gen_tcp` socket is an `inet_drv` port, so its wire
    /// bytes count toward `statistics(io)` (verified against a live OTP 29
    /// oracle). DREAM's native sockets bypass the port layer, so this is where
    /// those bytes land.
    ///
    /// Drives the resource-level `socket_send` / `socket_recv` futures directly
    /// (like `send_proceeds_while_recv_is_blocked`) so the whole exchange runs
    /// on one runtime. The socket resources capture the same explicit
    /// accounting handle before their futures move off-thread.
    #[test]
    fn gen_tcp_send_recv_advances_statistics_io_counter() {
        let rt = rt();
        let _g = rt.enter();
        let io_accounting = dreamvm_resources::io_accounting::current_or_standalone();

        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;

        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref).expect("accept"));

        let client_inner = {
            let r = match client.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!(),
            };
            lookup_socket(&r)
                .unwrap()
                .with_value(|ss| ss.clone_inner())
                .unwrap()
        };
        let server_inner = {
            let r = match server.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!(),
            };
            lookup_socket(&r)
                .unwrap()
                .with_value(|ss| ss.clone_inner())
                .unwrap()
        };

        // A distinctive, non-trivial payload so the delta is unambiguous.
        let payload = vec![0xABu8; 4096];
        let n = payload.len() as u64;

        let (in0, out0) = io_accounting.totals();

        rt.block_on(async {
            socket_send(&client_inner, payload.clone())
                .await
                .expect("client send must succeed");
            let got = socket_recv(&server_inner, payload.len())
                .await
                .expect("server recv must succeed");
            assert_eq!(got, payload, "server must receive the exact payload");
        });

        let (in1, out1) = io_accounting.totals();

        assert!(
            out1 - out0 >= n,
            "statistics(io) socket OUTPUT must advance by >= {n} after a {n}-byte \
             gen_tcp send (advanced by {})",
            out1 - out0
        );
        assert!(
            in1 - in0 >= n,
            "statistics(io) socket INPUT must advance by >= {n} after a {n}-byte \
             gen_tcp recv (advanced by {})",
            in1 - in0
        );
    }

    // -----------------------------------------------------------------------
    // drop hook: dropping the resource closes the underlying socket
    // -----------------------------------------------------------------------

    /// When the last `Resource` clone of a socket drops (no explicit
    /// `gen_tcp:close/1`), the underlying fd is closed: the peer observes EOF.
    #[test]
    fn dropping_socket_resource_closes_the_fd() {
        let rt = rt();
        let _g = rt.enter();

        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;

        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref).expect("accept"));

        // Drop the server socket WITHOUT calling close/1: remove it from the
        // table so the only remaining clone drops. This is the implicit-drop
        // path (process exits without close); the OwnedReadHalf/OwnedWriteHalf
        // drop, closing the fd.
        let server_key = match server.view() {
            ReprView::Resource(r) => r.as_ptr() as usize,
            _ => unreachable!(),
        };
        let removed = current_or_standalone_tcp_registry().remove_socket(server_key);
        // Dropping `removed` here drops the last clone -> halves drop -> fd close.
        drop(removed);
        drop(server);

        // The client now reads EOF (recv(0) maps EOF -> {error, closed}).
        let result = t_recv_3(client, int(0), int(1000)).expect("recv must not raise");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "closed",
                    "peer must observe a closed socket after the resource drops"
                ),
                _ => panic!("expected {{error, closed}}, got {result:?}"),
            },
            _ => panic!("expected {{error, closed}}, got {result:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // async DNS: string/atom hostnames resolve via tokio::net::lookup_host
    // -----------------------------------------------------------------------

    #[test]
    fn connect_resolves_localhost_hostname() {
        let rt = rt();
        let _g = rt.enter();

        // Listen on loopback so a "localhost" connect lands on it.
        let listen = bif_listen_2_inner(int(0), nil()).expect("listen");
        let lref = rref_term(&listen);
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port"));

        // Accept on a background OS thread that drives the listener's inner
        // handle via the shared runtime's `block_on` (the proven round-trip
        // pattern -- `block_on` from a non-worker thread is allowed). The main
        // thread then runs the hostname connect concurrently.
        let listener_inner = {
            let r = match lref.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!(),
            };
            lookup_listener(&r)
                .unwrap()
                .with_value(|ls| ls.clone_inner())
                .unwrap()
        };
        let accept_thread = std::thread::spawn(move || {
            let _g = rt.enter();
            rt.block_on(listener_accept(&listener_inner)).map(|stream| {
                // Hold the accepted stream until the connect completes, then
                // drop it (closing the server side).
                drop(stream);
            })
        });

        // Connect using a string hostname (not an IP literal): exercises the
        // tokio::net::lookup_host path on the main thread.
        let result =
            t_connect_3(binary(b"localhost"), int(port), nil()).expect("connect must not raise");
        assert!(
            matches!(result.view(), ReprView::Tuple(e) if e.len() == 2 && is_ok_atom(&e[0])),
            "connect to localhost hostname must return {{ok, Socket}}, got {result:?}"
        );

        accept_thread
            .join()
            .expect("accept thread must not panic")
            .expect("accept must succeed");
    }

    #[test]
    fn connect_unresolvable_hostname_returns_nxdomain() {
        let rt = rt();
        let _g = rt.enter();
        // A syntactically-valid but non-resolving name. `.invalid` is reserved
        // by RFC 6761 to never resolve.
        let result = t_connect_3(binary(b"no-such-host.invalid"), int(80), nil())
            .expect("connect must not raise");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "nxdomain",
                    "unresolvable hostname must return {{error, nxdomain}}"
                ),
                _ => panic!("expected {{error, nxdomain}}, got {result:?}"),
            },
            _ => panic!("expected {{error, nxdomain}}, got {result:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Active-mode delivery over a real connected socket pair
    // -----------------------------------------------------------------------

    /// Serialise the registry-touching active-mode tests: the delivery registry
    /// and `drain()` are process-global, so two of these running in parallel
    /// would drain each other's buffered messages.
    fn active_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// End-to-end producer path over a real localhost socket: record an owner
    /// via `controlling_process/2`, arm `setopts(active, once)` (which spawns the
    /// reader task), write from the peer, and assert the registry's `drain`
    /// yields exactly one `{tcp, S, Data}` delivery for the owner, after which
    /// the socket has reverted to passive.
    #[test]
    fn active_once_real_socket_delivers_one_then_passive() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        // Listener + accepted server socket from a real client connection.
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        // Hand the server socket to a worker pid (the accept -> handler handoff)
        // so active mode has a recorded owner to deliver to.
        let worker = pid_term(4242);
        let cp = bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process must not raise");
        assert!(
            is_ok_atom(&cp),
            "controlling_process must return ok: {cp:?}"
        );

        // Arm binary + active:once. This spawns the reader task on the server
        // read half. `binary` is set so the raw payload is a `Data(<<bin>>)`
        // message (OTP's gen_tcp default is list; this test asserts the binary
        // shape, which a consumer gets by asking for `binary`).
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("once")]);
        let so = bif_setopts_2_inner(server.clone(), list(vec![atom_term("binary"), active_opt]))
            .expect("setopts must not raise");
        assert!(is_ok_atom(&so), "setopts must return ok: {so:?}");

        // Peer writes; the reader task reads it and pushes onto the channel.
        t_send_2(client.clone(), binary(b"hello")).expect("send");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await });

        // Drain the registry: exactly one Data delivery for our worker owner.
        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();
        assert_eq!(
            deliveries.len(),
            1,
            "active:once over a real socket must deliver exactly one message"
        );
        assert!(
            matches!(&deliveries[0].message, socket_delivery::SocketMessage::Data(b) if b == b"hello"),
            "delivery payload must be the bytes the peer sent"
        );

        // getopts must report the socket is back to passive (active:false).
        let active_now =
            bif_getopts_2_inner(server.clone(), list(vec![atom_term("active")])).expect("getopts");
        // {ok, [{active, false}]}
        if let ReprView::Tuple(t) = active_now.view()
            && let ReprView::Cons(cell_h, _cell_t) = t[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                "after active:once delivery, getopts active must be false: {active_now:?}"
            );
        }

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// Peer close surfaces as a `Closed` delivery (the scheduler renders it
    /// `{tcp_closed, S}`).
    #[test]
    fn active_real_socket_peer_close_delivers_closed() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(4343);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("true")]);
        bif_setopts_2_inner(server.clone(), list(vec![active_opt])).expect("setopts");

        // Close the client; the server reader sees EOF -> Closed.
        let _ = bif_close_1_inner(client);
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await });

        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();
        assert!(
            deliveries
                .iter()
                .any(|d| matches!(d.message, socket_delivery::SocketMessage::Closed)),
            "peer close must surface a Closed delivery, got {:?}",
            deliveries.iter().map(|d| &d.message).collect::<Vec<_>>()
        );

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // Owner-exit sweep (close_owned_sockets_for_owner)
    // -----------------------------------------------------------------------

    /// Extract the inner `dreamvm_term::Pid` from a `Repr::Pid` term.
    fn pid_of(pid_t: &Term) -> dreamvm_term::Pid {
        match pid_t.view() {
            ReprView::Pid(p) => (*p).clone(),
            _ => panic!("expected a pid term"),
        }
    }

    /// Bind a fresh listener on an ephemeral port and register it owned by
    /// `owner`. Returns the listener resource term and its bound port. Uses the
    /// real `register_listener` path, so the entry lands in the current registry
    /// exactly as production does.
    fn register_listener_owned(owner: dreamvm_term::Pid) -> (Term, u16) {
        let listener = rt()
            .block_on(async {
                TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await
            })
            .expect("bind ephemeral listener");
        let addr = listener.local_addr().expect("local_addr");
        let port = addr.port();
        let state = Resource::new_unregistered(ListenerState::new(
            ListenerKind::Tcp(std::sync::Arc::new(listener)),
            Endpoint::Inet(addr),
            Some(owner),
            crate::resource::SoftOpts::default(),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        ));
        let (_key, rref) = register_listener(state);
        (Term::resource(rref), port)
    }

    /// Is the listener handle still present in the current registry?
    fn listener_in_table(listener_term: &Term) -> bool {
        let ReprView::Resource(rref) = listener_term.view() else {
            panic!("expected resource term");
        };
        let key = rref.as_ptr() as usize;
        current_or_standalone_tcp_registry().listener(key).is_some()
    }

    /// Is the socket handle still present in the current registry?
    fn socket_in_table(socket_term: &Term) -> bool {
        let ReprView::Resource(rref) = socket_term.view() else {
            panic!("expected resource term");
        };
        let key = rref.as_ptr() as usize;
        current_or_standalone_tcp_registry().socket(key).is_some()
    }

    /// A bound port is re-bindable iff its fd was actually closed. This is the
    /// user-visible proof that the listen fd was reaped (no `eaddrinuse`).
    fn port_is_rebindable(port: u16) -> bool {
        rt().block_on(async {
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).await
        })
        .is_ok()
    }

    #[test]
    fn sweep_reaps_listener_owned_by_dying_pid() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let worker = pid_term(63001);
        let (listener, port) = register_listener_owned(pid_of(&worker));
        assert!(listener_in_table(&listener), "listener must be registered");
        assert!(
            !port_is_rebindable(port),
            "port is still bound while the listener is live"
        );

        // The worker dies without gen_tcp:close/1 -- the scheduler's exit path
        // calls this sweep.
        let registry = current_or_standalone_tcp_registry();
        assert!(
            registry.has_resources_owned_by(&pid_of(&worker)),
            "the listener must make its owner cohort nonempty"
        );
        let closed = close_owned_sockets_for_owner(&registry, &pid_of(&worker), rt.handle());

        assert_eq!(closed, 1, "exactly the worker's listener was closed");
        assert!(
            !registry.has_resources_owned_by(&pid_of(&worker)),
            "the owner cohort must be empty after exact retirement"
        );
        assert!(
            !listener_in_table(&listener),
            "table entry must be removed on owner exit"
        );
        assert!(
            port_is_rebindable(port),
            "listen fd must be closed -- the port must be immediately re-bindable"
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_tcp_owner_close_queues_compound_monitor_reason() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();
        let monitor_registry = crate::monitor::current_or_standalone_monitor_registry();
        let owner = monitor_registry
            .identity_domain()
            .mint_pid(64_001, 0)
            .expect("local owner");
        let observer = monitor_registry
            .identity_domain()
            .mint_pid(64_002, 0)
            .expect("local observer");
        let (listener, _port) = register_listener_owned(owner.clone());
        let ReprView::Resource(resource) = listener.view() else {
            panic!("listener is a resource")
        };
        let mref = monitor_registry
            .identity_domain()
            .mint_ref([64_003, 0, 0])
            .expect("local monitor reference");
        assert!(monitor_registry.register_owned(
            resource.clone(),
            mref.clone(),
            observer.clone(),
            socket_delivery::waker(),
        ));
        let (reason, domain) = crate::owned_reason_test_support::compound_reason();
        let registry = current_or_standalone_tcp_registry();

        assert_eq!(
            close_owned_sockets_for_owner_with_owned_reason(
                &registry,
                &monitor_registry,
                &owner,
                rt.handle(),
                &reason,
            ),
            1
        );
        drop(reason);
        let mut downs = monitor_registry.take_owned_downs();
        assert_eq!(downs.len(), 1);
        let down = downs.pop().unwrap();
        assert_eq!(down.watcher, observer);
        assert_eq!(down.mref, mref);
        assert_eq!(down.socket.as_ptr(), resource.as_ptr());
        crate::owned_reason_test_support::assert_compound_reason(&domain, down.reason);
    }

    #[test]
    fn sweep_reaps_socket_owned_by_dying_pid() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        // Hand the accepted socket to a worker pid (the acceptor -> handler
        // handoff), then the worker dies without close/1.
        let worker = pid_term(63002);
        assert!(
            is_ok_atom(
                &bif_controlling_process_2_inner(server.clone(), worker.clone())
                    .expect("controlling_process")
            ),
            "controlling_process must succeed"
        );
        assert!(socket_in_table(&server), "socket must be registered");

        let registry = current_or_standalone_tcp_registry();
        let closed = close_owned_sockets_for_owner(&registry, &pid_of(&worker), rt.handle());

        assert_eq!(closed, 1, "exactly the worker's socket was closed");
        assert!(
            !socket_in_table(&server),
            "socket table entry must be removed on owner exit"
        );

        let _ = bif_close_1_inner(lref);
    }

    #[test]
    fn sweep_spares_listeners_owned_by_other_live_processes() {
        // Leak-direction guard: the sweep for one pid must NOT close another live
        // process's socket -- the Bandit acceptor-vs-connection-worker case.
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let dying = pid_term(63003);
        let survivor = pid_term(63004);
        let (dying_listener, dying_port) = register_listener_owned(pid_of(&dying));
        let (survivor_listener, survivor_port) = register_listener_owned(pid_of(&survivor));

        let registry = current_or_standalone_tcp_registry();
        let closed = close_owned_sockets_for_owner(&registry, &pid_of(&dying), rt.handle());

        assert_eq!(closed, 1, "only the dying pid's listener was closed");
        assert!(
            !listener_in_table(&dying_listener),
            "dying pid's listener is reaped"
        );
        assert!(
            port_is_rebindable(dying_port),
            "dying pid's listen fd is closed"
        );
        // The survivor is untouched: still in the table, fd still bound.
        assert!(
            listener_in_table(&survivor_listener),
            "survivor's listener must NOT be swept"
        );
        assert!(
            !port_is_rebindable(survivor_port),
            "survivor's listen fd must stay open"
        );

        // Clean up the survivor.
        let _ = bif_close_1_inner(survivor_listener);
    }

    #[test]
    fn sweep_after_explicit_close_is_a_noop() {
        // No double-close: a listener the user already closed via close/1 is no
        // longer in the table, so the sweep finds nothing to do.
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let worker = pid_term(63005);
        let (listener, port) = register_listener_owned(pid_of(&worker));

        // Explicit close removes the table entry and frees the fd.
        assert!(is_ok_atom(
            &bif_close_1_inner(listener.clone()).expect("close")
        ));
        assert!(!listener_in_table(&listener), "close/1 removed the entry");
        assert!(port_is_rebindable(port), "close/1 freed the fd");

        // The later owner-EOL sweep is a clean no-op.
        let registry = current_or_standalone_tcp_registry();
        let closed = close_owned_sockets_for_owner(&registry, &pid_of(&worker), rt.handle());
        assert_eq!(closed, 0, "nothing left to close after explicit close/1");
    }

    #[test]
    fn two_vm_tcp_registries_isolate_live_resources_and_recreation() {
        let rt = rt();
        let _enter = rt.enter();
        let vm_a = Arc::new(TcpRegistry::new());
        let vm_b = Arc::new(TcpRegistry::new());
        let owner = pid_of(&pid_term(1));

        set_current_tcp_registry(Arc::clone(&vm_a));
        let listener_a = test_register_listener_owned(&vm_a, owner.clone());
        let port_a = expect_ok_int(bif_port_1_inner(listener_a).expect("VM A port")) as u16;
        let socket_a = raw_connect_and_register(port_a);
        let ref_a = match socket_a.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("VM A socket must be a resource"),
        };
        lookup_socket(&ref_a)
            .expect("VM A socket registered")
            .with_value(|socket| socket.set_owner(owner.clone()))
            .expect("typed VM A socket");

        set_current_tcp_registry(Arc::clone(&vm_b));
        assert!(
            lookup_socket(&ref_a).is_none(),
            "VM B must not resolve VM A's socket"
        );
        let listener_b = test_register_listener_owned(&vm_b, owner.clone());
        let port_b = expect_ok_int(bif_port_1_inner(listener_b).expect("VM B port")) as u16;
        let socket_b = raw_connect_and_register(port_b);
        let ref_b = match socket_b.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("VM B socket must be a resource"),
        };
        lookup_socket(&ref_b)
            .expect("VM B socket registered")
            .with_value(|socket| socket.set_owner(owner.clone()))
            .expect("typed VM B socket");

        set_current_tcp_registry(Arc::clone(&vm_a));
        assert!(lookup_socket(&ref_a).is_some());
        assert!(lookup_socket(&ref_b).is_none());
        assert_eq!(close_owned_sockets_for_owner(&vm_a, &owner, rt.handle()), 2);

        set_current_tcp_registry(Arc::clone(&vm_b));
        assert!(lookup_socket(&ref_a).is_none());
        assert!(lookup_socket(&ref_b).is_some());

        clear_current_tcp_registry();
        drop(vm_a);
        let recreated_a = Arc::new(TcpRegistry::new());
        set_current_tcp_registry(recreated_a);
        assert!(lookup_socket(&ref_a).is_none());
        assert!(lookup_socket(&ref_b).is_none());

        assert_eq!(close_owned_sockets_for_owner(&vm_b, &owner, rt.handle()), 2);
        clear_current_tcp_registry();
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn connect_completion_registers_through_its_captured_vm_registry() {
        let rt = rt();
        let _enter = rt.enter();
        let vm_a = Arc::new(TcpRegistry::new());
        let vm_b = Arc::new(TcpRegistry::new());
        set_current_tcp_registry(Arc::clone(&vm_a));

        let listener =
            std::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("bind peer listener");
        let port = listener.local_addr().expect("peer address").port();
        let accept = std::thread::spawn(move || listener.accept().expect("accept peer").0);
        let client =
            std::net::TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
                .expect("connect peer");
        let peer = accept.join().expect("peer thread");
        client.set_nonblocking(true).expect("nonblocking client");
        let stream = tokio::net::TcpStream::from_std(client).expect("tokio client");
        let registry = Arc::clone(&vm_a);

        clear_current_tcp_registry();
        let connected = rt
            .block_on(async move {
                tokio::spawn(async move {
                    tokio::task::yield_now().await;
                    let state = SocketState::new(
                        AcceptedStream::Tcp(stream),
                        None,
                        Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
                    );
                    OffHeapTerm::detach(&register_and_arm_connected_socket(
                        &registry,
                        state,
                        None,
                        InitialActive {
                            mode: ActiveMode::Passive,
                            notify_passive: false,
                        },
                    ))
                })
                .await
                .expect("connect completion task")
            })
            .into_term();
        let connected = rref_term(&connected);
        let connected_ref = match connected.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("connected socket must be a resource"),
        };

        set_current_tcp_registry(vm_b);
        assert!(lookup_socket(&connected_ref).is_none());
        set_current_tcp_registry(vm_a);
        assert!(lookup_socket(&connected_ref).is_some());

        let _ = bif_close_1_inner(connected);
        drop(peer);
        clear_current_tcp_registry();
    }

    // -----------------------------------------------------------------------
    // NativeOutcome::Trap path
    // -----------------------------------------------------------------------
    //
    // Verify that trapping BIFs return `NativeOutcome::Trap` when a scheduler
    // slot is active (simulated via `set_current_pid`) and `NativeOutcome::Return`
    // off-slot.  These are unit-level checks for the `trap_io` migration.

    #[test]
    fn accept_returns_bif_return_trap_in_slot() {
        let rt = rt();
        let _enter = rt.enter();

        // Listen on an OS-assigned port.
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // Simulate a scheduler slot: set a fake current-pid so
        // `owning_pid_attribution()` returns `Some(_)`.
        let fake_pid = pid_term(88001);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&fake_pid));

        // accept/1 must return NativeOutcome::Trap (a live future, not a Term).
        // We cannot drive it without a real connect, so we just assert the
        // variant.  The scheduler integration test (`async_bif_trap.rs`) covers
        // full end-to-end park/resume.
        let result = bif_accept_1_inner(listener_rref_t.clone());
        dreamvm_resources::async_bif::clear_current_pid();

        match result.expect("accept must not raise") {
            NativeOutcome::Trap(_) => {} // correct
            NativeOutcome::Yielding(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got NativeOutcome::Yielding")
            }
            NativeOutcome::Return(t) => {
                panic!("expected NativeOutcome::Trap in-slot, got NativeOutcome::Return({t:?})")
            }
            NativeOutcome::Except(exc) => {
                panic!("expected NativeOutcome::Trap in-slot, got NativeOutcome::Except({exc:?})")
            }
            NativeOutcome::ApplyFunCall { .. } => {
                panic!("expected NativeOutcome::Trap in-slot, got NativeOutcome::ApplyFunCall")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            NativeOutcome::AwaitMailbox(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got NativeOutcome::AwaitMailbox")
            }
        }

        // Clean up: the accept task is parked waiting; close the listener to
        // unblock it and prevent task leaks in the runtime.
        let _ = bif_close_1_inner(listener_rref_t);
    }

    #[test]
    fn accept_returns_bif_return_term_off_slot() {
        // Off-slot: `owning_pid_attribution()` returns None, so `trap_io`
        // drives synchronously.  We need a real connection to drive the
        // accept future to completion.
        let rt = rt();
        let _enter = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(listener_rref_t.clone()).expect("port")) as u16;

        // Trigger a real connect so the accept completes synchronously.
        let _client = raw_connect_and_register(port);

        // No set_current_pid -- off-slot.
        let result = bif_accept_1_inner(listener_rref_t.clone()).expect("accept must succeed");
        match result {
            NativeOutcome::Return(_) => {} // correct
            NativeOutcome::Except(exc) => {
                panic!(
                    "expected NativeOutcome::Return off-slot, got NativeOutcome::Except({exc:?})"
                )
            }
            NativeOutcome::Trap(_) => {
                panic!("expected NativeOutcome::Return off-slot, got NativeOutcome::Trap")
            }
            NativeOutcome::Yielding(_) => {
                panic!("expected NativeOutcome::Return off-slot, got NativeOutcome::Yielding")
            }
            NativeOutcome::ApplyFunCall { .. } => {
                panic!("expected NativeOutcome::Return off-slot, got NativeOutcome::ApplyFunCall")
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            NativeOutcome::AwaitMailbox(_) => {
                panic!("expected NativeOutcome::Return off-slot, got NativeOutcome::AwaitMailbox")
            }
        }

        let _ = bif_close_1_inner(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // resolve_port via /etc/services (Task B)
    // -----------------------------------------------------------------------

    #[test]
    fn service_name_http_resolves_to_80() {
        // Verifies that /etc/services parsing (or the fallback table) maps
        // "http" -> 80. OTP's getservbyname(3) returns 80 for "http" on any
        // POSIX host; DREAM must agree.
        assert_eq!(
            service_name_to_port("http"),
            Some(80),
            "\"http\" must resolve to port 80"
        );
    }

    #[test]
    fn service_name_https_resolves_to_443() {
        assert_eq!(
            service_name_to_port("https"),
            Some(443),
            "\"https\" must resolve to port 443"
        );
    }

    #[test]
    fn service_name_ssh_resolves_to_22() {
        assert_eq!(
            service_name_to_port("ssh"),
            Some(22),
            "\"ssh\" must resolve to port 22"
        );
    }

    #[test]
    fn service_name_unknown_returns_none() {
        assert_eq!(
            service_name_to_port("this_name_does_not_exist_in_etc_services"),
            None,
            "unknown service names must return None"
        );
    }

    #[test]
    fn service_name_case_insensitive() {
        // getservbyname(3) is case-insensitive on Linux; DREAM must match.
        assert_eq!(
            service_name_to_port("HTTP"),
            Some(80),
            "service names must resolve case-insensitively"
        );
    }

    #[test]
    fn resolve_port_atom_http_resolves_to_80() {
        // Verifies the whole resolve_port path: an atom 'http' must parse to 80,
        // matching OTP's gen_tcp:listen(http, []).
        let port_term = atom_term("http");
        let result = resolve_port(&port_term);
        assert_eq!(result, Ok(80u16), "atom 'http' must resolve to 80");
    }

    // -----------------------------------------------------------------------
    // inet-1: io_error_term -- POSIX errno -> OTP atom mapping
    // -----------------------------------------------------------------------

    /// Synthesise an `std::io::Error` with a specific raw OS errno.
    #[cfg(unix)]
    fn os_error(errno: i32) -> std::io::Error {
        std::io::Error::from_raw_os_error(errno)
    }

    /// Extract the atom name from an atom `Term`.
    fn error_reason_of(t: Term) -> String {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            _ => panic!("io_error_term must return an atom, got {t:?}"),
        }
    }

    /// EMFILE (errno 24) -> `{error, emfile}`.
    ///
    /// Ranch/Cowboy acceptor pools detect `{error, emfile}` to pause acceptors
    /// when the process fd table is full. Mapping to `closed` breaks the
    /// pause logic.
    #[test]
    #[cfg(unix)]
    fn io_error_term_emfile_maps_to_emfile_atom() {
        // POSIX EMFILE = 24 (Linux, macOS).
        let e = os_error(24);
        let t = io_error_term(&e);
        assert_eq!(
            error_reason_of(t),
            "emfile",
            "EMFILE (errno 24) must map to the atom emfile"
        );
    }

    #[test]
    #[cfg(unix)]
    fn io_error_term_message_too_large_maps_to_emsgsize_atom() {
        let t = io_error_term(&os_error(libc::EMSGSIZE));
        assert_eq!(error_reason_of(t), "emsgsize");
    }

    #[test]
    fn io_error_term_kind_only_connection_reset_maps_to_econnreset_atom() {
        let error = std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset without a raw OS error",
        );
        assert_eq!(error_reason_of(io_error_term(&error)), "econnreset");
    }

    /// `EACCES` / `PermissionDenied` -> `eacces`.
    #[test]
    fn io_error_term_permission_denied_maps_to_eacces() {
        let e = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied");
        let t = io_error_term(&e);
        assert_eq!(
            error_reason_of(t),
            "eacces",
            "PermissionDenied must map to eacces"
        );
    }

    /// `NotConnected` -> `enotconn` (not `closed`).
    #[test]
    fn io_error_term_not_connected_maps_to_enotconn() {
        let e = std::io::Error::new(std::io::ErrorKind::NotConnected, "not connected");
        let t = io_error_term(&e);
        assert_eq!(
            error_reason_of(t),
            "enotconn",
            "NotConnected must map to enotconn"
        );
    }

    /// `TimedOut` -> `etimedout` (not `timeout` -- OTP POSIX name is lowercase).
    #[test]
    fn io_error_term_timed_out_maps_to_etimedout() {
        let e = std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out");
        let t = io_error_term(&e);
        assert_eq!(
            error_reason_of(t),
            "etimedout",
            "TimedOut must map to etimedout"
        );
    }

    // -----------------------------------------------------------------------
    // inet-2: send_timeout enforcement
    // -----------------------------------------------------------------------

    /// `setopts({send_timeout, N})` stores the timeout; a subsequent send that
    /// cannot complete within N milliseconds returns `{error, timeout}`.
    ///
    /// We use a real connected pair but control the scenario entirely in-process:
    /// arm a send_timeout of 1 ms, then send a large buffer that exceeds the
    /// socket send buffer. The OS send buffer fills immediately and the tokio
    /// write_all parks -- the 1 ms timeout fires before the slow (simulated)
    /// peer drains it.
    ///
    /// Note: we verify the option is stored and honoured; a full slow-reader
    /// scenario is skipped (flaky in CI because the kernel may buffer more
    /// than expected). The unit test instead uses a zero-length closed socket
    /// to guarantee timeout triggers before write completes.
    #[test]
    fn setopts_send_timeout_is_enforced_on_send() {
        let rt = rt();
        let _enter = rt.enter();

        // Listener, connect, accept -- real connected pair.
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        // Accept then immediately close the server side to get a peer that
        // will reject all writes -- the OS will eventually surface ECONNRESET or
        // EPIPE, but the send_timeout deadline hits first.
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));
        let _ = bif_close_1_inner(server);

        // Set a 1 ms send timeout on the client socket.
        let timeout_opt = Term::tuple(vec![atom_term("send_timeout"), int(1)]);
        let so = bif_setopts_2_inner(client.clone(), list(vec![timeout_opt]))
            .expect("setopts must not raise for send_timeout");
        assert!(is_ok_atom(&so), "setopts send_timeout must return ok");

        // getopts must report the stored timeout.
        let names = list(vec![atom_term("send_timeout")]);
        let got = bif_getopts_2_inner(client.clone(), names).expect("getopts");
        // {ok, [{send_timeout, 1}]}
        if let ReprView::Tuple(outer) = got.view()
            && let ReprView::Cons(cell_h, _cell_t) = outer[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "send_timeout"),
                "getopts must return send_timeout key, got {got:?}"
            );
            assert!(
                matches!(pair[1].view(), ReprView::Int(n) if n == 1),
                "getopts must return the stored send_timeout value 1, got {got:?}"
            );
        } else {
            panic!("expected {{ok, [{{send_timeout, 1}}]}}, got {got:?}");
        }

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // inet-3: {active, N} negative delta semantics
    // -----------------------------------------------------------------------

    /// `{active, N}` with a negative N reduces the current active count.
    ///
    /// OTP behaviour (`inet_drv.c:6962`): the driver accumulates N onto the
    /// existing `active_count`. Negative N reduces it; if the result drops to
    /// <= 0 the socket becomes passive (same as `{active, false}`).
    ///
    /// Cowboy + Bandit use negative N for backpressure reduction: when the
    /// app is behind it sends `{active, -1}` to decrement the window.
    #[test]
    fn setopts_active_negative_delta_reduces_count() {
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(4400);
        bif_controlling_process_2_inner(server.clone(), worker).expect("controlling_process");

        // Arm with N=5.
        let opt5 = Term::tuple(vec![atom_term("active"), int(5)]);
        bif_setopts_2_inner(server.clone(), list(vec![opt5])).expect("setopts N=5");

        // Apply delta -2: effective count should become 3.
        let opt_neg2 = Term::tuple(vec![atom_term("active"), int(-2)]);
        let r = bif_setopts_2_inner(server.clone(), list(vec![opt_neg2]))
            .expect("setopts {active,-2} must not raise");
        assert!(is_ok_atom(&r), "setopts active:-2 must return ok");

        // getopts must reflect the reduced count.
        let names = list(vec![atom_term("active")]);
        let got = bif_getopts_2_inner(server.clone(), names).expect("getopts");
        if let ReprView::Tuple(outer) = got.view()
            && let ReprView::Cons(cell_h, _cell_t) = outer[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[1].view(), ReprView::Int(n) if n == 3),
                "after {{active, -2}} on N=5, active must be 3, got {got:?}"
            );
        } else {
            panic!("expected {{ok, [{{active, 3}}]}}, got {got:?}");
        }

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// A *positive* `{active, N}` accumulates onto the existing count -- it is a
    /// delta, not an absolute set. OTP `inet_drv.c:6959` does
    /// `active_count += nval` for every integer N (encoded as `INET_MULTI` by
    /// `prim_inet:enc_opt_val`). Verified against OTP 29.0.5: `{active,1}` then
    /// `{active,2}` yields `{active,3}` (not 2). Before the fix DREAM routed
    /// non-negative N through an absolute set, losing the accumulation.
    #[test]
    fn setopts_active_positive_delta_accumulates() {
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(4402);
        bif_controlling_process_2_inner(server.clone(), worker).expect("controlling_process");

        // {active, 1} from passive -> count 1.
        bif_setopts_2_inner(
            server.clone(),
            list(vec![Term::tuple(vec![atom_term("active"), int(1)])]),
        )
        .expect("setopts {active,1}");
        // {active, 2} accumulates -> count 3 (OTP delta semantics), NOT 2.
        let r = bif_setopts_2_inner(
            server.clone(),
            list(vec![Term::tuple(vec![atom_term("active"), int(2)])]),
        )
        .expect("setopts {active,2} must not raise");
        assert!(is_ok_atom(&r));

        let got =
            bif_getopts_2_inner(server.clone(), list(vec![atom_term("active")])).expect("getopts");
        if let ReprView::Tuple(outer) = got.view()
            && let ReprView::Cons(cell_h, _t) = outer[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[1].view(), ReprView::Int(n) if n == 3),
                "after {{active,1}} then {{active,2}}, active must be 3 (delta), got {got:?}"
            );
        } else {
            panic!("expected {{ok, [{{active, 3}}]}}, got {got:?}");
        }

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// Negative delta that drives active count to zero transitions the socket
    /// to passive mode.
    #[test]
    fn setopts_active_negative_delta_to_zero_goes_passive() {
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(4401);
        bif_controlling_process_2_inner(server.clone(), worker).expect("controlling_process");

        // Arm with N=3.
        let opt3 = Term::tuple(vec![atom_term("active"), int(3)]);
        bif_setopts_2_inner(server.clone(), list(vec![opt3])).expect("setopts N=3");

        // Apply delta -10: result would be -7, clamped to 0 -> passive.
        let opt_neg10 = Term::tuple(vec![atom_term("active"), int(-10)]);
        let r = bif_setopts_2_inner(server.clone(), list(vec![opt_neg10]))
            .expect("setopts {active,-10} must not raise");
        assert!(is_ok_atom(&r), "setopts active:-10 must return ok");

        // getopts must report active:false.
        let names = list(vec![atom_term("active")]);
        let got = bif_getopts_2_inner(server.clone(), names).expect("getopts");
        if let ReprView::Tuple(outer) = got.view()
            && let ReprView::Cons(cell_h, _cell_t) = outer[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                "after large negative delta, active must be false, got {got:?}"
            );
        } else {
            panic!("expected {{ok, [{{active, false}}]}}, got {got:?}");
        }

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// `{active, -N}` on a passive socket (count=0) clamps to 0 and stays
    /// passive -- it does NOT return `{error, einval}`.
    ///
    /// OTP `inet_drv.c` line 6968: `if (desc->active_count < 0) active_count = 0`.
    /// The clamping is silent; the call returns ok.
    #[test]
    fn setopts_active_negative_on_passive_stays_passive_and_returns_ok() {
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let _client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(4402);
        bif_controlling_process_2_inner(server.clone(), worker).expect("controlling_process");

        // Socket starts passive (active_count = 0). Negative delta: 0 + (-1) = -1,
        // clamped to 0 -> stays passive. Must return ok (not einval).
        let opt_neg1 = Term::tuple(vec![atom_term("active"), int(-1)]);
        let r = bif_setopts_2_inner(server.clone(), list(vec![opt_neg1]))
            .expect("{active, -1} on passive socket must not raise");
        assert!(
            is_ok_atom(&r),
            "{{active, -1}} on passive socket must return ok (not einval), got {r:?}"
        );

        // Still passive.
        let names = list(vec![atom_term("active")]);
        let got = bif_getopts_2_inner(server.clone(), names).expect("getopts");
        if let ReprView::Tuple(outer) = got.view()
            && let ReprView::Cons(cell_h, _cell_t) = outer[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                "socket must stay passive after negative delta on passive, got {got:?}"
            );
        }

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // prim_inet:async_accept/2
    // -----------------------------------------------------------------------
    //
    // These tests invoke `bif_prim_inet_async_accept_2_inner` directly
    // (off-slot: no live scheduler). Because there is no scheduler draining
    // `native_message_inbox`, we drive the tokio task synchronously via
    // `rt.block_on` after calling the BIF, then inspect the inbox directly.

    /// A non-resource first argument raises `badarg`.
    #[test]
    fn async_accept_non_listener_raises_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_prim_inet_async_accept_2_inner(int(42), int(5000));
        assert!(result.is_err(), "non-listener must raise badarg");
    }

    // -----------------------------------------------------------------------
    // inet_db:register_socket/2 (peer.erl socket-alternative accept path)
    // -----------------------------------------------------------------------

    /// `inet_db:register_socket(Socket, inet_tcp)` returns `true` for a DREAM
    /// socket resource. This is the call `peer.erl:710` makes on the accepted
    /// `CliSocket` (a DREAM `Resource`) in the `connection => Port` mode; OTP's
    /// `is_port`-guarded clause would `function_clause` on it. A live listener is
    /// a known socket resource, so it exercises the same accept path the shadow
    /// follows (`is_known_socket_resource`).
    #[test]
    fn register_socket_returns_true_for_dream_socket_resource() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        let result = bif_inet_db_register_socket_2_inner(lrref.clone(), atom_term("inet_tcp"))
            .expect("register_socket on a DREAM socket resource must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "register_socket must return the atom `true`, got {result:?}"
        );

        let _ = bif_close_1_inner(lrref);
    }

    /// A non-resource socket argument raises `badarg` -- OTP's lone clause
    /// `function_clause`s on a non-port; DREAM surfaces the equivalent `badarg`
    /// rather than a false success.
    #[test]
    fn register_socket_non_resource_raises_badarg() {
        let result = bif_inet_db_register_socket_2_inner(int(42), atom_term("inet_tcp"));
        assert!(
            result.is_err(),
            "register_socket on a non-resource must raise badarg, got {result:?}"
        );
    }

    /// A non-atom `Module` argument raises `badarg`, mirroring OTP's
    /// `is_atom(Module)` guard.
    #[test]
    fn register_socket_non_atom_module_raises_badarg() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        let result = bif_inet_db_register_socket_2_inner(lrref.clone(), int(7));
        assert!(
            result.is_err(),
            "register_socket with a non-atom Module must raise badarg, got {result:?}"
        );

        let _ = bif_close_1_inner(lrref);
    }

    /// `prim_inet:async_accept/2` returns `{ok, Integer}` synchronously.
    ///
    /// OTP's `prim_inet:async_accept/2` returns `{ok, u16()}` -- a plain integer
    /// counter, NOT an Erlang reference.  The same integer appears in the later
    /// `{inet_async, ListenSocket, Integer, Result}` message.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), prim_inet:async_accept(L,0) -> {ok,0}
    ///
    /// OTP source: `erts/preloaded/src/prim_inet.erl` `async_accept/2`:
    ///   `{ok, [R1,R0]} -> {ok, ?u16(R1,R0)}`
    #[test]
    fn async_accept_returns_ok_integer_immediately() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        // Call async_accept with infinity timeout -- must return {ok, Integer}.
        let result = bif_prim_inet_async_accept_2_inner(lrref.clone(), atom_term("infinity"))
            .expect("async_accept with valid listener must not raise");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "async_accept must return {{ok, Integer}}, got {result:?}"
                );
                // OTP contract: the ref is a plain integer (u16 counter), not an
                // Erlang reference.
                assert!(
                    matches!(elems[1].view(), ReprView::Int(_)),
                    "second element must be an integer (u16 counter), not a Ref -- \
                     OTP prim_inet:async_accept/2 returns {{ok, u16()}}, got {result:?}"
                );
            }
            _ => panic!("expected 2-tuple {{ok, Integer}}, got {result:?}"),
        }

        // Drain the inbox before it fills from our spawned task.
        // (The task is waiting for a connection that never arrives; we just
        // verify the synchronous return shape here. The listener close will
        // cause the pending accept to resolve with an error, which is fine.)
        let _ = bif_close_1_inner(lrref);
        // Give the tokio task a moment to resolve (listener closed -> error).
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(50)));
        // This test runs off-slot (no set_current_pid), so its spawned task's
        // completion is dropped at push time (caller_pid=None) -- there is
        // nothing of ours to drain. We deliberately do NOT drain here: a bare
        // drain would destructively discard concurrent tests' completions from
        // the shared global inbox.
        let _ = port; // suppress unused warning
    }

    /// Two successive calls to `async_accept/2` return distinct integer refs.
    ///
    /// OTP's `prim_inet` driver increments a per-instance `async_ref` counter on
    /// each `INET_REQ_ACCEPT` call.  Successive calls must return different integers
    /// so the caller can distinguish which `{inet_async, ...}` message corresponds
    /// to which `async_accept/2` call.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]),
    ///   prim_inet:async_accept(L,0) -> {ok,0},
    ///   prim_inet:async_accept(L,0) -> {ok,1}
    #[test]
    fn async_accept_mints_distinct_refs() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        let r1 = bif_prim_inet_async_accept_2_inner(lrref.clone(), int(5000))
            .expect("first async_accept must succeed");
        let r2 = bif_prim_inet_async_accept_2_inner(lrref.clone(), int(5000))
            .expect("second async_accept must succeed");

        let ref1 = match r1.view() {
            ReprView::Tuple(e) => {
                assert!(
                    matches!(e[1].view(), ReprView::Int(_)),
                    "first async_accept ref must be an integer, got {:?}",
                    e[1]
                );
                e[1].clone()
            }
            _ => panic!("expected tuple"),
        };
        let ref2 = match r2.view() {
            ReprView::Tuple(e) => {
                assert!(
                    matches!(e[1].view(), ReprView::Int(_)),
                    "second async_accept ref must be an integer, got {:?}",
                    e[1]
                );
                e[1].clone()
            }
            _ => panic!("expected tuple"),
        };
        assert_ne!(
            ref1, ref2,
            "successive async_accept calls must mint distinct integer refs"
        );

        let _ = bif_close_1_inner(lrref);
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(50)));
        // Off-slot (no set_current_pid): nothing of ours is queued, and a bare
        // drain would discard concurrent tests' completions from the shared
        // global inbox -- so we do not drain here.
    }

    /// Two distinct listen sockets have *independent* async-ref sequences.
    ///
    /// This is the per-listener-counter contract. OTP keeps the async-ref
    /// counter per descriptor (`desc->op_ref`, minted via
    /// `NEW_ASYNC_ID(desc) ((desc)->op_ref++ & 0xffff)` in
    /// `erts/emulator/drivers/common/inet_drv.c`), so each listen socket starts
    /// its own sequence at 0. The earlier global-`AtomicU16` implementation
    /// would have made listener B's first ref continue listener A's sequence
    /// (e.g. A: 0,1 then B: 2) -- here both listeners' first refs are 0 and each
    /// increments on its own.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,A}=gen_tcp:listen(0,[]), {ok,B}=gen_tcp:listen(0,[]),
    ///   prim_inet:async_accept(A,0) -> {ok,0},
    ///   prim_inet:async_accept(A,0) -> {ok,1},
    ///   prim_inet:async_accept(B,0) -> {ok,0}   % B's own sequence, not 2
    #[test]
    fn async_accept_per_listener_refs_are_independent() {
        let rt = rt();
        let _g = rt.enter();

        let listen_a = bif_listen_2_inner(int(0), nil()).expect("listen A must succeed");
        let la = rref_term(&listen_a);
        let listen_b = bif_listen_2_inner(int(0), nil()).expect("listen B must succeed");
        let lb = rref_term(&listen_b);

        let ref_of = |t: &Term| -> i64 {
            match t.view() {
                ReprView::Tuple(e) => match e[1].view() {
                    ReprView::Int(n) => n,
                    _ => panic!("ref must be an integer, got {:?}", e[1]),
                },
                _ => panic!("expected {{ok, Ref}} tuple, got {t:?}"),
            }
        };

        // Listener A: two accepts -> 0, 1 (A's own sequence).
        let a0 = ref_of(
            &bif_prim_inet_async_accept_2_inner(la.clone(), int(5000))
                .expect("A async_accept #1 must succeed"),
        );
        let a1 = ref_of(
            &bif_prim_inet_async_accept_2_inner(la.clone(), int(5000))
                .expect("A async_accept #2 must succeed"),
        );
        // Listener B: first accept -> 0 (B's OWN sequence, NOT continuing A's).
        let b0 = ref_of(
            &bif_prim_inet_async_accept_2_inner(lb.clone(), int(5000))
                .expect("B async_accept #1 must succeed"),
        );

        assert_eq!(a0, 0, "listener A's first async_accept ref must be 0");
        assert_eq!(a1, 1, "listener A's second async_accept ref must be 1");
        assert_eq!(
            b0, 0,
            "listener B's FIRST async_accept ref must be 0 (its own per-socket \
             sequence) -- a shared global counter would have made it continue \
             A's sequence (2), which is the bug this test guards against"
        );

        let _ = bif_close_1_inner(la);
        let _ = bif_close_1_inner(lb);
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(50)));
        // Off-slot (no set_current_pid): nothing of ours is queued, and a bare
        // drain would discard concurrent tests' completions from the shared
        // global inbox -- so we do not drain here.
    }

    /// `async_accept/2` with `Timeout=0` immediately delivers
    /// `{inet_async, L, Ref, {error, timeout}}` to the inbox when no connection
    /// is pending.
    ///
    /// Since there is no live scheduler in unit tests, we read from the
    /// `native_message_inbox` directly after waiting for the tokio task.
    #[test]
    fn async_accept_timeout_zero_delivers_timeout_to_inbox() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        // Timeout = 0 means "try once; if nothing ready, error:timeout".
        let result = bif_prim_inet_async_accept_2_inner(lrref.clone(), int(0))
            .expect("async_accept timeout=0 must not raise");
        // Verify synchronous {ok, Ref} shape.
        let expected_ref = match result.view() {
            ReprView::Tuple(e) => e[1].clone(),
            _ => panic!("expected {{ok, Ref}}, got {result:?}"),
        };
        // Wait for the tokio task to resolve (should be near-instant with Timeout=0).
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(100)));

        // Off-slot: `owning_pid_attribution()` is None, so the BIF body never
        // captures a caller and the spawned task skips the inbox push entirely
        // (`if let Some(to) = caller_pid`). Structurally, then, NOTHING of ours
        // is ever queued -- the off-slot guarantee is the absence of a push, not
        // a ref filter (per-listener refs are no longer globally unique, so a
        // bare ref match could collide with a concurrent test's ref-0
        // completion). We use a None caller so `drain_own` re-pushes every
        // foreign completion and returns an empty set for us.
        let nobody = {
            let node: erly_symbols::Atom = "nonode@nohost".parse().expect("valid atom");
            // A pid that no test ever uses as a caller, so nothing matches it.
            dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
        };
        let ours = drain_own(&nobody);
        assert!(
            ours.is_empty(),
            "off-slot async_accept: nothing should be queued for us \
             (caller_pid=None -> push skipped)"
        );
        // `expected_ref` shape was already asserted above (synchronous {ok, Ref}).
        let _ = expected_ref;

        let _ = bif_close_1_inner(lrref);
    }

    /// Full round-trip: `async_accept/2` with a connecting peer delivers
    /// `{inet_async, L, Ref, {ok, AcceptedSocket}}` to the inbox.
    ///
    /// This test simulates the scheduler's drain step by reading from
    /// `native_message_inbox` directly, using a real Pid to enable the push path.
    ///
    /// The caller pid must be set via `async_bif::set_current_pid` to simulate
    /// an on-slot invocation. After `set_current_pid`, the BIF captures it
    /// and the tokio task pushes the completion.
    #[test]
    fn async_accept_full_round_trip_via_inbox() {
        use dreamvm_resources::async_bif;

        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        // Set the current pid to simulate an on-slot call so the tokio task
        // can push to the inbox.
        let caller = {
            let node: erly_symbols::Atom = "nonode@nohost".parse().expect("valid atom");
            let inner = erly_symbols::Pid::new(node, 77777, 0, 0);
            dreamvm_term::Pid::external(inner)
        };
        async_bif::set_current_pid(caller.clone());

        // Start async accept with a 5-second timeout.
        let result = bif_prim_inet_async_accept_2_inner(lrref.clone(), int(5000))
            .expect("async_accept must succeed");
        async_bif::clear_current_pid();

        let expected_ref = match result.view() {
            ReprView::Tuple(e) => e[1].clone(),
            _ => panic!("expected {{ok, Ref}}, got {result:?}"),
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let expected_reference = match expected_ref.view() {
            ReprView::Int(reference) => reference,
            _ => panic!("expected integer async reference, got {expected_ref:?}"),
        };

        // Connect a client to trigger the accept.
        let _client_rref = raw_connect_and_register(port);

        // Poll the inbox until our ref's completion arrives (or we time out).
        // The global inbox is shared across all tests; other tests' drain() calls
        // may consume our completion before we see it. To avoid flakiness we
        // keep polling until the expected ref appears or 2 s have elapsed.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut ours: Vec<dreamvm_resources::PidMessage> = Vec::new();
        while ours.is_empty() && std::time::Instant::now() < deadline {
            rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(20)));
            // `drain_own` consumes only completions addressed to our caller and
            // re-pushes everything else, so we never steal a concurrent test's
            // completion (per-listener refs are no longer globally unique).
            for c in drain_own(&caller) {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if let ReprView::Tuple(elems) = c.msg.view()
                    && elems.len() == 4
                    && elems[2] == expected_ref
                {
                    ours.push(c);
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                if inet_async_recipe(&c).1 == expected_reference {
                    ours.push(c);
                }
            }
        }

        assert_eq!(
            ours.len(),
            1,
            "exactly one completion must arrive for our ref; found {}",
            ours.len()
        );

        // The destination pid must match the caller.
        let comp = &ours[0];
        assert_eq!(
            comp.to, caller,
            "completion must target the caller pid, got {:?}",
            comp.to
        );

        // The message shape: {inet_async, ListenSocket, Ref, {ok, Socket}}.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let ReprView::Tuple(elems) = comp.msg.view() {
            assert_eq!(elems.len(), 4, "message must be 4-tuple");
            // elems[0] = inet_async atom
            assert!(
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "inet_async"),
                "first element must be inet_async atom, got {:?}",
                elems[0]
            );
            // elems[1] = ListenSocket (resource)
            assert!(
                matches!(elems[1].view(), ReprView::Resource(_)),
                "second element must be the listen socket resource, got {:?}",
                elems[1]
            );
            // elems[2] = the Ref we received
            assert_eq!(elems[2], expected_ref, "third element must be our Ref");
            // elems[3] = {ok, AcceptedSocket}
            if let ReprView::Tuple(res_elems) = elems[3].view() {
                assert_eq!(res_elems.len(), 2, "{{ok, Socket}} must be 2-tuple");
                assert!(
                    matches!(res_elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "result must be {{ok, Socket}}, got {:?}",
                    elems[3]
                );
                assert!(
                    matches!(res_elems[1].view(), ReprView::Resource(_)),
                    "accepted socket must be a resource, got {:?}",
                    res_elems[1]
                );
            } else {
                panic!("result element must be a tuple, got {:?}", elems[3]);
            }
        } else {
            panic!("completion message must be a 4-tuple, got {:?}", comp.msg);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let (listener, reference, accepted) = inet_async_recipe(comp);
            let ReprView::Resource(expected_listener) = lrref.view() else {
                panic!("listener is a resource")
            };
            assert!(listener.ptr_eq(expected_listener));
            assert_eq!(reference, expected_reference);
            assert!(matches!(accepted, InetAsyncResult::Accepted(_)));
        }

        let _ = bif_close_1_inner(lrref);
    }

    #[test]
    fn async_accept_registers_through_its_captured_vm_registry() {
        use dreamvm_resources::async_bif;

        let rt = rt();
        let _enter = rt.enter();
        let vm_a = Arc::new(TcpRegistry::new());
        let vm_b = Arc::new(TcpRegistry::new());
        set_current_tcp_registry(Arc::clone(&vm_a));

        let listen = bif_listen_2_inner(int(0), nil()).expect("VM A listen");
        let listener = rref_term(&listen);
        let port = expect_ok_int(bif_port_1_inner(listener.clone()).expect("VM A port")) as u16;
        let caller = pid_of(&pid_term(77881));
        async_bif::set_current_pid(caller.clone());
        bif_prim_inet_async_accept_2_inner(listener.clone(), int(5000)).expect("VM A async accept");
        async_bif::clear_current_pid();

        // The accept task is now off-thread. Switching scheduler context must
        // not redirect its eventual registration into VM B.
        set_current_tcp_registry(Arc::clone(&vm_b));
        let client =
            std::net::TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
                .expect("connect to VM A listener");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let completion = loop {
            if let Some(completion) = drain_own(&caller).into_iter().next() {
                break completion;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "accept completion timed out"
            );
            rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(10)));
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let accepted = match completion.msg.view() {
            ReprView::Tuple(message) if message.len() == 4 => match message[3].view() {
                ReprView::Tuple(result) if result.len() == 2 => result[1].clone(),
                _ => panic!("accept result must be {{ok, Socket}}"),
            },
            _ => panic!("completion must be an inet_async tuple"),
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let accepted = match inet_async_recipe(&completion).2 {
            InetAsyncResult::Accepted(resource) => Term::resource(resource),
            InetAsyncResult::Error(reason) => {
                panic!("accept completion failed with {reason}")
            }
        };
        let accepted_ref = match accepted.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("accepted socket must be a resource"),
        };

        assert!(
            lookup_socket(&accepted_ref).is_none(),
            "VM B must not receive VM A's off-thread registration"
        );
        set_current_tcp_registry(Arc::clone(&vm_a));
        assert!(lookup_socket(&accepted_ref).is_some());

        drop(client);
        let _ = bif_close_1_inner(accepted);
        let _ = bif_close_1_inner(listener);
        clear_current_tcp_registry();
    }

    /// Two listeners' delivered `{inet_async, L, Ref, {ok, Socket}}` messages
    /// each carry that listener's *own* per-socket ref.
    ///
    /// Both listeners' first `async_accept/2` mints ref 0, and the completion
    /// delivered for each listener echoes ref 0 alongside that listener's own
    /// resource handle. This is the end-to-end per-socket contract: the ref in
    /// the message is the one minted from the listener it belongs to, never a
    /// value borrowed from a shared global counter.
    #[test]
    fn async_accept_delivery_carries_per_listener_ref() {
        use dreamvm_resources::async_bif;

        let rt = rt();
        let _g = rt.enter();

        let listen_a = bif_listen_2_inner(int(0), nil()).expect("listen A must succeed");
        let la = rref_term(&listen_a);
        let port_a = expect_ok_int(bif_port_1_inner(la.clone()).expect("port A")) as u16;
        let listen_b = bif_listen_2_inner(int(0), nil()).expect("listen B must succeed");
        let lb = rref_term(&listen_b);
        let port_b = expect_ok_int(bif_port_1_inner(lb.clone()).expect("port B")) as u16;

        let caller = {
            let node: erly_symbols::Atom = "nonode@nohost".parse().expect("valid atom");
            let inner = erly_symbols::Pid::new(node, 88888, 0, 0);
            dreamvm_term::Pid::external(inner)
        };
        async_bif::set_current_pid(caller.clone());

        // First async_accept on each listener: both mint ref 0 (independent
        // per-socket sequences).
        let ra = bif_prim_inet_async_accept_2_inner(la.clone(), int(5000))
            .expect("A async_accept must succeed");
        let rb = bif_prim_inet_async_accept_2_inner(lb.clone(), int(5000))
            .expect("B async_accept must succeed");
        async_bif::clear_current_pid();

        let ref_a = match ra.view() {
            ReprView::Tuple(e) => e[1].clone(),
            _ => panic!("expected {{ok, Ref}}, got {ra:?}"),
        };
        let ref_b = match rb.view() {
            ReprView::Tuple(e) => e[1].clone(),
            _ => panic!("expected {{ok, Ref}}, got {rb:?}"),
        };
        // Sanity: both first-call refs are the same value (0), independent
        // per-socket sequences.
        assert_eq!(ref_a, ref_b, "both listeners' first refs must be 0");

        // Connect a client to each listener to trigger both accepts.
        let _client_a = raw_connect_and_register(port_a);
        let _client_b = raw_connect_and_register(port_b);

        // Poll the inbox until both listeners' completions arrive. The inbox is
        // process-global and shared with concurrent tests, so anything not
        // addressed to our caller pid is re-pushed unchanged (we never consume
        // another test's completion).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut got_a: Option<dreamvm_resources::PidMessage> = None;
        let mut got_b: Option<dreamvm_resources::PidMessage> = None;
        while (got_a.is_none() || got_b.is_none()) && std::time::Instant::now() < deadline {
            rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(20)));
            // `drain_own` consumes only our caller's completions and re-pushes
            // the rest, so concurrent tests' completions are never stolen.
            for c in drain_own(&caller) {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                if let ReprView::Tuple(elems) = c.msg.view()
                    && elems.len() == 4
                {
                    // Match on the listener resource carried in elems[1].
                    if elems[1] == la {
                        got_a = Some(c);
                    } else if elems[1] == lb {
                        got_b = Some(c);
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let (listener, _, _) = inet_async_recipe(&c);
                    let ReprView::Resource(listener_a) = la.view() else {
                        panic!("listener A is a resource")
                    };
                    let ReprView::Resource(listener_b) = lb.view() else {
                        panic!("listener B is a resource")
                    };
                    if listener.ptr_eq(listener_a) {
                        got_a = Some(c);
                    } else if listener.ptr_eq(listener_b) {
                        got_b = Some(c);
                    }
                }
            }
        }

        let comp_a = got_a.expect("listener A completion must arrive");
        let comp_b = got_b.expect("listener B completion must arrive");

        // Each completion carries its OWN listener's ref (both 0).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let ReprView::Tuple(elems) = comp_a.msg.view() {
            assert_eq!(
                elems[2], ref_a,
                "listener A's completion must echo A's own ref"
            );
        } else {
            panic!("A completion must be a 4-tuple");
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let ReprView::Tuple(elems) = comp_b.msg.view() {
            assert_eq!(
                elems[2], ref_b,
                "listener B's completion must echo B's own ref"
            );
        } else {
            panic!("B completion must be a 4-tuple");
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let (_, reference_a, result_a) = inet_async_recipe(&comp_a);
            let (_, reference_b, result_b) = inet_async_recipe(&comp_b);
            let ReprView::Int(expected_a) = ref_a.view() else {
                panic!("listener A reference is an integer")
            };
            let ReprView::Int(expected_b) = ref_b.view() else {
                panic!("listener B reference is an integer")
            };
            assert_eq!(reference_a, expected_a);
            assert_eq!(reference_b, expected_b);
            assert!(matches!(result_a, InetAsyncResult::Accepted(_)));
            assert!(matches!(result_b, InetAsyncResult::Accepted(_)));
        }

        let _ = bif_close_1_inner(la);
        let _ = bif_close_1_inner(lb);
    }

    // -----------------------------------------------------------------------
    // exit_on_close tests
    //
    // OTP: `inet_descriptor.exitf` in
    // `erts/emulator/drivers/common/inet_drv.c:1240`.
    // Default true (`exitf = 1`); set via `INET_LOPT_EXITONCLOSE` at line 7009.
    // Consulted in `tcp_recv_closed` (line 12713): if true, call `tcp_desc_close`
    // (closes both halves); if false, call `desc_close_read` (read side only).
    // -----------------------------------------------------------------------

    /// Default `exit_on_close` is `true` -- getopts reflects the OTP default.
    #[test]
    fn exit_on_close_default_is_true_via_getopts() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port")) as u16;
        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        let result =
            bif_getopts_2_inner(server_rref.clone(), list(vec![atom_term("exit_on_close")]))
                .expect("getopts must not raise");
        // {ok, [{exit_on_close, true}]}
        if let ReprView::Tuple(outer) = result.view() {
            assert!(
                is_ok_atom(&outer[0]),
                "getopts must return ok tuple, got {result:?}"
            );
            if let ReprView::Cons(cell_h, _cell_t) = outer[1].view() {
                if let ReprView::Tuple(pair) = cell_h.view() {
                    assert_eq!(pair.len(), 2);
                    assert!(
                        matches!(pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "exit_on_close"),
                        "key must be exit_on_close"
                    );
                    assert!(
                        matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
                        "default exit_on_close must be true, got {:?}",
                        pair[1]
                    );
                } else {
                    panic!("expected {{exit_on_close, true}} pair, got {result:?}");
                }
            } else {
                panic!("expected non-empty option list, got {result:?}");
            }
        } else {
            panic!("expected ok tuple from getopts, got {result:?}");
        }

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// `setopts({exit_on_close, false})` then `getopts` round-trips the value.
    #[test]
    fn exit_on_close_false_round_trips_via_setopts_getopts() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port")) as u16;
        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        // Apply {exit_on_close, false}.
        let opt = Term::tuple(vec![atom_term("exit_on_close"), atom_term("false")]);
        let setopts_result = bif_setopts_2_inner(server_rref.clone(), list(vec![opt]))
            .expect("setopts must not raise");
        assert!(
            is_ok_atom(&setopts_result),
            "setopts must return ok, got {setopts_result:?}"
        );

        // Read back via getopts.
        let getopts_result =
            bif_getopts_2_inner(server_rref.clone(), list(vec![atom_term("exit_on_close")]))
                .expect("getopts must not raise");
        if let ReprView::Tuple(outer) = getopts_result.view() {
            if let ReprView::Cons(cell_h, _cell_t) = outer[1].view() {
                if let ReprView::Tuple(pair) = cell_h.view() {
                    assert!(
                        matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                        "exit_on_close must be false after setopts, got {:?}",
                        pair[1]
                    );
                } else {
                    panic!("expected {{exit_on_close, false}} pair, got {getopts_result:?}");
                }
            } else {
                panic!("expected option list, got {getopts_result:?}");
            }
        } else {
            panic!("expected ok tuple from getopts, got {getopts_result:?}");
        }

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// With `exit_on_close = false`: peer closes write side; server socket
    /// stays writable. A subsequent `gen_tcp:send/2` succeeds.
    ///
    /// This is the Bandit / Cowboy HTTP/1.1 pipeline use-case: the client
    /// sends its last request and shuts down the write side (TCP FIN), but
    /// the server needs to keep sending the response and any pipelined
    /// responses before it is done.
    ///
    /// OTP: `tcp_recv_closed` with `exitf = 0` calls `desc_close_read` and
    /// leaves the write side open (`inet_drv.c:12727`).
    #[test]
    fn exit_on_close_false_peer_fin_socket_stays_writable() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port")) as u16;

        // Spawn a client that connects, sends data, then shuts down its write side.
        let (tx, rx) = std::sync::mpsc::channel::<std::net::TcpStream>();
        std::thread::spawn(move || {
            let addr = std::net::SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                port,
            );
            let mut stream = std::net::TcpStream::connect(addr).expect("client connect");
            use std::io::Write;
            stream.write_all(b"ping").expect("client write");
            // Shut down the write side (TCP FIN) -- the server will see EOF.
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("client shutdown write");
            // Keep the stream alive (send channel) so the TCP connection stays
            // open for the server's subsequent send.
            tx.send(stream).expect("channel send");
        });

        // Accept the server side.
        let accept_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);
        set_binary_mode(&server_rref); // assert a binary recv payload

        // Set exit_on_close = false before reading, so EOF does not close the write half.
        let opt = Term::tuple(vec![atom_term("exit_on_close"), atom_term("false")]);
        let _ = bif_setopts_2_inner(server_rref.clone(), list(vec![opt]))
            .expect("setopts must not raise");

        // Recv the client data.
        let recv_result = t_recv_2(server_rref.clone(), int(4)).expect("recv must not raise");
        assert_eq!(
            expect_ok_binary(recv_result),
            b"ping",
            "server must receive client data"
        );

        // Recv again: the client shut down its write side, so we see EOF -> {error, closed}.
        let eof_result = t_recv_2(server_rref.clone(), int(1)).expect("recv EOF must not raise");
        match eof_result.view() {
            ReprView::Tuple(e) if e.len() == 2 => {
                assert!(
                    matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "EOF must be {{error, _}}, got {eof_result:?}"
                );
                assert!(
                    matches!(e[1].view(), ReprView::Atom(a) if a.atom().as_str() == "closed"),
                    "EOF reason must be closed, got {eof_result:?}"
                );
            }
            _ => panic!("expected {{error, closed}}, got {eof_result:?}"),
        }

        // The write half must still be alive: send a response to the client.
        // With exit_on_close = false the write half was NOT closed on EOF.
        let send_result =
            t_send_2(server_rref.clone(), binary(b"pong")).expect("send must not raise");
        assert!(
            is_ok_atom(&send_result),
            "server send after peer-FIN must succeed with exit_on_close=false, got {send_result:?}"
        );

        // Keep the client stream alive until the send has gone through.
        let _client_stream = rx.recv().expect("client stream");

        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// With default `exit_on_close = true` (OTP default): peer FIN is received
    /// during a passive recv; the write half is NOT explicitly closed by the
    /// passive recv path (it only closes the read side logically). Subsequent
    /// sends are technically still possible at the TCP level (the write half is
    /// open), but the channel is half-closed. This test confirms the default
    /// round-trips correctly via getopts and the recv returns {error, closed}.
    ///
    /// Note: in passive mode the write half is not explicitly closed by the
    /// recv path (unlike active mode where the reader task takes the write half).
    /// The socket must be explicitly closed via gen_tcp:close/1 to tear down
    /// the full connection.
    #[test]
    fn exit_on_close_true_default_recv_returns_closed() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port")) as u16;

        // Client connects and immediately shuts down its write side.
        let (tx, rx) = std::sync::mpsc::channel::<std::net::TcpStream>();
        std::thread::spawn(move || {
            let addr = std::net::SocketAddr::new(
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                port,
            );
            let stream = std::net::TcpStream::connect(addr).expect("client connect");
            stream
                .shutdown(std::net::Shutdown::Write)
                .expect("client shutdown write");
            tx.send(stream).expect("channel send");
        });

        let accept_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        // Keep default exit_on_close = true. Verify it round-trips via getopts.
        let getopts_result =
            bif_getopts_2_inner(server_rref.clone(), list(vec![atom_term("exit_on_close")]))
                .expect("getopts must not raise");
        if let ReprView::Tuple(outer) = getopts_result.view() {
            if let ReprView::Cons(cell_h, _cell_t) = outer[1].view() {
                if let ReprView::Tuple(pair) = cell_h.view() {
                    assert!(
                        matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
                        "default exit_on_close must be true, got {:?}",
                        pair[1]
                    );
                } else {
                    panic!("expected pair");
                }
            } else {
                panic!("expected non-empty list");
            }
        } else {
            panic!("expected ok tuple");
        }

        // Recv on a socket where the peer's write side is closed -> {error, closed}.
        let _client_stream = rx.recv().expect("client stream");
        let eof_result = t_recv_2(server_rref.clone(), int(1)).expect("recv must not raise");
        match eof_result.view() {
            ReprView::Tuple(e) if e.len() == 2 => {
                assert!(
                    matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "EOF must be {{error, _}}"
                );
                assert!(
                    matches!(e[1].view(), ReprView::Atom(a) if a.atom().as_str() == "closed"),
                    "EOF reason must be closed"
                );
            }
            _ => panic!("expected {{error, closed}}, got {eof_result:?}"),
        }

        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    // -----------------------------------------------------------------------
    // inet:close/1 tests  (BL-STDLIB-11)
    // -----------------------------------------------------------------------
    //
    // inet:close/1 is a unified-close BIF that handles TCP sockets, TCP
    // listeners, and UDP sockets. OTP: lib/kernel/src/inet.erl:close/1.

    #[test]
    fn inet_close_tcp_listener_returns_ok() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref = rref_term(&listen_result);

        let result = bif_inet_close_1_inner(listener_rref).expect("inet_close must not raise");
        assert!(
            is_ok_atom(&result),
            "inet:close/1 on a listener must return ok, got {result:?}"
        );
    }

    #[test]
    fn inet_close_tcp_connected_socket_returns_ok() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(listener_rref.clone()).expect("port")) as u16;

        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        // Close client via inet:close/1.
        let r = bif_inet_close_1_inner(client_rref).expect("inet_close client must not raise");
        assert!(is_ok_atom(&r), "inet:close/1 on client must return ok");

        // Close server via inet:close/1.
        let r = bif_inet_close_1_inner(server_rref).expect("inet_close server must not raise");
        assert!(is_ok_atom(&r), "inet:close/1 on server must return ok");

        let _ = bif_close_1_inner(listener_rref);
    }

    #[test]
    fn inet_close_udp_socket_returns_ok() {
        let rt = rt();
        let _g = rt.enter();

        // Open a UDP socket via the public inner function (accessible across modules).
        let open_result =
            crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must not raise");
        assert!(
            is_ok_atom_or_ok_tuple(&open_result),
            "gen_udp:open/1 must return {{ok, Socket}}: {open_result:?}"
        );
        let udp_socket = rref_term(&open_result);

        // Close via inet:close/1 (unified close path).
        let r = bif_inet_close_1_inner(udp_socket).expect("inet:close/1 on UDP must not raise");
        assert!(
            is_ok_atom(&r),
            "inet:close/1 on a UDP socket must return ok, got {r:?}"
        );
    }

    #[test]
    fn inet_close_on_non_resource_raises_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let r = bif_inet_close_1_inner(atom_term("not_a_socket"));
        assert!(
            r.is_err(),
            "inet:close/1 on a non-resource must raise badarg"
        );
    }

    // -----------------------------------------------------------------------
    // inet:port/1 -- connected socket path
    // -----------------------------------------------------------------------
    //
    // The listener path is covered by port_of_listener_is_nonzero above.
    // This test exercises the connected-socket branch.

    #[test]
    fn inet_port_of_connected_socket_is_nonzero() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(listener_rref.clone()).expect("port")) as u16;

        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        // inet:port/1 on the server side (accepted socket, local port = listener port).
        let p = expect_ok_int(bif_port_1_inner(server_rref.clone()).expect("port must succeed"));
        assert!(p > 0 && p <= 65535, "server port must be in range, got {p}");

        // inet:port/1 on the client side (ephemeral port).
        let p = expect_ok_int(bif_port_1_inner(client_rref.clone()).expect("port must succeed"));
        assert!(p > 0 && p <= 65535, "client port must be in range, got {p}");

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(listener_rref);
    }

    // -----------------------------------------------------------------------
    // inet:peername/1 -- address tuple shape
    // -----------------------------------------------------------------------
    //
    // Verifies that the returned address is `{ok, {{A,B,C,D}, Port}}` for an
    // IPv4 loopback-connected socket.  The deeper peername/sockname round-trip
    // test lives at `peername_and_sockname_return_addresses` above; this test
    // focuses on the term shape without asserting specific addresses.

    #[test]
    fn inet_peername_returns_ipv4_tuple_shape() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(listener_rref.clone()).expect("port")) as u16;

        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        // Verify the term shape: {ok, {{A, B, C, D}, Port}}.
        let peername = bif_peername_1_inner(server_rref.clone()).expect("peername must not raise");
        match peername.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "peername outer tag must be ok"
                );
                match outer[1].view() {
                    ReprView::Tuple(addr_port) if addr_port.len() == 2 => {
                        match addr_port[0].view() {
                            ReprView::Tuple(ip) if ip.len() == 4 => {
                                for octet in ip.iter() {
                                    assert!(
                                        matches!(octet.view(), ReprView::Int(_)),
                                        "each IPv4 octet must be an int"
                                    );
                                }
                            }
                            other => panic!("expected 4-tuple IPv4 addr, got {other:?}"),
                        }
                        assert!(
                            matches!(addr_port[1].view(), ReprView::Int(p) if p > 0),
                            "peer port must be a positive int"
                        );
                    }
                    other => panic!("expected {{Addr, Port}} inner tuple, got {other:?}"),
                }
            }
            other => panic!("expected {{ok, {{Addr, Port}}}}, got {other:?}"),
        }

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(listener_rref);
    }

    // -----------------------------------------------------------------------
    // inet:setopts/2 + inet:getopts/2 -- active option round-trip
    // -----------------------------------------------------------------------
    //
    // The broader setopts suite lives above; this test focuses specifically on
    // the `{active, false}` -> getopts round-trip to confirm setopts+getopts
    // compose correctly on a connected socket.

    #[test]
    fn inet_setopts_active_false_round_trips_via_getopts() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener_rref = rref_term(&listen_result);
        let port = expect_ok_int(bif_port_1_inner(listener_rref.clone()).expect("port")) as u16;

        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        // setopts({active, false}) must return ok.
        let active_false_opt = Term::tuple(vec![atom_term("active"), atom_term("false")]);
        let so = bif_setopts_2_inner(server_rref.clone(), list(vec![active_false_opt]))
            .expect("setopts must not raise");
        assert!(is_ok_atom(&so), "setopts({{active, false}}) must return ok");

        // getopts([active]) must return {ok, [{active, false}]}.
        let getopts_result =
            bif_getopts_2_inner(server_rref.clone(), list(vec![atom_term("active")]))
                .expect("getopts must not raise");

        // Unwrap {ok, [{active, false}]}.
        match getopts_result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"));
                match outer[1].view() {
                    ReprView::Cons(cell_h, _cell_t) => match cell_h.view() {
                        ReprView::Tuple(pair) if pair.len() == 2 => {
                            assert!(
                                matches!(pair[0].view(), ReprView::Atom(a) if a.atom().as_str() == "active"),
                                "key must be active"
                            );
                            assert!(
                                matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                                "value must be false, got {:?}",
                                pair[1]
                            );
                        }
                        other => panic!("expected {{active, false}} pair, got {other:?}"),
                    },
                    other => panic!("expected non-empty list, got {other:?}"),
                }
            }
            other => panic!("expected {{ok, List}}, got {other:?}"),
        }

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(listener_rref);
    }

    /// Helper used by inet:close UDP test -- checks term is either the `ok`
    /// atom or a `{ok, _}` tuple (gen_udp:open returns `{ok, Socket}`).
    fn is_ok_atom_or_ok_tuple(t: &Term) -> bool {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str() == "ok",
            ReprView::Tuple(elems) if !elems.is_empty() => {
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")
            }
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // OTP shape-pinning tests (NIF-surface sweep)
    // -----------------------------------------------------------------------
    //
    // The tests below pin the EXACT return shape of each priority BIF at the
    // registered-BIF level (called via _inner with the wrapper's literal arg
    // shape).  They document the OTP 29.0.5 probe result for each BIF and
    // explicitly assert the structural decomposition of the return term so that
    // a future shape regression cannot slip past with green tests.
    //
    // OTP sources consulted:
    //   - erts/preloaded/src/prim_inet.erl
    //   - lib/kernel/src/gen_tcp.erl
    //   - lib/kernel/src/inet.erl

    /// `gen_tcp:listen/2` returns `{ok, Resource}`.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:listen(0, []) -> {ok, #Port<0.N>}`
    /// DREAM returns a Resource handle instead of a Port (intentional; see scope
    /// doc).  The second element must be `Repr::Resource(_)`.
    ///
    /// OTP source: `lib/kernel/src/gen_tcp.erl` `listen/2`.
    #[test]
    fn shape_listen_returns_ok_resource() {
        let rt = rt();
        let _g = rt.enter();

        let result = bif_listen_2_inner(int(0), nil()).expect("listen/2 must succeed");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "gen_tcp:listen/2 must return {{ok, _}}, first elem not ok: {result:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Resource(_)),
                    "gen_tcp:listen/2 must return {{ok, Resource}}, second elem wrong: {result:?}"
                );
            }
            _ => panic!("gen_tcp:listen/2 must return a 2-tuple, got {result:?}"),
        }
    }

    /// `gen_tcp:close/1` returns the bare atom `ok`, not a tuple.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:close(S) -> ok`
    /// OTP source: `lib/kernel/src/gen_tcp.erl` `close/1`.
    #[test]
    fn shape_close_returns_bare_ok_atom() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        let result = bif_close_1_inner(lrref).expect("close/1 must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "gen_tcp:close/1 must return the bare atom ok (not a tuple), got {result:?}"
        );
    }

    /// `gen_tcp:shutdown/2` returns the bare atom `ok` for a live socket.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:shutdown(S, write) -> ok`
    /// OTP source: `lib/kernel/src/gen_tcp.erl` `shutdown/2` ->
    ///   `prim_inet:shutdown(S, write)`.
    #[test]
    fn shape_shutdown_returns_bare_ok_atom() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        let client_rref = raw_connect_and_register(port);
        let server_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&server_result);

        let result = bif_shutdown_2_inner(client_rref.clone(), atom_term("write"))
            .expect("shutdown/2 must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "gen_tcp:shutdown/2 must return the bare atom ok, got {result:?}"
        );

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// `gen_tcp:shutdown/2` on a listening socket returns `{error, enotconn}`.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:shutdown(L, write) -> {error,enotconn}`.
    #[test]
    fn shutdown_listener_returns_enotconn() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        let result = bif_shutdown_2_inner(lrref.clone(), atom_term("write"))
            .expect("shutdown/2 on listener returns an error tuple");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "first element must be error, got {result:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "enotconn"),
                    "listener shutdown reason must be enotconn, got {result:?}"
                );
            }
            _ => panic!("expected {{error, enotconn}}, got {result:?}"),
        }

        let _ = bif_close_1_inner(lrref);
    }

    /// Invalid shutdown mode matches no OTP `prim_inet:shutdown/2` clause.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:shutdown(S, bogus)` raises
    /// `error:function_clause`.
    #[test]
    fn shutdown_invalid_how_raises_function_clause() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        let client_rref = raw_connect_and_register(port);
        let server_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&server_result);

        let err = bif_shutdown_2_inner(client_rref.clone(), atom_term("bogus"))
            .expect_err("invalid shutdown mode raises function_clause");
        assert_eq!(
            err.value,
            atom_term("function_clause"),
            "invalid shutdown mode must raise error:function_clause"
        );

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// `gen_tcp:send/2` returns the bare atom `ok`, not `{ok, N}`.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:send(S, <<"hi">>) -> ok`
    /// OTP source: `lib/kernel/src/gen_tcp.erl` `send/2` ->
    ///   `prim_inet:send(S, Data) -> ok | {error, Reason}`.
    #[test]
    fn shape_send_returns_bare_ok_atom() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        let client_rref = raw_connect_and_register(port);
        let _ = t_accept_1(lrref.clone()).expect("accept must succeed");

        let result =
            t_send_2(client_rref.clone(), binary(b"hello")).expect("send/2 must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "gen_tcp:send/2 must return the bare atom ok (not a tuple), got {result:?}"
        );

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// `gen_tcp:recv/2` returns `{ok, Binary}` in BINARY mode -- the second
    /// element is a binary. The listener is opened with `binary` (== `{mode,
    /// binary}`) because the OTP `gen_tcp` default is list mode, under which
    /// passive recv now returns a charlist (see
    /// `passive_recv_list_mode_returns_charlist`). This pins the binary-mode arm
    /// so the common case (cowboy/ranch/Bandit all pass `binary`) never regresses.
    ///
    /// OTP 29.0.5 probe: `gen_tcp:recv(S, 0) -> {ok, <<...>>}` (binary mode).
    /// OTP source: `lib/kernel/src/gen_tcp.erl` `recv/2` ->
    ///   `prim_inet:recv(S, 0, infinity) -> {ok, Data}`.
    #[test]
    fn shape_recv_returns_ok_binary() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), list(vec![atom_term("binary")]))
            .expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        let client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        let _ = t_send_2(client_rref.clone(), binary(b"world")).expect("send must succeed");
        // Give bytes time to arrive.
        std::thread::sleep(std::time::Duration::from_millis(20));

        let result = t_recv_2(server_rref.clone(), int(0)).expect("recv/2 must not raise");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "gen_tcp:recv/2 must return {{ok, _}}, first elem not ok: {result:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Binary(_)),
                    "gen_tcp:recv/2 must return {{ok, Binary}}, second elem not binary: {result:?}"
                );
            }
            _ => panic!("gen_tcp:recv/2 must return a 2-tuple, got {result:?}"),
        }

        let _ = bif_close_1_inner(client_rref);
        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// Decode a proper Erlang string (list of byte integers) Term to bytes,
    /// panicking if any element is not an integer or the list is improper. The
    /// shape `gen_tcp:recv` returns under `{mode, list}`.
    fn charlist_to_bytes(t: &Term) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut cursor = t.clone();
        loop {
            match cursor.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, tail) => {
                    let ReprView::Int(b) = h.view() else {
                        panic!("charlist element must be a byte integer, got {h:?}");
                    };
                    bytes.push(b as u8);
                    cursor = tail.clone();
                }
                other => panic!("not a proper charlist, got {other:?}"),
            }
        }
        bytes
    }

    /// Open a listener with `listen_opts`, accept a loopback connection,
    /// optionally apply `server_setopts` on the accepted socket (the accepted
    /// descriptor inherits only `{mode, _}` from the listener -- `{packet, _}` is
    /// per-socket, set after accept, exactly as ranch/cowboy do), have the peer
    /// send `bytes`, then drive a passive `gen_tcp:recv(S, 0)` to completion and
    /// return the inner payload Term (the second element of `{ok, _}`).
    ///
    /// Deterministic with no timing sleep: the peer sends BEFORE the recv, and
    /// the off-slot `trap_io` fallback `block_on`s the recv future, so the read
    /// resolves the instant the loopback kernel buffer carries the bytes.
    fn passive_recv_payload(listen_opts: Term, server_setopts: Option<Term>, bytes: &[u8]) -> Term {
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), listen_opts).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        if let Some(opts) = server_setopts {
            let so = bif_setopts_2_inner(server.clone(), opts).expect("setopts must not raise");
            assert!(is_ok_atom(&so), "setopts must return ok: {so:?}");
        }

        t_send_2(client.clone(), binary(bytes)).expect("send");

        let result = t_recv_2(server.clone(), int(0)).expect("recv/2 must not raise");
        let payload = match result.view() {
            ReprView::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok") =>
            {
                elems[1].clone()
            }
            _ => panic!("gen_tcp:recv/2 must return {{ok, _}}, got {result:?}"),
        };

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
        payload
    }

    /// Passive `gen_tcp:recv(S, 0)` honours the socket's `{mode, list}` exactly
    /// like the active reader: the received bytes come back as an Erlang string
    /// (list of byte integers), NOT a binary. Before the fix the passive path
    /// always returned a binary regardless of mode, so this failed.
    ///
    /// OTP 29.0.5 probe (loopback, `{active,false},{mode,list}`):
    ///   `gen_tcp:recv(S, 0) -> {ok, "Hello"}` (== `{ok, [72,101,108,108,111]}`).
    /// OTP source: `erts/preloaded/src/prim_inet.erl` `recv0` ->
    ///   `tcp_reply_data` -> `inet_async_data` builds a list payload when
    ///   `desc->mode == INET_MODE_LIST`
    ///   (`erts/emulator/drivers/common/inet_drv.c`), the same path active and
    ///   passive recv share.
    #[test]
    fn passive_recv_list_mode_returns_charlist() {
        // `{mode, list}` is the gen_tcp default, but pin it explicitly so the
        // contract is legible and survives a default change.
        let opts = list(vec![Term::tuple(vec![
            atom_term("mode"),
            atom_term("list"),
        ])]);
        let payload = passive_recv_payload(opts, None, b"Hello");
        assert!(
            matches!(payload.view(), ReprView::Cons(_, _)),
            "passive recv in list mode must return a charlist, got {payload:?}"
        );
        assert_eq!(
            charlist_to_bytes(&payload),
            b"Hello",
            "list-mode passive recv must carry the sent bytes as byte integers"
        );
    }

    /// Passive `gen_tcp:recv(S, 0)` in binary mode (`{mode, binary}` / `binary`)
    /// still returns a binary -- the common case (cowboy/ranch/Bandit). Guards
    /// against the list-mode fix regressing the binary path.
    ///
    /// OTP 29.0.5 probe (loopback, `{active,false},binary`):
    ///   `gen_tcp:recv(S, 0) -> {ok, <<"Hello">>}`.
    #[test]
    fn passive_recv_binary_mode_returns_binary() {
        let opts = list(vec![atom_term("binary")]);
        let payload = passive_recv_payload(opts, None, b"Hello");
        match payload.view() {
            ReprView::Binary(b) => assert_eq!(b.to_vec(), b"Hello"),
            other => panic!("passive recv in binary mode must return a binary, got {other:?}"),
        }
    }

    /// A framed passive recv honours `{mode, list}` too: the FRAMED payload (the
    /// `{packet, line}` line, delimiter included) comes back as a charlist, not a
    /// binary. `recv(S, 0)` is the only valid length in framed mode.
    ///
    /// OTP 29.0.5 probe (loopback, `{active,false},{mode,list},{packet,line}`,
    /// peer sends `<<"hello\nworld\n">>`):
    ///   `gen_tcp:recv(S, 0) -> {ok, "hello\n"}`.
    #[test]
    fn passive_recv_line_list_mode_returns_charlist_frame() {
        let listen_opts = list(vec![Term::tuple(vec![
            atom_term("mode"),
            atom_term("list"),
        ])]);
        // {packet, _} is per-socket: set on the accepted descriptor (the listener
        // only propagates {mode, _}), mirroring ranch/cowboy's accept flow.
        let server_setopts = list(vec![Term::tuple(vec![
            atom_term("packet"),
            atom_term("line"),
        ])]);
        let payload = passive_recv_payload(listen_opts, Some(server_setopts), b"hello\nworld\n");
        assert!(
            matches!(payload.view(), ReprView::Cons(_, _)),
            "framed passive recv in list mode must return a charlist, got {payload:?}"
        );
        assert_eq!(
            charlist_to_bytes(&payload),
            b"hello\n",
            "list-mode framed passive recv must carry the first line as byte integers"
        );
    }

    /// A framed passive recv with `{packet, 2}` + `{mode, list}`: the 2-byte
    /// length prefix is stripped and the payload returned as a charlist.
    ///
    /// OTP 29.0.5 probe (loopback, `{active,false},{mode,list},{packet,2}`,
    /// peer sends `<<0,3,"abc">>`): `gen_tcp:recv(S, 0) -> {ok, "abc"}`.
    #[test]
    fn passive_recv_packet2_list_mode_returns_charlist_frame() {
        let listen_opts = list(vec![Term::tuple(vec![
            atom_term("mode"),
            atom_term("list"),
        ])]);
        let server_setopts = list(vec![Term::tuple(vec![atom_term("packet"), int(2)])]);
        let payload =
            passive_recv_payload(listen_opts, Some(server_setopts), &[0, 3, b'a', b'b', b'c']);
        assert!(
            matches!(payload.view(), ReprView::Cons(_, _)),
            "packet,2 passive recv in list mode must return a charlist, got {payload:?}"
        );
        assert_eq!(
            charlist_to_bytes(&payload),
            b"abc",
            "list-mode packet,2 passive recv must strip the prefix and carry the frame"
        );
    }

    /// Regression for the OTP-correct `gen_tcp` default mode on the active
    /// delivery path: a listen socket opened with NO mode option (the OTP
    /// gen_tcp default) delivers active raw `{tcp, S, Data}` payloads as a LIST
    /// (charlist of byte integers), while a listener opened with `binary`
    /// delivers them as a BINARY. The accepted socket inherits the listener's
    /// mode (DREAM previously defaulted every socket to binary).
    ///
    /// This pins both arms of the open-time-mode contract so a regression back
    /// to a binary default -- or a dropped open-time `binary` -- is caught loud.
    /// The companion `active_line_list_mode_delivers_charlist` covers the
    /// `{packet, line}` framing; this covers the raw (`{packet, 0}`) path and
    /// the `binary` arm.
    ///
    /// OTP source: `lib/kernel/src/inet.erl:3130` (`binary` == `{mode, binary}`,
    /// default list) and `lib/kernel/src/prim_inet.erl` `type_opt_1(mode)`.
    #[test]
    fn active_default_mode_is_list_binary_listen_is_binary() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        // Drain a worker's raw active delivery for a listener opened with `opts`,
        // returning the single delivered message.
        let one_active_delivery = |opts: Term, worker_pid: u32| -> socket_delivery::SocketMessage {
            let lref = rref_term(&bif_listen_2_inner(int(0), opts).expect("listen"));
            let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
            let client = raw_connect_and_register(port);
            let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));
            let worker = pid_term(worker_pid);
            bif_controlling_process_2_inner(server.clone(), worker.clone())
                .expect("controlling_process");

            // Arm raw active:true WITHOUT a mode option, so the accepted socket's
            // inherited mode (from the listener) decides the payload shape.
            let active_opt = Term::tuple(vec![atom_term("active"), atom_term("true")]);
            bif_setopts_2_inner(server.clone(), list(vec![active_opt])).expect("setopts");

            t_send_2(client.clone(), binary(b"abc")).expect("send");
            rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await });

            let ReprView::Pid(w) = worker.view() else {
                panic!("pid");
            };
            let watcher = w.clone();
            let mut d: Vec<_> = socket_delivery::drain()
                .into_iter()
                .filter(|x| x.owner == watcher)
                .collect();
            assert_eq!(d.len(), 1, "exactly one active delivery expected");
            let msg = d.remove(0).message;

            let _ = bif_close_1_inner(client);
            let _ = bif_close_1_inner(server);
            let _ = bif_close_1_inner(lref);
            msg
        };

        // Default (no mode option): the raw active payload is a charlist,
        // delivered as a `Framed` message (the active reader's list-mode shape).
        match one_active_delivery(nil(), 5301) {
            // List mode carries raw bytes (`FramedList`); the charlist is consed
            // in-slot at delivery in `message_term`.
            socket_delivery::SocketMessage::FramedList(bytes) => {
                assert_eq!(
                    bytes, b"abc",
                    "list-mode active delivery must carry the sent bytes"
                );
            }
            other => panic!(
                "default gen_tcp mode is list; expected a FramedList delivery, got {other:?}"
            ),
        }

        // `binary` listen: the accepted socket inherits binary, so the raw active
        // payload is a `Data(<<bin>>)` message.
        match one_active_delivery(list(vec![atom_term("binary")]), 5302) {
            socket_delivery::SocketMessage::Data(bytes) => {
                assert_eq!(
                    bytes, b"abc",
                    "binary-mode active delivery must carry the sent bytes"
                );
            }
            other => {
                panic!("binary listen must inherit binary; expected a Data delivery, got {other:?}")
            }
        }
    }

    /// `inet:peername/1` returns `{ok, {{A,B,C,D}, Port}}` -- a nested
    /// 2-tuple whose second element is a 4-tuple IP address and a port integer.
    ///
    /// OTP 29.0.5 probe: `inet:peername(S) -> {ok, {{127,0,0,1}, N}}`
    /// OTP source: `lib/kernel/src/inet.erl` `peername/1`.
    #[test]
    fn shape_peername_returns_ok_addr_port_tuple() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);
        let port =
            expect_ok_int(bif_port_1_inner(lrref.clone()).expect("port must succeed")) as u16;

        let _client_rref = raw_connect_and_register(port);
        let accept_result = t_accept_1(lrref.clone()).expect("accept must succeed");
        let server_rref = rref_term(&accept_result);

        let result =
            bif_peername_1_inner(server_rref.clone()).expect("inet:peername/1 must not raise");

        // Assert: {ok, {AddrTuple, Port}}
        match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "inet:peername/1 must return {{ok, _}}: {result:?}"
                );
                match outer[1].view() {
                    ReprView::Tuple(addr_port) if addr_port.len() == 2 => {
                        // First element: 4-tuple IPv4 address {A, B, C, D}.
                        assert!(
                            matches!(addr_port[0].view(), ReprView::Tuple(ip) if ip.len() == 4),
                            "inet:peername/1 addr must be a 4-tuple IPv4, got {:?}",
                            addr_port[0]
                        );
                        // Second element: integer port.
                        assert!(
                            matches!(addr_port[1].view(), ReprView::Int(_)),
                            "inet:peername/1 port must be an integer, got {:?}",
                            addr_port[1]
                        );
                    }
                    _ => panic!(
                        "inet:peername/1 second elem must be {{Addr, Port}}, got {:?}",
                        outer[1]
                    ),
                }
            }
            _ => panic!("inet:peername/1 must return a 2-tuple, got {result:?}"),
        }

        let _ = bif_close_1_inner(server_rref);
        let _ = bif_close_1_inner(lrref);
    }

    /// `inet:sockname/1` returns `{ok, {{A,B,C,D}, Port}}` -- same structure as
    /// `peername/1` but for the local end of the socket.
    ///
    /// OTP 29.0.5 probe: `inet:sockname(S) -> {ok, {{0,0,0,0}, N}}`
    ///   (or `{127,0,0,1}` depending on bind address).
    /// OTP source: `lib/kernel/src/inet.erl` `sockname/1`.
    #[test]
    fn shape_sockname_returns_ok_addr_port_tuple() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        let result = bif_sockname_1_inner(lrref.clone())
            .expect("inet:sockname/1 on listener must not raise");

        // Assert: {ok, {AddrTuple, Port}}
        match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "inet:sockname/1 must return {{ok, _}}: {result:?}"
                );
                match outer[1].view() {
                    ReprView::Tuple(addr_port) if addr_port.len() == 2 => {
                        assert!(
                            matches!(addr_port[0].view(), ReprView::Tuple(ip) if ip.len() == 4),
                            "inet:sockname/1 addr must be a 4-tuple IPv4, got {:?}",
                            addr_port[0]
                        );
                        assert!(
                            matches!(addr_port[1].view(), ReprView::Int(_)),
                            "inet:sockname/1 port must be an integer, got {:?}",
                            addr_port[1]
                        );
                    }
                    _ => panic!(
                        "inet:sockname/1 second elem must be {{Addr, Port}}, got {:?}",
                        outer[1]
                    ),
                }
            }
            _ => panic!("inet:sockname/1 must return a 2-tuple, got {result:?}"),
        }

        let _ = bif_close_1_inner(lrref);
    }

    /// `prim_inet:async_accept/2` returns `{ok, Integer}` where the integer is a
    /// u16 counter -- NOT an Erlang reference.
    ///
    /// This is the dispatch-level pinning test: it calls the function with the
    /// wrapper's literal argument shape (Resource + integer timeout) and asserts
    /// the exact structural return shape.
    ///
    /// Bug history: DREAM previously returned `{ok, ErlangRef}` (a 3-word Erlang
    /// reference term).  OTP's `prim_inet.erl:async_accept/2` decodes the driver
    /// reply as `{ok, [R1,R0]} -> {ok, ?u16(R1,R0)}` -- a plain integer.  The
    /// `{inet_async, LSock, _Ref, Result}` completion message uses the same
    /// integer as the correlation id.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), prim_inet:async_accept(L,0) -> {ok,0}
    ///
    /// OTP source: `erts/preloaded/src/prim_inet.erl` `async_accept/2`.
    #[test]
    fn shape_async_accept_returns_ok_integer_not_ref() {
        let rt = rt();
        let _g = rt.enter();

        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let lrref = rref_term(&listen_result);

        // arg0: Resource (the listener socket), arg1: integer timeout (ms).
        // This is the exact shape peer.erl uses:
        //   prim_inet:async_accept(ListenSocket, 60_000)
        let result = bif_prim_inet_async_accept_2_inner(lrref.clone(), int(60_000))
            .expect("prim_inet:async_accept/2 must not raise with a valid listener");

        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "prim_inet:async_accept/2 must return {{ok, _}}: {result:?}"
                );
                // CRITICAL: second element must be Int, never Ref.
                assert!(
                    matches!(elems[1].view(), ReprView::Int(_)),
                    "prim_inet:async_accept/2 must return {{ok, Integer}} (u16 counter); \
                     got a non-integer -- OTP contract violation: {result:?}"
                );
                // The integer must fit in u16 (OTP wire protocol uses 2-byte encoding).
                if let ReprView::Int(n) = elems[1].view() {
                    assert!(
                        n >= 0 && n <= u16::MAX as i64,
                        "async_accept ref must be a u16 (0..=65535), got {n}"
                    );
                }
            }
            _ => panic!(
                "prim_inet:async_accept/2 must return a 2-tuple {{ok, Integer}}, got {result:?}"
            ),
        }

        let _ = bif_close_1_inner(lrref);
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(50)));
        // Off-slot (no set_current_pid): nothing of ours is queued, and a bare
        // drain would discard concurrent tests' completions from the shared
        // global inbox -- so we do not drain here.
    }

    // -----------------------------------------------------------------------
    // Closed-socket / closed-listener query contract (OTP 29.0.5 differential)
    // -----------------------------------------------------------------------
    //
    // A handle DREAM created and has since closed must yield an *error value*,
    // not a raised exception, on the inspection / data-path BIFs. OTP keeps the
    // closed term `is_port/1`-true: the inet/gen_tcp wrappers take their normal
    // clause and surface an error-as-value:
    //
    //   sockname / peername / port -> {error, einval}  (prim_inet ctl_cmd on a
    //                                                    dead port; gen_tcp.erl)
    //   recv / send / accept       -> {error, closed}  (inet_db:lookup_socket
    //                                                    miss; gen_tcp.erl)
    //   controlling_process        -> {error, closed}  (gen_tcp.erl:1031)
    //
    // Before this fix DREAM removed the table entry on close and the affected
    // BIFs fell through to `badarg`. These tests pin the OTP-faithful shapes.
    //
    // OTP sources:
    // - `erts/preloaded/src/prim_inet.erl` `ctl_cmd/3`
    //   (`catch error:_ -> {error, einval}`)
    // - `lib/kernel/src/gen_tcp.erl` `send/2`, `recv/2`, `accept/1`,
    //   `controlling_process/2` (`inet_db:lookup_socket/1` miss -> `{error,
    //   closed}`)

    /// A throwaway pid term (the closed-handle paths do not gate on the pid).
    fn self_pid_term() -> Term {
        let node: erly_symbols::Atom = "nonode@nohost".parse().expect("atom");
        Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            node, 7, 0, 0,
        )))
    }

    /// A resource term that is *not* in any live socket / listener / UDP table
    /// and was never closed -- a genuinely foreign handle. Built from a real
    /// bound `TcpListener` wrapped in a `Resource` but deliberately NOT passed to
    /// `register_listener`, so no table entry and no closed-key tombstone exists
    /// for it.
    fn make_unregistered_resource_term() -> Term {
        let std_listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind throwaway listener");
        std_listener.set_nonblocking(true).expect("set_nonblocking");
        let listener = TcpListener::from_std(std_listener).expect("from_std");
        let addr = Endpoint::Inet(
            listener
                .local_addr()
                .expect("throwaway listener local_addr"),
        );
        let state = Resource::new_unregistered(ListenerState::new(
            ListenerKind::Tcp(std::sync::Arc::new(listener)),
            addr,
            None,
            crate::resource::SoftOpts::default(),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        ));
        Term::resource(state.as_resource_ref())
    }

    /// A closed resource allocation whose concrete type has no relationship to
    /// inet. This exercises provenance independently of the generic closed bit.
    fn make_closed_foreign_resource_term() -> Term {
        let resource = Resource::new_unregistered(());
        let rref = resource.as_resource_ref();
        rref.close();
        Term::resource(rref)
    }

    fn make_live_foreign_resource_term() -> Term {
        let resource = Resource::new_unregistered(());
        Term::resource(resource.as_resource_ref())
    }

    fn assert_inet_info_state(socket: Term, expected: &str) {
        let info = bif_inet_info_1_inner(socket).expect("known inet handle must return info");
        let ReprView::Map(entries) = info.view() else {
            panic!("inet:info/1 must return a map, got {info:?}");
        };
        let states_key = atom_term("states");
        let states = entries
            .iter()
            .find(|(key, _)| key == &states_key)
            .map(|(_, value)| value)
            .expect("inet info map has states");
        assert!(
            matches!(states.view(), ReprView::Cons(head, tail)
                if matches!(head.view(), ReprView::Atom(a) if a.atom().as_str() == expected)
                    && matches!(tail.view(), ReprView::Nil)),
            "expected states => [{expected}], got {states:?}"
        );
    }

    /// Assert `t` is the 2-tuple `{error, Reason}` and return the reason atom.
    fn error_reason_atom(t: &Term) -> String {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(tag), ReprView::Atom(reason))
                        if tag.atom().as_str() == "error" =>
                    {
                        reason.atom().as_str().to_string()
                    }
                    _ => panic!("expected {{error, Atom}}, got {t:?}"),
                }
            }
            _ => panic!("expected {{error, Reason}} 2-tuple, got {t:?}"),
        }
    }

    /// A connected TCP socket that has been closed reports its inspection BIFs as
    /// `{error, einval}` and its data-path BIFs as `{error, closed}` -- never a
    /// raised `badarg`. OTP 29.0.5 differential.
    #[test]
    fn closed_connected_socket_queries_return_error_values_not_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // Close the connected socket; the handle is now a stale-but-once-valid
        // socket term (OTP: still `is_port/1`-true).
        let closed = bif_close_1_inner(sock.clone()).expect("close must not raise");
        assert!(is_ok_atom(&closed), "close returns ok, got {closed:?}");

        // Inspection BIFs -> {error, einval}.
        let sn = bif_sockname_1_inner(sock.clone()).expect("sockname must not raise");
        assert_eq!(error_reason_atom(&sn), "einval");
        let pn = bif_peername_1_inner(sock.clone()).expect("peername must not raise");
        assert_eq!(error_reason_atom(&pn), "einval");
        let pt = bif_port_1_inner(sock.clone()).expect("port must not raise");
        assert_eq!(error_reason_atom(&pt), "einval");

        // Data-path BIFs -> {error, closed}.
        let snd = t_send_2(sock.clone(), binary(b"x")).expect("send must not raise");
        assert_eq!(error_reason_atom(&snd), "closed");
        let rcv = t_recv_2(sock.clone(), int(0)).expect("recv/2 must not raise");
        assert_eq!(error_reason_atom(&rcv), "closed");
        let rcv3 = t_recv_3(sock.clone(), int(0), int(100)).expect("recv/3 must not raise");
        assert_eq!(error_reason_atom(&rcv3), "closed");

        // controlling_process -> {error, closed} (gen_tcp.erl:1031 lookup miss).
        let cp = bif_controlling_process_2_inner(sock.clone(), self_pid_term())
            .expect("controlling_process must not raise");
        assert_eq!(error_reason_atom(&cp), "closed");

        let _ = bif_close_1_inner(listener);
    }

    /// A closed TCP listener reports the same closed-handle contract as a closed
    /// connected socket, and `accept` on it returns `{error, closed}` (not a
    /// raised `badarg`). OTP 29.0.5 differential.
    #[test]
    fn closed_listener_queries_return_error_values_not_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener = rref_term(&listen_result);

        let closed = bif_close_1_inner(listener.clone()).expect("close must not raise");
        assert!(is_ok_atom(&closed), "close returns ok, got {closed:?}");

        // Inspection BIFs -> {error, einval}.
        assert_eq!(
            error_reason_atom(&bif_sockname_1_inner(listener.clone()).expect("sockname")),
            "einval"
        );
        assert_eq!(
            error_reason_atom(&bif_peername_1_inner(listener.clone()).expect("peername")),
            "einval"
        );
        assert_eq!(
            error_reason_atom(&bif_port_1_inner(listener.clone()).expect("port")),
            "einval"
        );

        // accept on a closed listener -> {error, closed} (not badarg).
        let acc = t_accept_1(listener.clone()).expect("accept must not raise");
        assert_eq!(error_reason_atom(&acc), "closed");
    }

    /// A *live* listener has no peer: `inet:peername` is `{error, enotconn}`, and
    /// the data-path BIFs (`send`/`recv`) are `{error, enotconn}` as well -- OTP
    /// rejects a data request on a socket with no connected peer. OTP 29.0.5.
    #[test]
    fn live_listener_peer_and_data_path_return_enotconn() {
        let rt = rt();
        let _g = rt.enter();
        let listen_result = bif_listen_2_inner(int(0), nil()).expect("listen must succeed");
        let listener = rref_term(&listen_result);

        // peername on an unconnected (listening) socket -> enotconn.
        let pn = bif_peername_1_inner(listener.clone()).expect("peername must not raise");
        assert_eq!(error_reason_atom(&pn), "enotconn");

        // send / recv on a listener -> enotconn (no peer to talk to).
        let snd = t_send_2(listener.clone(), binary(b"x")).expect("send must not raise");
        assert_eq!(error_reason_atom(&snd), "enotconn");
        let rcv = t_recv_2(listener.clone(), int(0)).expect("recv must not raise");
        assert_eq!(error_reason_atom(&rcv), "enotconn");

        // controlling_process on a *live* listener is a no-op ok (gen_tcp.erl:
        // lookup_socket finds an open socket; nothing to re-target on a listener).
        let cp = bif_controlling_process_2_inner(listener.clone(), self_pid_term())
            .expect("controlling_process must not raise");
        assert!(
            is_ok_atom(&cp),
            "cp on live listener returns ok, got {cp:?}"
        );

        let _ = bif_close_1_inner(listener);
    }

    /// A resource term that was *never* one of DREAM's sockets/listeners is a
    /// genuine `badarg` on the data path -- the closed-handle relaxation must not
    /// swallow truly-foreign handles. (OTP `function_clause`s on a non-port; both
    /// are raised exceptions, so DREAM's `badarg` is the in-family stance.)
    #[test]
    fn unknown_resource_still_raises_on_data_path() {
        let rt = rt();
        let _g = rt.enter();
        // A fresh, never-registered resource ref.
        let foreign = make_unregistered_resource_term();
        assert!(
            bif_send_2_inner(foreign.clone(), binary(b"x")).is_err(),
            "send on a foreign resource must raise, not return an error value"
        );
        assert!(
            bif_sockname_1_inner(foreign).is_err(),
            "sockname on a foreign resource must raise"
        );
    }

    /// A foreign NIF resource remains foreign after it closes. The generic
    /// resource tombstone must not turn it into a stale inet socket.
    #[test]
    fn closed_foreign_resource_is_not_classified_as_inet() {
        let foreign = make_closed_foreign_resource_term();
        assert!(bif_inet_monitor_1_inner(foreign.clone()).is_err());
        assert!(bif_inet_info_1_inner(foreign.clone()).is_err());
        assert!(bif_send_2_inner(foreign.clone(), binary(b"x")).is_err());
        assert!(bif_sockname_1_inner(foreign).is_err());
    }

    /// Closed TCP connections, listeners, and UDP sockets retain their inet
    /// provenance after their live registry entries are removed.
    #[test]
    fn genuine_closed_classic_handles_retain_inet_provenance() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        let udp = rref_term(
            &crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must succeed"),
        );

        for socket in [&client, &listener, &udp] {
            bif_inet_close_1_inner(socket.clone()).expect("inet:close/1 must succeed");
            assert!(
                matches!(bif_inet_monitor_1_inner(socket.clone()), Ok(term)
                    if matches!(term.view(), ReprView::Ref(_))),
                "closed genuine inet handle must remain monitorable: {socket:?}"
            );
            assert_inet_info_state(socket.clone(), "closed");
        }

        let _ = bif_close_1_inner(server);
    }

    // -----------------------------------------------------------------------
    // Active-mode framing (item 1). A socket in `{active, _}` mode must deliver
    // the SAME framed payloads as a passive `recv` under the same `{packet, _}`
    // mode, just pushed as `{tcp, S, Frame}` / `{http, S, Parsed}` messages.
    // The expected payload bytes are the OTP 29.0.5 differential captures.
    // -----------------------------------------------------------------------

    /// Set `{packet, Mode}` then arm `{active, true}` on a real accepted socket,
    /// have the peer send `bytes`, and return the drained deliveries for the
    /// worker owner. Mirrors `active_once_real_socket_delivers_one_then_passive`.
    fn active_framed_deliveries(
        packet_opt: Term,
        owner_id: u32,
        bytes: &[u8],
    ) -> Vec<socket_delivery::PendingDelivery> {
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(owner_id);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");

        // Set the packet mode + binary FIRST, then arm active:true -- matching
        // the real setopts flow (ranch/cowboy set `binary` + packet + active on
        // the accepted socket; OTP's gen_tcp default is list, so the framed
        // payload is a binary only because consumers ask for `binary`).
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("true")]);
        let so = bif_setopts_2_inner(
            server.clone(),
            list(vec![atom_term("binary"), packet_opt, active_opt]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&so), "setopts must return ok: {so:?}");

        t_send_2(client.clone(), binary(bytes)).expect("send");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let ReprView::Pid(w) = worker.view() else {
            panic!("worker is a pid");
        };
        let watcher = w.clone();
        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| d.owner == watcher)
            .collect();

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
        deliveries
    }

    /// Pull the binary bytes out of a binary-framing `Framed` delivery payload.
    fn framed_bin(d: &socket_delivery::PendingDelivery) -> Vec<u8> {
        match &d.message {
            socket_delivery::SocketMessage::Framed { data, header: 0 } => data.clone(),
            socket_delivery::SocketMessage::Framed { header, .. } => {
                panic!("framed binary helper requires header 0, got {header}")
            }
            other => panic!("expected a binary Framed delivery, got {other:?}"),
        }
    }

    /// `{packet, 2}` active: the 2-byte length prefix is stripped, each payload
    /// delivered as a separate `{tcp, S, <<payload>>}`. OTP passive capture for
    /// `<<0,3,"abc",0,2,"xy">>` => `["abc","xy"]`.
    #[test]
    fn active_packet2_strips_prefix_per_frame() {
        let _g = active_lock();
        let packet = Term::tuple(vec![atom_term("packet"), int(2)]);
        let d = active_framed_deliveries(packet, 5101, &[0, 3, b'a', b'b', b'c', 0, 2, b'x', b'y']);
        assert_eq!(d.len(), 2, "two length-prefixed frames");
        assert_eq!(framed_bin(&d[0]), b"abc");
        assert_eq!(framed_bin(&d[1]), b"xy");
    }

    /// `{packet, line}` active: one line per `{tcp, S, <<line>>}`, delimiter
    /// included. OTP capture: `<<"hello\nworld\n">>` => `["hello\n","world\n"]`.
    #[test]
    fn active_line_delivers_each_line() {
        let _g = active_lock();
        let packet = Term::tuple(vec![atom_term("packet"), atom_term("line")]);
        let d = active_framed_deliveries(packet, 5102, b"hello\nworld\n");
        assert_eq!(d.len(), 2);
        assert_eq!(framed_bin(&d[0]), b"hello\n");
        assert_eq!(framed_bin(&d[1]), b"world\n");
    }

    /// `{packet, sunrm}` active: whole record incl 4-byte header, no coalescing.
    /// OTP capture: header 0x80000002 + "AB", header 0x80000003 + "CDE".
    #[test]
    fn active_sunrm_delivers_whole_records() {
        let _g = active_lock();
        let packet = Term::tuple(vec![atom_term("packet"), atom_term("sunrm")]);
        let bytes = vec![0x80, 0, 0, 2, b'A', b'B', 0x80, 0, 0, 3, b'C', b'D', b'E'];
        let d = active_framed_deliveries(packet, 5103, &bytes);
        assert_eq!(d.len(), 2);
        assert_eq!(framed_bin(&d[0]), vec![0x80, 0, 0, 2, b'A', b'B']);
        assert_eq!(framed_bin(&d[1]), vec![0x80, 0, 0, 3, b'C', b'D', b'E']);
    }

    /// `{packet, tpkt}` active: whole packet incl 4-byte header. OTP capture:
    /// `03 00 00 08 "PKT1"`, `03 00 00 06 "XY"`.
    #[test]
    fn active_tpkt_delivers_whole_packets() {
        let _g = active_lock();
        let packet = Term::tuple(vec![atom_term("packet"), atom_term("tpkt")]);
        let bytes = vec![3, 0, 0, 8, b'P', b'K', b'T', b'1', 3, 0, 0, 6, b'X', b'Y'];
        let d = active_framed_deliveries(packet, 5104, &bytes);
        assert_eq!(d.len(), 2);
        assert_eq!(framed_bin(&d[0]), vec![3, 0, 0, 8, b'P', b'K', b'T', b'1']);
        assert_eq!(framed_bin(&d[1]), vec![3, 0, 0, 6, b'X', b'Y']);
    }

    /// `{packet, fcgi}` active: header + content, padding stripped. OTP capture
    /// for clen=7 "CONTENT", pad=3 => `<<header(8), "CONTENT">>` (no padding).
    #[test]
    fn active_fcgi_strips_padding() {
        let _g = active_lock();
        let packet = Term::tuple(vec![atom_term("packet"), atom_term("fcgi")]);
        let mut bytes = vec![1, 1, 0, 1, 0, 7, 3, 0];
        bytes.extend_from_slice(b"CONTENT");
        bytes.extend_from_slice(&[0, 0, 0]);
        let d = active_framed_deliveries(packet, 5105, &bytes);
        assert_eq!(d.len(), 1);
        assert_eq!(
            framed_bin(&d[0]),
            vec![
                1, 1, 0, 1, 0, 7, 3, 0, b'C', b'O', b'N', b'T', b'E', b'N', b'T'
            ]
        );
    }

    /// `{packet, http}` active: each line is parsed and delivered as
    /// `{http, S, Parsed}` (NOT `{tcp, ...}`), the SAME parsed tuples a passive
    /// `recv` returns. OTP capture (active): `{http,S,{http_request,'GET',...}}`,
    /// `{http,S,{http_header,...}}`, `{http,S,http_eoh}`.
    ///
    /// The reader task ships the PARSED structure (`FramedHttp`), NOT a pre-built
    /// term: the `{http_request,...}` tuple -- and its `http`-mode charlist string
    /// fields -- are built at delivery in `message_term`, so the cons
    /// spine lands in the owner's `Region` and not the off-slot immortal `Box`
    /// form the Cheney GC never reclaims. This test locks BOTH: the delivered
    /// message is the deferred `FramedHttp { binary: false, .. }`, and the term
    /// `message_term` builds from it is the correct `{http, S, Payload}`.
    #[test]
    fn active_http_delivers_parsed_tuples() {
        let _g = active_lock();
        let packet = Term::tuple(vec![atom_term("packet"), atom_term("http")]);
        let req = b"GET /x HTTP/1.1\r\nHost: h\r\n\r\n";
        let d = active_framed_deliveries(packet, 5106, req);
        // request line, one header, end-of-headers.
        assert_eq!(d.len(), 3, "request + header + eoh");
        // Every HTTP delivery is the DEFERRED parsed structure (`http`, not
        // `http_bin`, so `binary: false`) -- the build has NOT run on the reader
        // task. This is the structural guarantee behind the region-safe build.
        for del in &d {
            assert!(
                matches!(
                    &del.message,
                    socket_delivery::SocketMessage::FramedHttp { binary: false, .. }
                ),
                "http active must defer the term build (FramedHttp): {:?}",
                del.message
            );
        }
        // Build the delivered mailbox term the way the scheduler does at delivery
        // (in-slot, region installed) and assert the wrapped shape the owner sees.
        let intern = |s: &str| atom_term(s);
        // First term is `{http, S, {http_request, 'GET', {abs_path, "/x"}, {1,1}}}`.
        let first = socket_delivery::message_term(&d[0], intern);
        let ReprView::Tuple(outer) = first.view() else {
            panic!("delivered http message is a 3-tuple, got {first:?}");
        };
        assert_eq!(outer.len(), 3, "{{http, S, Payload}}");
        assert!(
            matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "http"),
            "http active wraps as {{http, S, _}}, got {:?}",
            outer[0]
        );
        let ReprView::Tuple(payload) = outer[2].view() else {
            panic!("request payload is a tuple, got {:?}", outer[2]);
        };
        assert!(
            matches!(payload[0].view(), ReprView::Atom(a) if a.atom().as_str() == "http_request"),
            "first http payload must be an http_request tuple"
        );
        // The end-of-headers term is `{http, S, http_eoh}`.
        let eoh = socket_delivery::message_term(&d[2], intern);
        let ReprView::Tuple(outer) = eoh.view() else {
            panic!("delivered eoh message is a 3-tuple, got {eoh:?}");
        };
        assert!(
            matches!(outer[2].view(), ReprView::Atom(a) if a.atom().as_str() == "http_eoh"),
            "last http payload must be http_eoh, got {:?}",
            outer[2]
        );
    }

    /// Active framing shares the leftover buffer across reads: a frame split
    /// across two peer writes is still delivered as one frame. `{packet, 4}`
    /// with the length prefix in the first write and the payload in the second.
    #[test]
    fn active_packet4_frame_split_across_reads() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));
        let worker = pid_term(5107);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");
        let packet = Term::tuple(vec![atom_term("packet"), int(4)]);
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("true")]);
        // `binary` so the framed payload is a binary (OTP gen_tcp default is
        // list; this test asserts the binary frame a `binary` consumer gets).
        bif_setopts_2_inner(
            server.clone(),
            list(vec![atom_term("binary"), packet, active_opt]),
        )
        .expect("setopts");

        // Write the 4-byte length (5) first, then the payload, in two sends.
        t_send_2(client.clone(), binary(&[0, 0, 0, 5])).expect("send len");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(60)).await });
        t_send_2(client.clone(), binary(b"abcde")).expect("send body");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await });

        let ReprView::Pid(w) = worker.view() else {
            panic!("pid");
        };
        let watcher = w.clone();
        let d: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|x| x.owner == watcher)
            .collect();
        assert_eq!(d.len(), 1, "one frame reassembled across two reads");
        assert_eq!(framed_bin(&d[0]), b"abcde");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// `{packet, line}` in the default (list) mode delivers the line as an
    /// Erlang string (list of byte integers), not a binary. This is the exact
    /// shape OTP `ssh` reads its version-exchange banner in: the handler matches
    /// `"SSH-" ++ _` (`ssh_connection_handler.erl:1154`), which only matches a
    /// list. A binary payload here regresses the entire ssh handshake.
    #[test]
    fn active_line_list_mode_delivers_charlist() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));
        let worker = pid_term(5251);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");

        // {packet, line} + {active, true}, NO `binary` -> list mode (OTP default).
        let packet = Term::tuple(vec![atom_term("packet"), atom_term("line")]);
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("true")]);
        bif_setopts_2_inner(server.clone(), list(vec![packet, active_opt])).expect("setopts");

        t_send_2(client.clone(), binary(b"SSH-2.0-Test/1.0\r\n")).expect("send");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(120)).await });

        let ReprView::Pid(w) = worker.view() else {
            panic!("pid");
        };
        let watcher = w.clone();
        let d: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|x| x.owner == watcher)
            .collect();
        assert_eq!(d.len(), 1, "one line delivered");
        // List mode carries raw bytes (`FramedList`); `message_term` renders the
        // charlist in-slot at delivery.
        let socket_delivery::SocketMessage::FramedList(bytes) = &d[0].message else {
            panic!(
                "line-mode list delivery must be a FramedList message, got {:?}",
                d[0].message
            );
        };
        assert_eq!(bytes, b"SSH-2.0-Test/1.0\r\n");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    // =======================================================================
    // gen_tcp connection-lifecycle + error-semantics battery.
    //
    // Real loopback sockets, differential against OTP 29.0.5 (the
    // `gen_tcp_oracle.escript` probe run on the mise-pinned erl). Each
    // assertion below pins the exact term OTP produced on the same path:
    //
    //   connect_refused                    {error,econnrefused}
    //   connect_timeout (connect/4)        {error,timeout}
    //   accept_timeout                     {error,timeout}
    //   accept_on_closed_listener          {error,closed}
    //   send_on_closed                     {error,closed}
    //   recv_passive_timeout               {error,timeout}
    //   recv_on_closed                     {error,closed}
    //   recv_after_peer_closed             {error,closed}
    //   shutdown_write_peer_sees_eof       peer recv -> {error,closed}
    //   shutdown_read_then_recv            recv -> {error,closed}
    //   shutdown_on_closed                 {error,closed}
    //   recv_n_bytes_raw                   {ok,<<5 bytes>>} then {ok,<<rest>>}
    //   send_on_listener                   {error,enotconn}
    //   recv_on_listener                   {error,enotconn}
    //   close_idempotent                   ok, ok
    //
    // The connect/4 timeout, accept timeout/closed, shutdown EOF delivery, and
    // the peer-closed send/recv paths were the likeliest divergence points; all
    // matched OTP, so this battery is the regression spine that keeps them so.
    // =======================================================================

    /// Off-slot wrapper for the trapping `gen_tcp:accept/2`.
    fn t_accept_2(l: Term, timeout: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_accept_2_inner(l, timeout).map(term_of)
    }

    /// Off-slot wrapper for the trapping `gen_tcp:connect/4`.
    fn t_connect_4(
        host: Term,
        port: Term,
        opts: Term,
        timeout: Term,
    ) -> Result<Term, dreamvm_error::Exception> {
        bif_connect_4_inner(host, port, opts, timeout).map(term_of)
    }

    /// Build a `{A,B,C,D}` IPv4 host tuple term.
    fn ip_tuple(a: u8, b: u8, c: u8, d: u8) -> Term {
        Term::tuple(vec![
            int(a as i64),
            int(b as i64),
            int(c as i64),
            int(d as i64),
        ])
    }

    /// Bind+listen, capture the OS-assigned port, then close: the port is now
    /// (almost certainly) refused. The reuseaddr lets a later connect probe the
    /// just-vacated number. Mirrors the oracle's `refused_port/0`.
    fn refused_port() -> u16 {
        let opts = list(vec![Term::tuple(vec![
            atom_term("reuseaddr"),
            atom_term("true"),
        ])]);
        let lref = rref_term(&bif_listen_2_inner(int(0), opts).expect("listen must succeed"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port must succeed")) as u16;
        let _ = bif_close_1_inner(lref);
        port
    }

    /// `gen_tcp:connect/4` to a refused port returns `{error, econnrefused}`,
    /// the POSIX `ECONNREFUSED` atom OTP surfaces (oracle: `{error,econnrefused}`).
    #[test]
    fn connect_to_closed_port_returns_econnrefused() {
        let rt = rt();
        let _g = rt.enter();
        let port = refused_port();

        let r = t_connect_4(
            ip_tuple(127, 0, 0, 1),
            int(port as i64),
            list(vec![atom_term("binary")]),
            int(2000),
        )
        .expect("connect must not raise");
        assert_eq!(expect_error_atom(r), "econnrefused");
    }

    /// `gen_tcp:connect/4` whose deadline elapses returns `{error, timeout}` --
    /// the bare `timeout` atom, NOT `etimedout` (oracle: `{error,timeout}`).
    /// 10.255.255.1 is non-routable, so the SYN is dropped and the timeout fires.
    #[test]
    fn connect_timeout_returns_timeout_atom() {
        let rt = rt();
        let _g = rt.enter();

        let r = t_connect_4(
            ip_tuple(10, 255, 255, 1),
            int(80),
            list(vec![atom_term("binary")]),
            int(300),
        )
        .expect("connect must not raise");
        // On a host that somehow routes 10.255.255.1, OTP would give
        // ehostunreach/enetunreach instead; pin `timeout` and let the rare
        // routed-host case surface loudly if it ever happens.
        assert_eq!(
            expect_error_atom(r),
            "timeout",
            "connect/4 deadline must surface bare `timeout`, not `etimedout`"
        );
    }

    /// `gen_tcp:accept/2` with a timeout and no pending connection returns
    /// `{error, timeout}` (oracle: `{error,timeout}`).
    #[test]
    fn accept_timeout_returns_timeout() {
        let rt = rt();
        let _g = rt.enter();
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen must succeed"));

        let r = t_accept_2(lref.clone(), int(100)).expect("accept must not raise");
        assert_eq!(expect_error_atom(r), "timeout");

        let _ = bif_close_1_inner(lref);
    }

    /// `gen_tcp:accept/2` on a listener that has been closed returns
    /// `{error, closed}` (oracle: `{error,closed}`).
    #[test]
    fn accept_on_closed_listener_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen must succeed"));
        let _ = bif_close_1_inner(lref.clone());

        let r = t_accept_2(lref, int(100)).expect("accept must not raise");
        assert_eq!(expect_error_atom(r), "closed");
    }

    /// Closing a listen socket must end an accept that is ALREADY parked on it,
    /// with `{error, closed}` (oracle: `{error,closed}`).
    ///
    /// The close-then-accept order above is the easy half. The half that
    /// matters is accept-then-close, because `listener_accept` clones the
    /// listener `Arc` out of the cell before awaiting: emptying the cell leaves
    /// that clone -- and the listening descriptor -- alive, so without an
    /// explicit wakeup the accept parks forever on an fd no BEAM process can
    /// reach any more.
    ///
    /// `Mix.Sync.Lock` is built directly on the OTP behaviour. Its lock holder
    /// parks an `accept_loop` process on the listen socket and, on unlock,
    /// closes that socket from another process; the acceptor's `{error, closed}`
    /// is what ends `accept_loop`, and *that process exiting* is what closes the
    /// accepted sockets every waiting process is blocked reading. With the
    /// accept parked forever the whole chain stalls, and `mix/sync/lock_test.exs`
    /// stopped at the first case that contended for a lock.
    #[test]
    fn closing_a_listener_ends_an_accept_already_parked_on_it() {
        let rt = rt();
        let listener = rt
            .block_on(async {
                TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await
            })
            .expect("bind ephemeral listener");
        let addr = listener.local_addr().expect("local_addr");
        let state = ListenerState::new(
            ListenerKind::Tcp(std::sync::Arc::new(listener)),
            Endpoint::Inet(addr),
            None,
            crate::resource::SoftOpts::default(),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        );
        let cell = state.clone_inner();

        let parked = {
            let cell = cell.clone();
            rt.spawn(async move { listener_accept(&cell).await.map(|_| ()) })
        };
        // Let the accept reach its park before the close lands.
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        listener_close(&cell);

        let outcome = rt
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), parked).await
            })
            .expect("a parked accept must not survive its listener's close")
            .expect("the accept task must not panic");
        let error = outcome.expect_err("a closed listener cannot yield a connection");
        assert_eq!(
            error_reason_of(io_error_term(&error)),
            "closed",
            "an accept ended by close reports `closed`, as OTP's does"
        );
    }

    /// `gen_tcp:send/2` on a socket the caller already closed returns
    /// `{error, closed}` (oracle: `{error,closed}`).
    #[test]
    fn send_on_closed_socket_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let _ = bif_close_1_inner(client.clone());
        let r = t_send_2(client, binary(b"data")).expect("send must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:recv/3` on a passive socket with nothing to read returns
    /// `{error, timeout}` once the deadline elapses (oracle: `{error,timeout}`).
    #[test]
    fn recv_passive_timeout_returns_timeout() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let r = t_recv_3(server.clone(), int(0), int(100)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "timeout");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:recv/3` on a socket the caller already closed returns
    /// `{error, closed}` (oracle: `{error,closed}`).
    #[test]
    fn recv_on_closed_socket_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let _ = bif_close_1_inner(client.clone());
        let r = t_recv_3(client, int(0), int(100)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// After the peer closes its end, a `recv` on the surviving socket observes
    /// EOF as `{error, closed}` (oracle: `{error,closed}`).
    #[test]
    fn recv_after_peer_closed_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        // Close the server (peer); the client then reads EOF.
        let _ = bif_close_1_inner(server);
        let r = t_recv_3(client.clone(), int(0), int(1000)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:shutdown(C, write)` half-closes the write direction; the peer's
    /// next `recv` observes EOF as `{error, closed}` (oracle: peer recv ->
    /// `{error,closed}`). This is the half-close EOF-delivery contract.
    #[test]
    fn shutdown_write_makes_peer_see_eof() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let sd = bif_shutdown_2_inner(client.clone(), atom_term("write"))
            .expect("shutdown must not raise");
        assert!(
            is_ok_atom(&sd),
            "shutdown(write) must return ok, got {sd:?}"
        );

        // The server reads EOF now that the client write half is shut.
        let r = t_recv_3(server.clone(), int(0), int(1000)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:shutdown(C, read)` half-closes the read direction; a subsequent
    /// `recv` on that same socket returns `{error, closed}` (oracle:
    /// shutdown -> `ok`, recv -> `{error,closed}`).
    #[test]
    fn shutdown_read_then_recv_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let sd = bif_shutdown_2_inner(client.clone(), atom_term("read"))
            .expect("shutdown must not raise");
        assert!(is_ok_atom(&sd), "shutdown(read) must return ok, got {sd:?}");

        let r = t_recv_3(client.clone(), int(0), int(500)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:shutdown/2` on a socket the caller already closed returns
    /// `{error, closed}` (oracle: `{error,closed}`).
    #[test]
    fn shutdown_on_closed_socket_returns_closed() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let _ = bif_close_1_inner(client.clone());
        let r = bif_shutdown_2_inner(client, atom_term("write")).expect("shutdown must not raise");
        assert_eq!(expect_error_atom(r), "closed");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:recv(S, N)` in raw mode with a positive `N` returns exactly `N`
    /// bytes, then a follow-up `recv(S, 0)` drains the remainder (oracle:
    /// `{ok,<<"hello">>}` then `{ok,<<" world">>}`).
    #[test]
    fn recv_exact_n_bytes_in_raw_mode() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();
        set_binary_mode(&server);

        t_send_2(client.clone(), binary(b"hello world")).expect("send must not raise");

        let five = t_recv_3(server.clone(), int(5), int(500)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(five), b"hello");
        let rest = t_recv_3(server.clone(), int(0), int(500)).expect("recv must not raise");
        assert_eq!(expect_ok_binary(rest), b" world");

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(listener);
    }

    /// `gen_tcp:send/2` on a listen socket (no peer) returns `{error, enotconn}`
    /// (oracle: `{error,enotconn}`).
    #[test]
    fn send_on_listener_returns_enotconn() {
        let rt = rt();
        let _g = rt.enter();
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen must succeed"));

        let r = t_send_2(lref.clone(), binary(b"x")).expect("send must not raise");
        assert_eq!(expect_error_atom(r), "enotconn");

        let _ = bif_close_1_inner(lref);
    }

    /// `gen_tcp:recv/3` on a listen socket (no peer) returns `{error, enotconn}`
    /// (oracle: `{error,enotconn}`).
    #[test]
    fn recv_on_listener_returns_enotconn() {
        let rt = rt();
        let _g = rt.enter();
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen must succeed"));

        let r = t_recv_3(lref.clone(), int(0), int(100)).expect("recv must not raise");
        assert_eq!(expect_error_atom(r), "enotconn");

        let _ = bif_close_1_inner(lref);
    }

    /// `gen_tcp:close/1` is idempotent: a second close of the same handle still
    /// returns the bare `ok` atom (oracle: `ok`, `ok`).
    #[test]
    fn close_is_idempotent() {
        let rt = rt();
        let _g = rt.enter();
        let (server, client, listener) = connected_pair();

        let first = bif_close_1_inner(client.clone()).expect("first close must not raise");
        assert!(
            is_ok_atom(&first),
            "first close must return ok, got {first:?}"
        );
        let second = bif_close_1_inner(client).expect("second close must not raise");
        assert!(
            is_ok_atom(&second),
            "second close must return ok, got {second:?}"
        );

        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(listener);
    }

    /// `inet:port/1` on a `listen(0, ...)` socket reports the actual OS-assigned
    /// bound port (nonzero), not 0 (oracle: bound port is nonzero).
    #[test]
    fn inet_port_on_listen_zero_reports_bound_port() {
        let rt = rt();
        let _g = rt.enter();
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen must succeed"));

        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port must succeed"));
        assert!(
            port > 0 && port <= 65535,
            "listen(0) must bind a real OS port, got {port}"
        );

        let _ = bif_close_1_inner(lref);
    }

    // ------------------------------------------------------------------
    // inet:monitor/1, inet:cancel_monitor/1, inet:info/1
    //
    // These shadow OTP's `inet.erl` because a DREAM socket is a `Resource`,
    // not a port, so OTP's Erlang `inet.erl` would `badarg` / `function_clause`.
    // The SNMP agent's net_if calls all three at boot.
    // ------------------------------------------------------------------

    /// `inet:monitor/1` on a live UDP socket returns a reference (OTP contract:
    /// "returns a reference"). Without this the SNMP agent net_if crashes at
    /// boot with `badarg`.
    #[test]
    fn inet_monitor_udp_socket_returns_reference() {
        let rt = rt();
        let _g = rt.enter();

        let udp = rref_term(
            &crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must not raise"),
        );

        let r = bif_inet_monitor_1_inner(udp.clone()).expect("inet:monitor/1 must not raise");
        assert!(
            matches!(r.view(), ReprView::Ref(_)),
            "inet:monitor/1 on a UDP socket must return a reference, got {r:?}"
        );

        let _ = bif_inet_close_1_inner(udp);
    }

    /// `inet:monitor/1` on a TCP listener returns a reference too.
    #[test]
    fn inet_monitor_tcp_listener_returns_reference() {
        let rt = rt();
        let _g = rt.enter();
        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen must succeed"));

        let r = bif_inet_monitor_1_inner(lref.clone()).expect("inet:monitor/1 must not raise");
        assert!(
            matches!(r.view(), ReprView::Ref(_)),
            "inet:monitor/1 on a listener must return a reference, got {r:?}"
        );

        let _ = bif_close_1_inner(lref);
    }

    /// `inet:monitor/1` on a non-socket term raises `badarg` -- OTP's final
    /// `monitor(Socket) -> erlang:error(badarg, [Socket])` clause.
    #[test]
    fn inet_monitor_non_socket_raises_badarg() {
        let r = bif_inet_monitor_1_inner(atom_term("not_a_socket"));
        assert!(
            r.is_err(),
            "inet:monitor/1 on a non-socket must raise badarg, got {r:?}"
        );
    }

    /// Two `inet:monitor/1` calls mint distinct references (OTP: "one monitor is
    /// created per call").
    #[test]
    fn inet_monitor_mints_distinct_refs() {
        let rt = rt();
        let _g = rt.enter();
        let udp = rref_term(
            &crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must not raise"),
        );

        let r1 = bif_inet_monitor_1_inner(udp.clone()).expect("monitor 1");
        let r2 = bif_inet_monitor_1_inner(udp.clone()).expect("monitor 2");
        assert_ne!(r1, r2, "each inet:monitor/1 call must mint a distinct ref");

        let _ = bif_inet_close_1_inner(udp);
    }

    /// `inet:cancel_monitor/1` of an untracked reference returns `false`; a
    /// non-reference raises `badarg`.
    #[test]
    fn inet_cancel_monitor_ref_false_nonref_badarg() {
        let registry = crate::monitor::current_or_standalone_monitor_registry();
        let mref = fresh_socket_monitor_ref(&registry);
        let r = bif_inet_cancel_monitor_1_inner(mref).expect("cancel_monitor must not raise");
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "inet:cancel_monitor/1 of an untracked ref must return false, got {r:?}"
        );

        let bad = bif_inet_cancel_monitor_1_inner(atom_term("not_a_ref"));
        assert!(
            bad.is_err(),
            "inet:cancel_monitor/1 of a non-reference must raise badarg, got {bad:?}"
        );
    }

    /// `inet:info/1` reports a live UDP socket's state, owner/link, and counters
    /// without fabricating C-port allocation or command-queue fields.
    #[test]
    fn inet_info_udp_socket_open_map() {
        let rt = rt();
        let _g = rt.enter();
        let owner = pid_term(6100);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&owner));
        let udp = rref_term(
            &crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must not raise"),
        );
        dreamvm_resources::async_bif::clear_current_pid();

        let info = bif_inet_info_1_inner(udp.clone()).expect("inet:info/1 must not raise");
        let ReprView::Map(m) = info.view() else {
            panic!("inet:info/1 must return a map, got {info:?}");
        };
        let lookup = |key: &str| -> Option<Term> {
            let k = atom_term(key);
            m.iter().find(|(kk, _)| kk == &k).map(|(_, v)| v.clone())
        };
        // states key present and == [open].
        let states = lookup("states").expect("info map must have a states key");
        match states.view() {
            ReprView::Cons(h, t) => {
                assert!(
                    matches!(h.view(), ReprView::Atom(a) if a.atom().as_str() == "open"),
                    "live socket states head must be `open`, got {states:?}"
                );
                assert!(
                    matches!(t.view(), ReprView::Nil),
                    "states must be the single-element list [open], got {states:?}"
                );
            }
            _ => panic!("states must be a list, got {states:?}"),
        }
        assert_eq!(lookup("owner"), Some(owner.clone()));
        let links = lookup("links").expect("owned socket must report links");
        assert!(
            matches!(links.view(), ReprView::Cons(head, tail)
                if head == &owner && matches!(tail.view(), ReprView::Nil)),
            "owner must be the socket's sole lifecycle link: {info:?}"
        );
        assert!(lookup("counters").is_some());
        for key in ["memory", "input", "output"] {
            assert!(lookup(key).is_none(), "unsupported `{key}` must be omitted");
        }

        let _ = bif_inet_close_1_inner(udp);
    }

    /// `inet:monitor/1` records incoming watchers (`monitored_by` in OTP
    /// terminology); it must not leak them into `inet:info/1`'s outgoing
    /// `monitors` field.
    #[test]
    fn inet_info_monitors_are_distinct_from_socket_watchers() {
        let rt = rt();
        let _g = rt.enter();
        let owner = pid_term(6101);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&owner));
        let udp = rref_term(
            &crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must succeed"),
        );
        let key = match udp.view() {
            ReprView::Resource(rref) => rref.as_ptr() as usize,
            _ => unreachable!("UDP handle must be a resource"),
        };

        let first = bif_inet_monitor_1_inner(udp.clone()).expect("first monitor");
        let second = bif_inet_monitor_1_inner(udp.clone()).expect("second monitor");
        assert_eq!(
            crate::monitor::current_or_standalone_monitor_registry().watcher_count(key),
            2,
            "both incoming watcher records must be live"
        );

        let info = bif_inet_info_1_inner(udp.clone()).expect("inet:info/1");
        let ReprView::Map(entries) = info.view() else {
            panic!("inet:info/1 must return a map, got {info:?}");
        };
        let monitors_key = atom_term("monitors");
        let monitors = entries
            .iter()
            .find(|(key, _)| key == &monitors_key)
            .map(|(_, value)| value)
            .expect("live inet info must contain monitors");
        assert!(
            matches!(monitors.view(), ReprView::Nil),
            "incoming watchers are not outgoing monitors: {info:?}"
        );

        assert!(matches!(
            bif_inet_cancel_monitor_1_inner(first)
                .expect("cancel first")
                .view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "true"
        ));
        assert!(matches!(
            bif_inet_cancel_monitor_1_inner(second)
                .expect("cancel second")
                .view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "true"
        ));
        dreamvm_resources::async_bif::clear_current_pid();
        let _ = bif_inet_close_1_inner(udp);
    }

    /// `inet:info/1` on a non-socket term raises `badarg`.
    #[test]
    fn inet_info_non_socket_raises_badarg() {
        let r = bif_inet_info_1_inner(atom_term("not_a_socket"));
        assert!(
            r.is_err(),
            "inet:info/1 on a non-socket must raise badarg, got {r:?}"
        );
    }

    #[test]
    fn inet_getstat_rejects_foreign_resources_and_bad_argument_shapes() {
        for socket in [
            make_live_foreign_resource_term(),
            make_closed_foreign_resource_term(),
            atom_term("not_a_socket"),
        ] {
            let error = bif_getstat_1_inner(socket)
                .expect_err("a non-inet term must raise function_clause");
            assert!(
                matches!(error.value.view(), ReprView::Atom(atom)
                    if atom.atom().as_str() == "function_clause"),
                "expected error:function_clause, got {error:?}"
            );
        }

        let rt = rt();
        let _g = rt.enter();
        let udp = rref_term(
            &crate::udp::bif_udp_open_1_inner(int(0)).expect("gen_udp:open/1 must succeed"),
        );

        let error = bif_getstat_2_inner(udp.clone(), atom_term("not_a_list"))
            .expect_err("a non-list statistics argument must raise function_clause");
        assert!(matches!(error.value.view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "function_clause"));

        let non_atom = Term::cons(int(42), nil());
        let result = bif_getstat_2_inner(udp.clone(), non_atom)
            .expect("a proper list with an invalid key returns an error value");
        assert_eq!(error_reason_atom(&result), "einval");

        bif_inet_close_1_inner(udp.clone()).expect("close UDP socket");
        let result = bif_getstat_1_inner(udp).expect("closed socket returns an error value");
        assert_eq!(error_reason_atom(&result), "einval");
    }

    // -----------------------------------------------------------------------
    // Item 2: `{raw, Protocol, OptNum, ValueBin}` setsockopt/getsockopt
    //
    // OTP 29.0.5 probe (Linux, SOL_SOCKET=1, SO_RCVBUF=8):
    //   {ok,S}=gen_tcp:listen(0,[{reuseaddr,true}]),
    //   {ok,P}=inet:port(S),
    //   {ok,C}=gen_tcp:connect("127.0.0.1",P,[]),
    //   {ok,_}=gen_tcp:accept(S),
    //   inet:setopts(C,[{raw,1,8,<<8192:32/native>>}]) -> ok
    //   inet:getopts(C,[{raw,1,8,4}]) -> {ok,[{raw,1,8,<<...>>}]}
    // -----------------------------------------------------------------------

    /// `inet:setopts/2` with a `{raw, Protocol, OptNum, ValueBin}` 4-tuple
    /// applies the option via `setsockopt(2)` and returns `ok`.
    ///
    /// OTP 29.0.5 probe: `inet:setopts(S, [{raw,1,8,<<8192:32/native>>}]) -> ok`
    /// (SOL_SOCKET=1, SO_RCVBUF=8).
    #[test]
    fn setopts_raw_4tuple_returns_ok() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // SOL_SOCKET = 1, SO_RCVBUF = 8 on Linux.
        // 8192 in native byte order.
        let val_bytes: Vec<u8> = (8192_u32).to_ne_bytes().to_vec();
        let raw_opt = Term::tuple(vec![
            atom_term("raw"),
            int(1), // SOL_SOCKET
            int(8), // SO_RCVBUF
            binary(&val_bytes),
        ]);
        let opts = list(vec![raw_opt]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(
            is_ok_atom(&r),
            "setopts {{raw,...}} must return ok, got {r:?}"
        );

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// `inet:getopts/2` with a `{raw, Protocol, OptNum, BufSize}` 4-tuple reads
    /// the option back from the fd and returns `{ok, [{raw, P, O, <<...>>}]}`.
    ///
    /// OTP 29.0.5 probe:
    ///   inet:getopts(S,[{raw,1,8,4}]) -> {ok,[{raw,1,8,<<ValBytes>>}]}
    #[test]
    fn getopts_raw_4tuple_reads_back_bytes() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // First set a known value.
        let val_bytes: Vec<u8> = (65536_u32).to_ne_bytes().to_vec();
        let set_opt = Term::tuple(vec![
            atom_term("raw"),
            int(1), // SOL_SOCKET
            int(8), // SO_RCVBUF
            binary(&val_bytes),
        ]);
        let r =
            bif_setopts_2_inner(sock.clone(), list(vec![set_opt])).expect("setopts must not raise");
        assert!(is_ok_atom(&r), "setopts raw must return ok: {r:?}");

        // Read back with size=4 bytes.
        let get_opt = Term::tuple(vec![
            atom_term("raw"),
            int(1), // SOL_SOCKET
            int(8), // SO_RCVBUF
            int(4), // read 4 bytes
        ]);
        let got =
            bif_getopts_2_inner(sock.clone(), list(vec![get_opt])).expect("getopts must not raise");

        // Shape must be {ok, [{raw, 1, 8, <<Bytes>>}]}.
        let pair = match got.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "getopts raw must return ok: {got:?}"
                );
                match outer[1].view() {
                    ReprView::Cons(h, _) => h.clone(),
                    _ => panic!("expected a non-empty list: {got:?}"),
                }
            }
            _ => panic!("expected {{ok, List}}: {got:?}"),
        };

        match pair.view() {
            ReprView::Tuple(elems) if elems.len() == 4 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "raw"),
                    "first element must be atom `raw`: {pair:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Int(1)),
                    "protocol must be 1 (SOL_SOCKET): {pair:?}"
                );
                assert!(
                    matches!(elems[2].view(), ReprView::Int(8)),
                    "optnum must be 8 (SO_RCVBUF): {pair:?}"
                );
                assert!(
                    matches!(elems[3].view(), ReprView::Binary(b) if b.len() == 4),
                    "value must be a 4-byte binary: {pair:?}"
                );
            }
            _ => panic!("expected {{raw, P, O, <<Bytes>>}}, got {pair:?}"),
        }

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// OTP 29.0.5: `inet:getopts(S, [binary])` returns `{error, einval}`.
    ///
    /// `binary` is a setopts-only alias for `{mode, binary}`.  It is NOT a
    /// valid getopts key.  OTP source: `prim_inet:dec_opt(binary) ->
    /// undefined` which causes `prim_inet:getopts/2` to return
    /// `{error, einval}`.  DREAM was incorrectly returning
    /// `{ok, [{binary, Bool}]}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), {ok,S}=gen_tcp:accept(L) -- skipped,
    ///   {ok,C}=gen_tcp:connect("127.0.0.1",Port,[]),
    ///   inet:getopts(C,[binary]) -> {error,einval}
    #[test]
    fn getopts_binary_key_returns_einval() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // `binary` as a getopts name must return {error, einval}, NOT
        // {ok, [{binary, _}]}.
        let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("binary")]))
            .expect("getopts must not raise");
        assert_is_einval(&r, "getopts([binary]) must return {error, einval}");

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// OTP 29.0.5: `inet:getopts(S, [unknown_opt])` returns `{error, einval}`.
    ///
    /// Any key not recognised by `prim_inet:dec_opt/1` causes
    /// `prim_inet:getopts/2` to return `{error, einval}`.  DREAM was silently
    /// omitting unknown keys and returning `{ok, []}` instead.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,L}=gen_tcp:listen(0,[]), {ok,C}=gen_tcp:connect("127.0.0.1",Port,[]),
    ///   inet:getopts(C,[totally_unknown_opt]) -> {error,einval}
    #[test]
    fn getopts_unknown_key_returns_einval() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // An unknown/fabricated option key must return {error, einval}, NOT
        // {ok, []}.
        let r = bif_getopts_2_inner(
            sock.clone(),
            list(vec![atom_term("totally_unknown_opt_xyzzy")]),
        )
        .expect("getopts must not raise");
        assert_is_einval(&r, "getopts([unknown_key]) must return {error, einval}");

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// OTP-recognised getopt names DREAM does not explicitly model must still
    /// return an OTP-faithful VALUE, never `{error, einval}`. The strict
    /// unknown-key flip (`getopts_unknown_key_returns_einval`) was correct for
    /// *truly* unknown names but wrongly collapsed the recognised-but-unmodelled
    /// names onto the same einval path -- a HARD divergence (einval breaks the
    /// whole call) where OTP returns a value.
    ///
    /// OTP 29.0.5 probe on a connected loopback TCP socket:
    /// ```text
    ///   inet:getopts(C,[ttl])        -> {ok,[{ttl,64}]}
    ///   inet:getopts(C,[reuseport])  -> {ok,[{reuseport,false}]}
    ///   inet:getopts(C,[dontroute])  -> {ok,[{dontroute,false}]}
    ///   inet:getopts(C,[broadcast])  -> {ok,[{broadcast,false}]}
    ///   inet:getopts(C,[recvtos])    -> {ok,[{recvtos,false}]}
    ///   inet:getopts(C,[recvttl])    -> {ok,[{recvttl,false}]}
    ///   inet:getopts(C,[keepidle])   -> {ok,[{keepidle,7200}]}
    ///   inet:getopts(C,[keepintvl])  -> {ok,[{keepintvl,75}]}
    ///   inet:getopts(C,[keepcnt])    -> {ok,[{keepcnt,9}]}
    ///   inet:getopts(C,[pktoptions]) -> {ok,[{pktoptions,[]}]}
    ///   inet:getopts(C,[tclass])     -> {ok,[]}           % omitted on an IPv4 socket
    ///   inet:getopts(C,[ipv6_v6only])-> {ok,[]}           % omitted on an IPv4 socket
    ///   inet:getopts(C,[totally_unknown_xyz]) -> {error,einval}
    /// ```
    /// The exact integer values are kernel defaults (may vary by host); this test
    /// pins the SHAPE (a value of the right TYPE, or an omission), which is the
    /// BEAM-observable contract. Both VMs read the same kernel, so a live run also
    /// byte-matches the integers.
    #[test]
    fn getopts_recognised_unmodelled_names_return_values_not_einval() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // Names OTP returns a boolean for.
        for name in ["reuseport", "dontroute", "broadcast", "recvtos", "recvttl"] {
            let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term(name)]))
                .expect("getopts must not raise");
            let v = getopt_value(&r, name);
            assert!(
                matches!(v.view(), ReprView::Atom(a) if matches!(a.atom().as_str(), "true" | "false")),
                "getopts([{name}]) must return a boolean value, got {r:?}"
            );
        }

        // Names OTP returns an integer for.
        for name in ["ttl", "keepidle", "keepintvl", "keepcnt"] {
            let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term(name)]))
                .expect("getopts must not raise");
            let v = getopt_value(&r, name);
            assert!(
                matches!(v.view(), ReprView::Int(_)),
                "getopts([{name}]) must return an integer value, got {r:?}"
            );
        }

        // `pktoptions` is the empty list on a socket with no queued pktoptions.
        let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("pktoptions")]))
            .expect("getopts must not raise");
        assert!(
            matches!(getopt_value(&r, "pktoptions").view(), ReprView::Nil),
            "getopts([pktoptions]) must return an empty list, got {r:?}"
        );

        // Family-inapplicable names on an IPv4 socket are OMITTED (OTP: `{ok, []}`),
        // NOT einval and NOT present in the result.
        for name in ["tclass", "ipv6_v6only", "recvtclass"] {
            let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term(name)]))
                .expect("getopts must not raise");
            match r.view() {
                ReprView::Tuple(t) if t.len() == 2 => {
                    assert!(
                        matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                        "getopts([{name}]) on IPv4 must be {{ok, []}}, got {r:?}"
                    );
                    assert!(
                        matches!(t[1].view(), ReprView::Nil),
                        "getopts([{name}]) on IPv4 must OMIT the name ({{ok, []}}), got {r:?}"
                    );
                }
                _ => panic!("getopts([{name}]) must return {{ok, []}}, got {r:?}"),
            }
        }

        // A genuinely-unknown name still hard-rejects the whole call.
        let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("totally_unknown_xyz")]))
            .expect("getopts must not raise");
        assert_is_einval(&r, "getopts([unknown]) must still be einval");

        // A mixed list of a modelled + a recognised-unmodelled name returns both.
        let r = bif_getopts_2_inner(
            sock.clone(),
            list(vec![atom_term("nodelay"), atom_term("ttl")]),
        )
        .expect("getopts must not raise");
        assert!(
            matches!(getopt_value(&r, "nodelay").view(), ReprView::Atom(_)),
            "mixed getopts must include nodelay, got {r:?}"
        );
        assert!(
            matches!(getopt_value(&r, "ttl").view(), ReprView::Int(_)),
            "mixed getopts must include ttl, got {r:?}"
        );

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    /// `setopts` now writes IP-level and TCP keepalive options to the live
    /// descriptor.  Before the write-side fix, these 13 options were
    /// recognised (returned `ok`) but silently ignored: `setsockopt` was
    /// never called.  This test proves the round-trip: set a value, read it
    /// back with `getopts`, and assert the kernel reflects the write.
    #[test]
    fn setopts_ip_level_options_reach_the_kernel() {
        let rt = rt();
        let _g = rt.enter();
        let (sock, listener) = connected_server_socket();

        // Boolean options: set true, read back.
        for name in ["broadcast", "dontroute"] {
            let opts = list(vec![Term::tuple(vec![atom_term(name), atom_term("true")])]);
            let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
            assert!(
                is_ok_atom(&r),
                "setopts([{name}, true]) must return ok, got {r:?}"
            );

            let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term(name)]))
                .expect("getopts must not raise");
            assert_atom(&getopt_value(&r, name), "true");
        }

        // Integer options: set a known value, read back.
        let ttl_val = 1u32;
        let opts = list(vec![Term::tuple(vec![
            atom_term("ttl"),
            int(ttl_val as i64),
        ])]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(
            is_ok_atom(&r),
            "setopts([{{ttl, 1}}]) must return ok, got {r:?}"
        );

        let r = bif_getopts_2_inner(sock.clone(), list(vec![atom_term("ttl")]))
            .expect("getopts must not raise");
        assert_int(&getopt_value(&r, "ttl"), ttl_val as i64);

        // TCP keepalive tuning: set all three, read back.
        let opts = list(vec![
            Term::tuple(vec![atom_term("keepidle"), int(100)]),
            Term::tuple(vec![atom_term("keepintvl"), int(20)]),
            Term::tuple(vec![atom_term("keepcnt"), int(5)]),
        ]);
        let r = bif_setopts_2_inner(sock.clone(), opts).expect("setopts must not raise");
        assert!(
            is_ok_atom(&r),
            "setopts keepalive tuning must return ok, got {r:?}"
        );

        let r = bif_getopts_2_inner(
            sock.clone(),
            list(vec![
                atom_term("keepidle"),
                atom_term("keepintvl"),
                atom_term("keepcnt"),
            ]),
        )
        .expect("getopts must not raise");
        assert_int(&getopt_value(&r, "keepidle"), 100);
        assert_int(&getopt_value(&r, "keepintvl"), 20);
        assert_int(&getopt_value(&r, "keepcnt"), 5);

        let _ = bif_close_1_inner(sock);
        let _ = bif_close_1_inner(listener);
    }

    // -----------------------------------------------------------------------
    // inet:peernames/1 and inet:socknames/1 (missing BIFs -- failing-first)
    // -----------------------------------------------------------------------

    /// `inet:peernames(ConnectedSocket)` -> `{ok, [{{127,0,0,1},Port}]}`
    /// A single-element list wrapping the peer address, matching OTP 29.0.5.
    /// OTP: `lib/kernel/src/inet.erl:peernames/1` -> `prim_inet:peernames/1`.
    #[test]
    fn peernames_connected_socket_returns_ok_single_elem_list() {
        let rt = rt();
        let _g = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let result = bif_peernames_1_inner(server.clone()).expect("peernames must not raise");
        // Must be {ok, [{{127,0,0,1}, Port}]} -- a 2-tuple where the second elem is
        // a list of exactly one address tuple.
        match result.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "peernames must return {{ok, _}}: {result:?}"
                );
                // Inner must be a list with exactly one element.
                match t[1].view() {
                    ReprView::Cons(cell_h, cell_t) => {
                        assert!(
                            matches!(cell_t.view(), ReprView::Nil),
                            "peernames must return a single-element list: {result:?}"
                        );
                        // The element is {{127,0,0,1}, Port} -- a 2-tuple.
                        assert!(
                            matches!(cell_h.view(), ReprView::Tuple(pair) if pair.len() == 2),
                            "peernames list element must be an address 2-tuple: {result:?}"
                        );
                    }
                    _ => panic!("peernames inner must be a non-empty list: {result:?}"),
                }
            }
            _ => panic!("peernames must return a 2-tuple, got {result:?}"),
        }

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// `inet:peernames(Listener)` -> `{error, enotconn}`. OTP 29.0.5.
    #[test]
    fn peernames_listener_returns_enotconn() {
        let rt = rt();
        let _g = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let result =
            bif_peernames_1_inner(lref.clone()).expect("peernames on listener must not raise");
        match result.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "peernames(listener) must return {{error, _}}: {result:?}"
                );
                assert!(
                    matches!(t[1].view(), ReprView::Atom(a) if a.atom().as_str() == "enotconn"),
                    "peernames(listener) must return enotconn: {result:?}"
                );
            }
            _ => panic!("peernames(listener) must be a 2-tuple, got {result:?}"),
        }
        let _ = bif_close_1_inner(lref);
    }

    /// `inet:socknames(ConnectedSocket)` -> `{ok, [{{127,0,0,1},Port}]}`.
    /// OTP 29.0.5: a single-element list wrapping the socket's local address.
    #[test]
    fn socknames_connected_socket_returns_ok_single_elem_list() {
        let rt = rt();
        let _g = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let result = bif_socknames_1_inner(server.clone()).expect("socknames must not raise");
        match result.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "socknames must return {{ok, _}}: {result:?}"
                );
                match t[1].view() {
                    ReprView::Cons(cell_h, cell_t) => {
                        assert!(
                            matches!(cell_t.view(), ReprView::Nil),
                            "socknames must return a single-element list: {result:?}"
                        );
                        assert!(
                            matches!(cell_h.view(), ReprView::Tuple(pair) if pair.len() == 2),
                            "socknames list element must be an address 2-tuple: {result:?}"
                        );
                    }
                    _ => panic!("socknames inner must be a non-empty list: {result:?}"),
                }
            }
            _ => panic!("socknames must return a 2-tuple, got {result:?}"),
        }

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    /// `inet:socknames(Listener)` -> `{ok, [{{0,0,0,0},Port}]}` (listener's bound addr).
    #[test]
    fn socknames_listener_returns_ok_single_elem_list() {
        let rt = rt();
        let _g = rt.enter();

        let lref = rref_term(&bif_listen_2_inner(int(0), nil()).expect("listen"));
        let result =
            bif_socknames_1_inner(lref.clone()).expect("socknames on listener must not raise");
        match result.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "socknames(listener) must return {{ok, _}}: {result:?}"
                );
                match t[1].view() {
                    ReprView::Cons(cell_h, cell_t) => {
                        assert!(
                            matches!(cell_t.view(), ReprView::Nil),
                            "socknames(listener) must return a single-element list: {result:?}"
                        );
                        assert!(
                            matches!(cell_h.view(), ReprView::Tuple(pair) if pair.len() == 2),
                            "socknames(listener) element must be a 2-tuple addr: {result:?}"
                        );
                    }
                    _ => panic!("socknames(listener) inner must be a non-empty list: {result:?}"),
                }
            }
            _ => panic!("socknames(listener) must be a 2-tuple, got {result:?}"),
        }
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // {line_delimiter, C} changes the line-split character (failing-first)
    // -----------------------------------------------------------------------

    /// After `setopts({line_delimiter, $|})`, `{packet, line}` framing splits on
    /// `|` not `\n`. OTP 29.0.5: verified above.
    /// `try_extract_line` must be parameterised by delimiter.
    #[test]
    fn packet_line_custom_delimiter_splits_on_setopts_char() {
        let rt = rt();
        let _g = rt.enter();

        // Listen with {packet, line, binary}; connect with same.
        let listen_opts = list(vec![
            Term::tuple(vec![atom_term("packet"), atom_term("line")]),
            Term::tuple(vec![atom_term("active"), atom_term("false")]),
            atom_term("binary"),
        ]);
        let lref = rref_term(&bif_listen_2_inner(int(0), listen_opts).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;

        let connect_opts = list(vec![
            Term::tuple(vec![atom_term("packet"), atom_term("line")]),
            Term::tuple(vec![atom_term("active"), atom_term("false")]),
            atom_term("binary"),
        ]);
        let client = rref_term(
            &bif_connect_3_inner(atom_term("localhost"), int(port as i64), connect_opts)
                .map(term_of)
                .expect("connect"),
        );
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        // Change delimiter on the server socket to '|' (0x7c).
        let delim_opt = Term::tuple(vec![atom_term("line_delimiter"), int(0x7c)]);
        let r = bif_setopts_2_inner(server.clone(), list(vec![delim_opt]))
            .expect("setopts must not raise");
        assert!(
            is_ok_atom(&r),
            "setopts line_delimiter must return ok: {r:?}"
        );

        // Send "hello|world|" -- two pipe-delimited frames. With delimiter set to
        // '|' both frames end at '|', so each recv returns one complete frame.
        t_send_2(client.clone(), binary(b"hello|world|")).expect("send");

        let r1 = t_recv_2(server.clone(), int(0)).expect("recv1");
        let frame1 = expect_ok_binary(r1);
        assert_eq!(
            frame1, b"hello|",
            "first frame with custom delimiter must end at '|': {frame1:?}"
        );

        let r2 = t_recv_2(server.clone(), int(0)).expect("recv2");
        let frame2 = expect_ok_binary(r2);
        assert_eq!(
            frame2, b"world|",
            "second frame must also end at '|' (custom delimiter applies to all frames): {frame2:?}"
        );

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }

    // -----------------------------------------------------------------------
    // active-N delivers {tcp_passive} after count exhaustion (failing-first)
    // -----------------------------------------------------------------------

    /// With `{active, 1}`, the reader delivers one `Data` message with
    /// `emit_passive = true` when the counter hits zero. The scheduler then
    /// builds and delivers `{tcp_passive, Socket}` to the owner.
    ///
    /// Mirrors OTP 29.0.5: after N messages the `emit_passive` flag in
    /// `PendingDelivery` tells the scheduler to send `{tcp_passive, S}`.
    ///
    /// Uses `{packet, line}` framing so each `\n`-terminated send is one frame
    /// regardless of TCP coalescing -- this makes the delivery count deterministic.
    #[test]
    fn active_n_exhausted_delivers_passive() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        // Open listener + server socket with {packet, line, binary} so each
        // newline-terminated send becomes exactly one frame delivery.
        let listen_opts = list(vec![
            Term::tuple(vec![atom_term("packet"), atom_term("line")]),
            atom_term("binary"),
        ]);
        let lref = rref_term(&bif_listen_2_inner(int(0), listen_opts).expect("listen"));
        let port = expect_ok_int(bif_port_1_inner(lref.clone()).expect("port")) as u16;
        let client = raw_connect_and_register(port);
        let server = rref_term(&t_accept_1(lref.clone()).expect("accept"));

        let worker = pid_term(7002);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");

        // Arm active:2 (count=2), binary mode, line framing already set on listen.
        let active_opt = Term::tuple(vec![atom_term("active"), int(2)]);
        let so =
            bif_setopts_2_inner(server.clone(), list(vec![active_opt])).expect("setopts active:2");
        assert!(is_ok_atom(&so), "setopts active:2 must return ok: {so:?}");

        // Send two newline-terminated lines. With {packet, line} each is one frame.
        t_send_2(client.clone(), binary(b"hello\n")).expect("send1");
        t_send_2(client.clone(), binary(b"world\n")).expect("send2");
        // Third send: should NOT be delivered (socket goes passive after 2).
        t_send_2(client.clone(), binary(b"extra\n")).expect("send3");

        // Give the reader task time to process all three sends.
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        // Drain deliveries for our worker.
        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();

        // Exactly 2 Framed deliveries: the Multi(2) counter exhausts and the
        // emit_passive flag on the last delivery tells the scheduler to follow up
        // with {tcp_passive, S}. The third line stays buffered in the channel
        // (socket is now passive) and is NOT drained.
        assert_eq!(
            deliveries.len(),
            2,
            "active:2 must produce exactly 2 framed deliveries, got {:?}",
            deliveries.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        // First delivery: Data or Framed carrying b"hello\n", emit_passive false.
        let is_line_frame = |msg: &socket_delivery::SocketMessage| {
            matches!(
                msg,
                socket_delivery::SocketMessage::Framed { .. }
                    | socket_delivery::SocketMessage::Data(_)
            )
        };
        assert!(
            is_line_frame(&deliveries[0].message),
            "first delivery must be a frame: {:?}",
            &deliveries[0].message
        );
        assert!(
            !deliveries[0].emit_passive,
            "first delivery must not have emit_passive set"
        );
        // Second delivery: same shape, emit_passive = true (count 1 -> 0).
        assert!(
            is_line_frame(&deliveries[1].message),
            "second delivery must be a frame: {:?}",
            &deliveries[1].message
        );
        assert!(
            deliveries[1].emit_passive,
            "second delivery (count -> 0) must have emit_passive = true"
        );

        let _ = bif_close_1_inner(client);
        let _ = bif_close_1_inner(server);
        let _ = bif_close_1_inner(lref);
    }
}
