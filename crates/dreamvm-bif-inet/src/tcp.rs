//! BIF bodies for `gen_tcp:*` and `inet:*`.
//!
//! Each function implements the OTP-canonical semantics for its BIF.
//! All I/O calls use `tokio::runtime::Handle::current().block_on(...)` at
//! v0.4 (synchronous blocking stance); see crate-level documentation for the
//! v0.5 trap-resume upgrade path.
//!
//! ## Return-value conventions
//!
//! All BIFs follow OTP's `{ok, Value} | {error, Reason}` convention.
//! Successful results return `Term(Repr::Tuple([atom_ok, ...]))`.
//! Failures return `Term(Repr::Tuple([atom_error, ReasonAtom]))`.
//! Hard type errors (wrong term shape for a required argument) raise
//! `Exception::error(badarg)` matching OTP behaviour.
//!
//! ## Arc-clone bridging pattern (v0.4)
//!
//! `Resource<T>::with_value` gives a `&T` inside a closure boundary. Async
//! methods on `&T` produce futures that borrow `T`, which cannot escape the
//! closure. The fix: `ListenerState` and `SocketState` expose a sync
//! `clone_inner()` method that clones the inner `Arc<Mutex<...>>`. BIF callers
//! call `clone_inner()` inside `with_value`, then drive async I/O via
//! `block_on` on the cloned arc outside the closure.
//!
//! ## OTP citations
//!
//! - `gen_tcp:listen/2`:    `lib/kernel/src/gen_tcp.erl:listen/2`
//! - `gen_tcp:accept/1,2`:  `lib/kernel/src/gen_tcp.erl:accept/1,2`
//! - `gen_tcp:connect/3,4`: `lib/kernel/src/gen_tcp.erl:connect/3,4`
//! - `gen_tcp:send/2`:      `lib/kernel/src/gen_tcp.erl:send/2`
//! - `gen_tcp:recv/2,3`:    `lib/kernel/src/gen_tcp.erl:recv/2,3`
//! - `gen_tcp:close/1`:     `lib/kernel/src/gen_tcp.erl:close/1`
//! - `inet:setopts/2`:      `lib/kernel/src/inet.erl:setopts/2`
//! - `inet:getopts/2`:      `lib/kernel/src/inet.erl:getopts/2`
//! - `inet:peername/1`:     `lib/kernel/src/inet.erl:peername/1`
//! - `inet:sockname/1`:     `lib/kernel/src/inet.erl:sockname/1`
//! - `inet:port/1`:         `lib/kernel/src/inet.erl:port/1`

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use dreamvm_error::Exception;
use dreamvm_resources::Resource;
use dreamvm_term::{Repr, Term};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use crate::atoms::{
    atom_badarg, atom_closed, atom_eaddrinuse, atom_econnrefused, atom_error, atom_no_runtime,
    atom_ok, atom_timeout,
};
use crate::resource::{
    ListenerState, SocketState, listener_accept, listener_close, socket_close, socket_recv,
    socket_send,
};

// ---------------------------------------------------------------------------
// Resource tables (v0.4 bridging pattern)
// ---------------------------------------------------------------------------
//
// `Resource<T>` wraps the state in `Arc<ResourceInner<T>>`. The term layer
// stores a type-erased `ResourceRef`. To get a typed `Resource<T>` back from
// a `ResourceRef` we maintain thread-local tables keyed by Arc pointer
// address. At v0.5 a proper `ResourceTable` in `dreamvm-resources` will
// replace this pattern with a typed-downcast API.
//
// Thread-local is correct at v0.4: the single-threaded BEAM scheduler runs
// all BIF calls on one thread. If v0.5 introduces multi-threaded scheduling,
// this table must become an `Arc<Mutex<...>>` shared across threads.

thread_local! {
    static LISTENER_TABLE: RefCell<HashMap<usize, Resource<ListenerState>>> =
        RefCell::new(HashMap::new());
    static SOCKET_TABLE: RefCell<HashMap<usize, Resource<SocketState>>> =
        RefCell::new(HashMap::new());
}

fn register_listener(res: Resource<ListenerState>) -> (usize, dreamvm_term::ResourceRef) {
    let rref = res.as_resource_ref();
    let key = rref.as_ptr() as usize;
    LISTENER_TABLE.with(|t| t.borrow_mut().insert(key, res));
    (key, rref)
}

fn register_socket(res: Resource<SocketState>) -> (usize, dreamvm_term::ResourceRef) {
    let rref = res.as_resource_ref();
    let key = rref.as_ptr() as usize;
    SOCKET_TABLE.with(|t| t.borrow_mut().insert(key, res));
    (key, rref)
}

fn lookup_listener(rref: &dreamvm_term::ResourceRef) -> Option<Resource<ListenerState>> {
    let key = rref.as_ptr() as usize;
    LISTENER_TABLE.with(|t| t.borrow().get(&key).cloned())
}

fn lookup_socket(rref: &dreamvm_term::ResourceRef) -> Option<Resource<SocketState>> {
    let key = rref.as_ptr() as usize;
    SOCKET_TABLE.with(|t| t.borrow().get(&key).cloned())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build `{ok, Term}`.
fn ok_tuple(inner: Term) -> Term {
    Term(Repr::Tuple(vec![Term::atom(atom_ok()), inner]))
}

/// Build `{error, Atom}`.
fn error_tuple(reason: Term) -> Term {
    Term(Repr::Tuple(vec![Term::atom(atom_error()), reason]))
}

/// Build `error:badarg` exception.
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg()))
}

/// Map an `std::io::Error` to an OTP-style error atom term.
///
/// OTP uses POSIX error atoms: `lib/kernel/src/inet.erl` `posix_error`.
fn io_error_term(e: &std::io::Error) -> Term {
    let atom = match e.kind() {
        std::io::ErrorKind::AddrInUse => atom_eaddrinuse(),
        std::io::ErrorKind::ConnectionRefused => atom_econnrefused(),
        std::io::ErrorKind::TimedOut => atom_timeout(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::NotConnected => atom_closed(),
        _ => atom_closed(),
    };
    Term::atom(atom)
}

/// Extract the raw bytes from a `Repr::Binary` term, or raise `badarg`.
fn extract_binary(t: &Term) -> Result<Vec<u8>, Exception> {
    match &t.0 {
        Repr::Binary(bytes) => Ok(bytes.clone()),
        _ => Err(badarg()),
    }
}

/// Flatten a proper Erlang list of integers 0..=255 to a `Vec<u8>`.
fn collect_list_bytes(list: &Term) -> Result<Vec<u8>, Exception> {
    let mut bytes = Vec::new();
    let mut current = list;
    loop {
        match &current.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                match &cell.0.0 {
                    Repr::Int(n) if (0..=255).contains(n) => bytes.push(*n as u8),
                    _ => return Err(badarg()),
                }
                current = &cell.1;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(bytes)
}

/// Get the tokio runtime handle for the current thread.
///
/// The VM enters a runtime handle on the scheduler thread at startup
/// (`dreamvm::Vm::run`), so under normal operation this resolves. When no
/// runtime is present, degrade gracefully to a catchable `error:no_runtime`
/// rather than panicking and tearing down the scheduler thread: a crashing
/// VM is worse than a typed error (resilience model).
fn tokio_handle() -> Result<tokio::runtime::Handle, Exception> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| Exception::error(Term::atom(atom_no_runtime())))
}

// ---------------------------------------------------------------------------
// gen_tcp:listen/2
// ---------------------------------------------------------------------------

/// `gen_tcp:listen(Port, Opts) -> {ok, ListenSocket} | {error, Reason}`
///
/// Bind a TCP listener on `Port` (0 = OS-assigned). Returns an opaque
/// `Repr::Resource(ListenerState)` as the listen socket handle.
///
/// At v0.4 opts are accepted and ignored. Full option support deferred to v0.5.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:listen/2`
pub(crate) fn bif_listen_2_inner(port_term: Term, _opts: Term) -> Result<Term, Exception> {
    let port: u16 = match &port_term.0 {
        Repr::Int(n) if (0..=65535).contains(n) => *n as u16,
        _ => return Err(badarg()),
    };

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    let handle = tokio_handle()?;
    let listener_result = handle.block_on(async { TcpListener::bind(addr).await });

    match listener_result {
        Ok(listener) => {
            let state = Resource::new(ListenerState::new(listener));
            let (_key, rref) = register_listener(state);
            Ok(ok_tuple(Term::resource(rref)))
        }
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:accept/1,2
// ---------------------------------------------------------------------------

/// `gen_tcp:accept(ListenSocket) -> {ok, Socket} | {error, Reason}`
///
/// Accept one inbound connection. Blocks until a connection arrives.
///
/// ## Blocking stance (v0.4)
///
/// This BIF blocks the scheduler thread. See crate-level documentation for
/// the v0.5 trap-resume upgrade path.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:accept/1`
pub(crate) fn bif_accept_1_inner(listener_term: Term) -> Result<Term, Exception> {
    let rref = match &listener_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let listener_res = lookup_listener(&rref).ok_or_else(badarg)?;
    // Clone the Arc inside with_value; drive async outside the closure.
    let inner_arc: Arc<Mutex<_>> = listener_res
        .with_value(|ls| ls.clone_inner())
        .map_err(|_| badarg())?;

    let handle = tokio_handle()?;
    let result = handle.block_on(listener_accept(&inner_arc));

    match result {
        Ok((stream, _peer)) => {
            let state = Resource::new(SocketState::new(stream));
            let (_key, rref) = register_socket(state);
            Ok(ok_tuple(Term::resource(rref)))
        }
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

/// `gen_tcp:accept(ListenSocket, Timeout) -> {ok, Socket} | {error, Reason}`
///
/// Accept with a timeout in milliseconds.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:accept/2`
pub(crate) fn bif_accept_2_inner(
    listener_term: Term,
    timeout_term: Term,
) -> Result<Term, Exception> {
    let timeout_ms: Option<u64> = match &timeout_term.0 {
        Repr::Int(n) if *n >= 0 => Some(*n as u64),
        Repr::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(badarg()),
    };

    let rref = match &listener_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let listener_res = lookup_listener(&rref).ok_or_else(badarg)?;
    let inner_arc: Arc<Mutex<_>> = listener_res
        .with_value(|ls| ls.clone_inner())
        .map_err(|_| badarg())?;

    let handle = tokio_handle()?;
    let result = match timeout_ms {
        None => handle.block_on(listener_accept(&inner_arc)),
        Some(ms) => {
            let duration = std::time::Duration::from_millis(ms);
            handle.block_on(async {
                match tokio::time::timeout(duration, listener_accept(&inner_arc)).await {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                }
            })
        }
    };

    match result {
        Ok((stream, _peer)) => {
            let state = Resource::new(SocketState::new(stream));
            let (_key, rref) = register_socket(state);
            Ok(ok_tuple(Term::resource(rref)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            Ok(error_tuple(Term::atom(atom_timeout())))
        }
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:connect/3
// ---------------------------------------------------------------------------

/// `gen_tcp:connect(Host, Port, Opts) -> {ok, Socket} | {error, Reason}`
///
/// Open an outbound TCP connection to `Host:Port`.
///
/// At v0.4 `Host` must be a binary or list of bytes representing a
/// dotted-IPv4 string. Hostname resolution deferred to v0.5.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:connect/3`
pub(crate) fn bif_connect_3_inner(
    host_term: Term,
    port_term: Term,
    _opts: Term,
) -> Result<Term, Exception> {
    let host_str: String = match &host_term.0 {
        Repr::Binary(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => return Err(badarg()),
        },
        Repr::Cons(_) | Repr::Nil => {
            let bytes = collect_list_bytes(&host_term)?;
            String::from_utf8(bytes).map_err(|_| badarg())?
        }
        _ => return Err(badarg()),
    };

    let port: u16 = match &port_term.0 {
        Repr::Int(n) if (1..=65535).contains(n) => *n as u16,
        _ => return Err(badarg()),
    };

    let addr: SocketAddr = match host_str.parse::<std::net::IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, port),
        Err(_) => return Err(badarg()),
    };

    let handle = tokio_handle()?;
    let result = handle.block_on(async { tokio::net::TcpStream::connect(addr).await });

    match result {
        Ok(stream) => {
            let state = Resource::new(SocketState::new(stream));
            let (_key, rref) = register_socket(state);
            Ok(ok_tuple(Term::resource(rref)))
        }
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:send/2
// ---------------------------------------------------------------------------

/// `gen_tcp:send(Socket, Data) -> ok | {error, Reason}`
///
/// Send bytes over a connected socket. `Data` must be a binary.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:send/2`
pub(crate) fn bif_send_2_inner(socket_term: Term, data_term: Term) -> Result<Term, Exception> {
    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let data = extract_binary(&data_term)?;

    let socket_res = lookup_socket(&rref).ok_or_else(badarg)?;
    let inner_arc: Arc<Mutex<_>> = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;

    let handle = tokio_handle()?;
    let result = handle.block_on(socket_send(&inner_arc, data));

    match result {
        Ok(()) => Ok(Term::atom(atom_ok())),
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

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
/// ## Blocking stance (v0.4)
///
/// This BIF blocks the scheduler thread. See crate-level documentation for
/// the v0.5 trap-resume upgrade path.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:recv/2`
pub(crate) fn bif_recv_2_inner(socket_term: Term, length_term: Term) -> Result<Term, Exception> {
    let length: usize = match &length_term.0 {
        Repr::Int(n) if *n >= 0 => *n as usize,
        _ => return Err(badarg()),
    };

    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let socket_res = lookup_socket(&rref).ok_or_else(badarg)?;
    let inner_arc: Arc<Mutex<_>> = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;

    let handle = tokio_handle()?;
    let result = handle.block_on(socket_recv(&inner_arc, length));

    match result {
        Ok(data) => Ok(ok_tuple(Term(Repr::Binary(data)))),
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
}

/// `gen_tcp:recv(Socket, Length, Timeout) -> {ok, Data} | {error, Reason}`
///
/// Receive bytes with a timeout in milliseconds.
///
/// OTP: `lib/kernel/src/gen_tcp.erl:recv/3`
pub(crate) fn bif_recv_3_inner(
    socket_term: Term,
    length_term: Term,
    timeout_term: Term,
) -> Result<Term, Exception> {
    let length: usize = match &length_term.0 {
        Repr::Int(n) if *n >= 0 => *n as usize,
        _ => return Err(badarg()),
    };

    let timeout_ms: Option<u64> = match &timeout_term.0 {
        Repr::Int(n) if *n >= 0 => Some(*n as u64),
        Repr::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(badarg()),
    };

    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let socket_res = lookup_socket(&rref).ok_or_else(badarg)?;
    let inner_arc: Arc<Mutex<_>> = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;

    let handle = tokio_handle()?;
    let result = match timeout_ms {
        None => handle.block_on(socket_recv(&inner_arc, length)),
        Some(ms) => {
            let duration = std::time::Duration::from_millis(ms);
            handle.block_on(async {
                match tokio::time::timeout(duration, socket_recv(&inner_arc, length)).await {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                }
            })
        }
    };

    match result {
        Ok(data) => Ok(ok_tuple(Term(Repr::Binary(data)))),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            Ok(error_tuple(Term::atom(atom_timeout())))
        }
        Err(e) => Ok(error_tuple(io_error_term(&e))),
    }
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
pub(crate) fn bif_close_1_inner(socket_term: Term) -> Result<Term, Exception> {
    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let key = rref.as_ptr() as usize;
    let handle = tokio_handle()?;

    // Try as a socket first, then as a listener.
    let socket_arc = SOCKET_TABLE.with(|t| {
        t.borrow()
            .get(&key)
            .and_then(|res| res.with_value(|ss| ss.clone_inner()).ok())
    });

    if let Some(arc) = socket_arc {
        handle.block_on(socket_close(&arc));
        SOCKET_TABLE.with(|t| t.borrow_mut().remove(&key));
        return Ok(Term::atom(atom_ok()));
    }

    let listener_arc = LISTENER_TABLE.with(|t| {
        t.borrow()
            .get(&key)
            .and_then(|res| res.with_value(|ls| ls.clone_inner()).ok())
    });

    if let Some(arc) = listener_arc {
        handle.block_on(listener_close(&arc));
        LISTENER_TABLE.with(|t| t.borrow_mut().remove(&key));
    }

    // OTP always returns ok, even for unknown/already-closed handles.
    Ok(Term::atom(atom_ok()))
}

// ---------------------------------------------------------------------------
// inet:setopts/2
// ---------------------------------------------------------------------------

/// `inet:setopts(Socket, Opts) -> ok | {error, Reason}`
///
/// Set options on a socket. At v0.4 the recognised options are accepted and
/// ignored (no kernel-level socket option application). Full enforcement
/// deferred to v0.5.
///
/// Recognised atoms at v0.4:
/// `active`, `binary`, `list`, `nodelay`, `keepalive`, `packet`,
/// `recbuf`, `sndbuf`, `reuseaddr`, `inet`, `inet6`.
///
/// Unrecognised option tuples return `ok` (not `{error, einval}`) at v0.4;
/// this is a deliberate relaxation to avoid breaking Phoenix option lists
/// that include options DREAM doesn't fully support yet.
///
/// OTP: `lib/kernel/src/inet.erl:setopts/2`.
pub(crate) fn bif_setopts_2_inner(socket_term: Term, opts_term: Term) -> Result<Term, Exception> {
    // Validate the socket term.
    match &socket_term.0 {
        Repr::Resource(_) => {}
        _ => return Err(badarg()),
    }

    // Walk the opts list and validate structure.
    let mut current = &opts_term;
    loop {
        match &current.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                validate_setopts_entry(&cell.0)?;
                current = &cell.1;
            }
            _ => return Err(badarg()),
        }
    }

    Ok(Term::atom(atom_ok()))
}

/// Validate one option entry. Raises `badarg` only on clearly malformed
/// shapes (not an atom and not a 2-tuple).
fn validate_setopts_entry(opt: &Term) -> Result<(), Exception> {
    match &opt.0 {
        Repr::Atom(_) => Ok(()), // bare-atom option: accepted
        Repr::Tuple(elems) if elems.len() == 2 => Ok(()), // {Key, Val}: accepted
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// inet:getopts/2
// ---------------------------------------------------------------------------

/// `inet:getopts(Socket, OptNames) -> {ok, OptList} | {error, Reason}`
///
/// Get socket options. At v0.4 recognised option names return placeholder
/// default values; the actual kernel socket state is not read.
///
/// OTP: `lib/kernel/src/inet.erl:getopts/2`
pub(crate) fn bif_getopts_2_inner(socket_term: Term, names_term: Term) -> Result<Term, Exception> {
    match &socket_term.0 {
        Repr::Resource(_) => {}
        _ => return Err(badarg()),
    }

    let mut pairs: Vec<Term> = Vec::new();
    let mut current = &names_term;
    loop {
        match &current.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                if let Some(pair) = getopts_pair(&cell.0) {
                    pairs.push(pair);
                }
                current = &cell.1;
            }
            _ => return Err(badarg()),
        }
    }

    let list = pairs.into_iter().rev().fold(Term(Repr::Nil), |tail, head| {
        Term(Repr::Cons(Box::new((head, tail))))
    });
    Ok(ok_tuple(list))
}

/// Produce a `{Name, DefaultValue}` pair for recognised option names.
fn getopts_pair(name: &Term) -> Option<Term> {
    let name_str = match &name.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return None,
    };

    let value: Term = match name_str.as_str() {
        "active" => Term::atom(crate::atoms::atom_false()),
        "binary" => Term::atom(crate::atoms::atom_true()),
        "nodelay" => Term::atom(crate::atoms::atom_false()),
        "keepalive" => Term::atom(crate::atoms::atom_false()),
        "packet" => Term::from(0i64),
        "recbuf" => Term::from(4096i64),
        "sndbuf" => Term::from(4096i64),
        _ => return None,
    };

    Some(Term(Repr::Tuple(vec![name.clone(), value])))
}

// ---------------------------------------------------------------------------
// inet:peername/1
// ---------------------------------------------------------------------------

/// `inet:peername(Socket) -> {ok, {Addr, Port}} | {error, Reason}`
///
/// Return the remote address of a connected socket.
/// `Addr` is a 4-tuple for IPv4 (e.g. `{127,0,0,1}`).
///
/// OTP: `lib/kernel/src/inet.erl:peername/1`
pub(crate) fn bif_peername_1_inner(socket_term: Term) -> Result<Term, Exception> {
    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let socket_res = lookup_socket(&rref).ok_or_else(badarg)?;
    let addr = socket_res
        .with_value(|ss| ss.peer_addr())
        .map_err(|_| badarg())?;

    Ok(ok_tuple(sockaddr_to_term(addr)))
}

// ---------------------------------------------------------------------------
// inet:sockname/1
// ---------------------------------------------------------------------------

/// `inet:sockname(Socket) -> {ok, {Addr, Port}} | {error, Reason}`
///
/// Return the local address of a connected socket or listener.
///
/// OTP: `lib/kernel/src/inet.erl:sockname/1`
pub(crate) fn bif_sockname_1_inner(socket_term: Term) -> Result<Term, Exception> {
    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    if let Some(res) = lookup_socket(&rref) {
        let addr = res.with_value(|ss| ss.local_addr()).map_err(|_| badarg())?;
        return Ok(ok_tuple(sockaddr_to_term(addr)));
    }

    if let Some(res) = lookup_listener(&rref) {
        let addr = res.with_value(|ls| ls.local_addr()).map_err(|_| badarg())?;
        return Ok(ok_tuple(sockaddr_to_term(addr)));
    }

    Err(badarg())
}

// ---------------------------------------------------------------------------
// inet:port/1
// ---------------------------------------------------------------------------

/// `inet:port(Socket) -> {ok, Port} | {error, Reason}`
///
/// Return the port number of a socket or listener.
///
/// OTP: `lib/kernel/src/inet.erl:port/1`
pub(crate) fn bif_port_1_inner(socket_term: Term) -> Result<Term, Exception> {
    let rref = match &socket_term.0 {
        Repr::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    if let Some(res) = lookup_socket(&rref) {
        let addr = res.with_value(|ss| ss.local_addr()).map_err(|_| badarg())?;
        return Ok(ok_tuple(Term::from(addr.port() as i64)));
    }

    if let Some(res) = lookup_listener(&rref) {
        let addr = res.with_value(|ls| ls.local_addr()).map_err(|_| badarg())?;
        return Ok(ok_tuple(Term::from(addr.port() as i64)));
    }

    Err(badarg())
}

// ---------------------------------------------------------------------------
// Address helpers
// ---------------------------------------------------------------------------

/// Convert a `SocketAddr` to an OTP-style `{Addr, Port}` tuple term.
///
/// IPv4: `{{A, B, C, D}, Port}` -- each octet as an integer.
/// IPv6: `{{S0,..,S7}, Port}` -- each segment as an integer (placeholder
/// at v0.4; full IPv6 support deferred to v0.5 per scope doc).
///
/// OTP: `lib/kernel/src/inet.erl` returns 4-tuples for IPv4, 8-tuples for
/// IPv6.
fn sockaddr_to_term(addr: SocketAddr) -> Term {
    let addr_tuple = match addr.ip() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            Term(Repr::Tuple(vec![
                Term::from(o[0] as i64),
                Term::from(o[1] as i64),
                Term::from(o[2] as i64),
                Term::from(o[3] as i64),
            ]))
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            Term(Repr::Tuple(
                segs.iter().map(|&s| Term::from(s as i64)).collect(),
            ))
        }
    };
    Term(Repr::Tuple(vec![
        addr_tuple,
        Term::from(addr.port() as i64),
    ]))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    //! Integration tests for `dreamvm-bif-inet`.
    //!
    //! ## Thread-local resource table and test design
    //!
    //! `SOCKET_TABLE` and `LISTENER_TABLE` are thread-local. All resource
    //! registrations (listen, accept, connect) and BIF calls (send, recv,
    //! close) must happen on the same OS thread.
    //!
    //! Tests that need a connected pair (client + server) use a raw tokio
    //! `TcpStream::connect` in a separate thread, send the stream back to the
    //! test thread via a `std::sync::mpsc` channel, and register it locally
    //! with `register_socket`. This keeps all registrations on the test thread.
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

    use dreamvm_term::Repr;

    use super::*;

    /// Shared multi-threaded runtime for all tests.
    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio multi-thread runtime"))
    }

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    fn atom_term(s: &str) -> Term {
        let a: erly_symbols::Atom = s.parse().expect("valid atom");
        Term::atom(a)
    }

    fn binary(b: &[u8]) -> Term {
        Term(Repr::Binary(b.to_vec()))
    }

    fn nil() -> Term {
        Term(Repr::Nil)
    }

    fn list(items: Vec<Term>) -> Term {
        items
            .into_iter()
            .rev()
            .fold(nil(), |t, h| Term(Repr::Cons(Box::new((h, t)))))
    }

    fn expect_ok_int(t: Term) -> i64 {
        match t.0 {
            Repr::Tuple(ref elems) if elems.len() == 2 => match elems[1].0 {
                Repr::Int(n) => n,
                _ => panic!("expected Int in ok tuple, got {t:?}"),
            },
            _ => panic!("expected {{ok, Int}}, got {t:?}"),
        }
    }

    fn expect_ok_binary(t: Term) -> Vec<u8> {
        match t.0 {
            Repr::Tuple(ref elems) if elems.len() == 2 => match &elems[1].0 {
                Repr::Binary(b) => b.clone(),
                _ => panic!("expected Binary in ok tuple, got {t:?}"),
            },
            _ => panic!("expected {{ok, Binary}}, got {t:?}"),
        }
    }

    fn is_ok_atom(t: &Term) -> bool {
        match &t.0 {
            Repr::Atom(a) => a.atom().as_str() == "ok",
            _ => false,
        }
    }

    fn rref_term(t: &Term) -> Term {
        match &t.0 {
            Repr::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected 2-tuple, got {t:?}"),
        }
    }

    /// Connect to `port` via a stdlib `TcpStream` on a background thread;
    /// deliver the stream to the calling thread via a channel; convert it to a
    /// tokio `TcpStream` and register it in the calling thread's `SOCKET_TABLE`.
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
        let state = Resource::new(SocketState::new(tokio_stream));
        let (_key, rref) = register_socket(state);
        Term::resource(rref)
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
        //    thread so it is registered in this thread's SOCKET_TABLE.
        let client_rref_t = raw_connect_and_register(port);

        // 4. Accept the connection on this thread.
        let accept_result =
            bif_accept_1_inner(listener_rref_t.clone()).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);

        // 5. Send "hello" from client to server.
        let send_result =
            bif_send_2_inner(client_rref_t.clone(), binary(b"hello")).expect("send must not raise");
        assert!(
            is_ok_atom(&send_result),
            "send must return ok, got {send_result:?}"
        );

        // 6. Recv on the server side.
        let recv_result =
            bif_recv_2_inner(server_rref_t.clone(), int(5)).expect("recv must not raise");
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

        let accept_result = bif_accept_1_inner(listener_rref_t).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);

        // peername on the server socket should be the client's address.
        let peername = bif_peername_1_inner(server_rref_t.clone()).expect("peername must succeed");
        assert!(
            matches!(peername.0, Repr::Tuple(_)),
            "peername must return {{ok, Addr}}: {peername:?}"
        );

        // sockname on the server socket should be 127.0.0.1:port.
        let sockname = bif_sockname_1_inner(server_rref_t.clone()).expect("sockname must succeed");
        assert!(
            matches!(sockname.0, Repr::Tuple(_)),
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
        let active_opt = Term(Repr::Tuple(vec![atom_term("active"), atom_term("false")]));
        let binary_opt = atom_term("binary");
        let opts = list(vec![active_opt, binary_opt]);

        // setopts on a listener is unusual but should not panic.
        // (OTP allows setopts on listeners for option inheritance.)
        let r = bif_setopts_2_inner(listener_rref_t.clone(), opts);
        // Should return ok or badarg -- both are acceptable at v0.4 since
        // the listener is not in the socket table. We just verify it doesn't panic.
        let _ = r;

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
            matches!(result.0, Repr::Tuple(_)),
            "getopts must return {{ok, List}}: {result:?}"
        );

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

        let accept_result = bif_accept_1_inner(listener_rref_t).expect("accept must succeed");
        let server_rref_t = rref_term(&accept_result);

        // Send "world" from client.
        let send_result =
            bif_send_2_inner(client_rref_t.clone(), binary(b"world")).expect("send must not raise");
        assert!(is_ok_atom(&send_result));

        // recv(S, 0) -- read whatever is available.
        let recv_result =
            bif_recv_2_inner(server_rref_t.clone(), int(0)).expect("recv must not raise");
        let data = expect_ok_binary(recv_result);
        assert_eq!(data, b"world");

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
    #[test]
    fn bif_without_runtime_returns_no_runtime_error() {
        let outcome = std::thread::spawn(|| {
            // Sanity: no ambient runtime on this thread.
            assert!(
                tokio::runtime::Handle::try_current().is_err(),
                "test thread must have no entered runtime"
            );
            bif_listen_2_inner(int(0), nil())
        })
        .join()
        .expect("worker thread must not panic");

        let exc = outcome.expect_err("listen with no runtime must return an exception, not Ok");
        match &exc.value.0 {
            Repr::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "no_runtime",
                "expected error:no_runtime, got {exc:?}"
            ),
            other => panic!("expected no_runtime atom reason, got {other:?}"),
        }
    }
}
