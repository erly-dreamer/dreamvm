//! Native `prim_socket` host -- the modern `socket` / `net` API backend (ADR 0025).
//!
//! ## What this module is
//!
//! OTP's modern `socket` module (distinct from `gen_tcp`/`gen_udp`/`inet`) is a
//! thin Erlang veneer (`socket.erl`) over `prim_socket.erl`, which in turn calls
//! into the `prim_socket_nif.c` C NIF (~30k lines). OTP 29 ships that NIF
//! (`esock`) enabled by default, so `socket:open/bind/connect/...` must work in
//! DREAM to meet the v0.7 no-surprises bar.
//!
//! Per ADR 0025 DREAM does **not** implement the C `erl_nif` ABI. Instead this
//! module provides a native Rust host for the surface.
//!
//! ## Why intercept the `prim_socket` *public* API, not `nif_*`
//!
//! `socket.erl` calls the `prim_socket` public functions (`prim_socket:open/4`,
//! `bind/2`, `connect/3`, `accept/2`, `send/4`, `recv/4`, ...) **cross-module**
//! (`call_ext`), which is exactly what DREAM's merged BIF table dispatches. The
//! public functions then locally call `nif_*` -- and a *local* call bypasses BIF
//! dispatch (only a cross-module `call_ext` fires it; the same wrinkle the
//! `inet:gethostbyname_tm` intercepts documented). So intercepting the public
//! functions is both what actually fires AND lets us skip `prim_socket.erl`'s
//! `persistent_term`-backed encode tables (`enc_protocol`, `enc_sockopt`,
//! `enc_sockaddr`) entirely -- we parse the raw Erlang arguments directly.
//!
//! ## Async stance (resilience: no `block_on` on a scheduler thread)
//!
//! The wait-bearing operations -- `accept`, `connect`, `send`, `recv`,
//! `sendto`, `recvfrom` -- return `NativeOutcome::Trap(future)` via
//! [`crate::trap::trap_io`]: the I/O future is driven on a tokio worker thread
//! while the scheduler parks the calling process and resumes it with the final
//! result. Because `socket.erl`'s driver clauses accept a *direct*
//! `ok` / `{ok, _}` / `{error, _}` from the first NIF call (the `select` /
//! `completion` async-message protocol is only entered when the NIF returns the
//! bare `select` / `completion` atom), returning the completed result from the
//! trap composes cleanly without DREAM having to deliver `{'$socket', _, select,
//! _}` messages. Non-waiting ops (`open`, `bind`, `listen`, `close`, `setopt`,
//! `getopt`, `sockname`, `peername`, `shutdown`) stay synchronous.
//!
//! ## Socket handle
//!
//! `socket.erl` represents a socket as `{'$socket', SockRef}` and guards
//! `is_reference(SockRef)`, so the handle must be a real `reference()` (not a
//! `Resource` like the `gen_tcp` path uses). `open`/`accept` mint a fresh
//! node-local reference (same global counter as `erlang:make_ref/0`) and key a
//! process-global table on the reference's id words.
//!
//! OTP sources: `lib/kernel/src/socket.erl`,
//! `erts/preloaded/src/prim_socket.erl`.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use crate::trap::trap_io;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid ASCII atom"))
}

fn ok() -> Term {
    atom("ok")
}

fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![atom("ok"), inner])
}

fn err_atom(reason: &str) -> Term {
    Term::tuple(vec![atom("error"), atom(reason)])
}

/// `{error, {invalid, What}}` -- the shape `prim_socket` uses for bad arguments.
fn err_invalid(what: Term) -> Term {
    Term::tuple(vec![
        atom("error"),
        Term::tuple(vec![atom("invalid"), what]),
    ])
}

fn io_reason(e: &io::Error) -> &'static str {
    use io::ErrorKind::*;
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
        WouldBlock => "eagain",
        UnexpectedEof => "closed",
        _ => match e.raw_os_error() {
            Some(24) => "emfile",
            Some(111) => "econnrefused",
            Some(101) => "enetunreach",
            Some(113) => "ehostunreach",
            _ => "einval",
        },
    }
}

fn io_err(e: &io::Error) -> Term {
    err_atom(io_reason(e))
}

// ---------------------------------------------------------------------------
// Reference minting / keying
// ---------------------------------------------------------------------------

/// The identity key for a socket: the low + high words of a node-local
/// reference's id, matching how the ref was minted.
type RefKey = (u32, u32);

/// Mint a fresh node-local reference, returning the term and its table key.
///
/// Uses the same global counter as `erlang:make_ref/0`
/// (`dreamvm_term::next_ref_counter`), so a socket handle can never collide
/// with a live `make_ref/0` / monitor / timer reference.
fn mint_ref() -> (Term, RefKey) {
    let counter = dreamvm_term::next_ref_counter();
    let (lo, hi) = dreamvm_term::ref_counter_words(counter);
    let node: Atom = "nonode@nohost".parse().expect("valid atom");
    let erl_ref =
        erly_symbols::Ref::new(node, 0, &[lo, hi, 0]).expect("3-word ref is always valid");
    (Term::reference(dreamvm_term::Ref::new(erl_ref)), (lo, hi))
}

/// Recover the table key from a socket reference term.
fn ref_key(t: &Term) -> Option<RefKey> {
    match t.view() {
        ReprView::Ref(r) => {
            let ids = r.inner().ids();
            if ids.len() >= 2 {
                Some((ids[0], ids[1]))
            } else {
                None
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Socket table
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SockDomain {
    Inet,
    Inet6,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SockType {
    Stream,
    Dgram,
}

/// A connected TCP stream, split so a parked `recv` never blocks a concurrent
/// `send`. The local/peer addresses are captured at accept/connect time because
/// the split halves do not expose them.
struct StreamState {
    rd: Arc<tokio::sync::Mutex<OwnedReadHalf>>,
    wr: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    local: SocketAddr,
    peer: SocketAddr,
}

enum SockState {
    /// Freshly `open`ed or `bind`ed: still owns the raw `socket2` handle, from
    /// which `listen` builds a `TcpListener` and `connect` builds a `TcpStream`.
    Raw(socket2::Socket),
    Listener(Arc<TcpListener>),
    Stream(StreamState),
    Udp(Arc<UdpSocket>),
    /// Transient marker while a `connect` trap drives the async connect.
    Connecting,
    Closed,
}

struct Slot {
    domain: SockDomain,
    typ: SockType,
    state: Mutex<SockState>,
}

fn table() -> &'static Mutex<HashMap<RefKey, Arc<Slot>>> {
    static TABLE: OnceLock<Mutex<HashMap<RefKey, Arc<Slot>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_slot(t: &Term) -> Option<Arc<Slot>> {
    let key = ref_key(t)?;
    table()
        .lock()
        .expect("socket table lock")
        .get(&key)
        .cloned()
}

// ---------------------------------------------------------------------------
// Map / sockaddr parsing
// ---------------------------------------------------------------------------

fn atom_name(t: &Term) -> Option<&str> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

/// Look up an atom-keyed entry in a term map (handles both the small sorted-Vec
/// and the HAMT representation).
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

fn term_u16(t: &Term) -> Option<u16> {
    match t.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => Some(n as u16),
        _ => None,
    }
}

fn octet(t: &Term) -> Option<u8> {
    match t.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => Some(n as u8),
        _ => None,
    }
}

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

/// Parse a `socket:sockaddr()` map into a `std::net::SocketAddr`.
fn parse_sockaddr(m: &Term) -> Option<SocketAddr> {
    let family = map_get(m, "family");
    let is_v6 = family.as_ref().and_then(atom_name) == Some("inet6");
    let port = map_get(m, "port").as_ref().and_then(term_u16).unwrap_or(0);
    let addr = map_get(m, "addr");
    if is_v6 {
        let ip = parse_v6(addr.as_ref())?;
        Some(SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0)))
    } else {
        let ip = parse_v4(addr.as_ref())?;
        Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
    }
}

/// Build a `socket:sockaddr()` map from a `std::net::SocketAddr`.
fn sockaddr_term(sa: &SocketAddr) -> Term {
    match sa {
        SocketAddr::V4(a) => {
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
        SocketAddr::V6(a) => {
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
    }
}

/// Flatten iodata (a binary or an iolist of binaries / byte integers) into a
/// byte vector. `socket:send` data is `binary()` per spec; the iolist arm is
/// defensive.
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
    }
}

fn connect_in_progress(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(libc::EINPROGRESS)
}

/// Read `local` and `peer` off a freshly-established `TcpStream`, defaulting to
/// `0.0.0.0:0` if the kernel query fails (never fatal for the handle).
fn stream_addrs(stream: &TcpStream) -> (SocketAddr, SocketAddr) {
    let unspec = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
    (
        stream.local_addr().unwrap_or(unspec),
        stream.peer_addr().unwrap_or(unspec),
    )
}

fn make_stream_state(stream: TcpStream) -> SockState {
    let (local, peer) = stream_addrs(&stream);
    let (rd, wr) = stream.into_split();
    SockState::Stream(StreamState {
        rd: Arc::new(tokio::sync::Mutex::new(rd)),
        wr: Arc::new(tokio::sync::Mutex::new(wr)),
        local,
        peer,
    })
}

// ---------------------------------------------------------------------------
// prim_socket:open/4
// ---------------------------------------------------------------------------

/// `prim_socket:open(Domain, Type, Protocol, Opts) -> {ok, SockRef} | {error, _}`
///
/// `socket.erl`'s `open/4` calls this cross-module with the *raw* protocol atom
/// (encoding happens in `prim_socket.erl`'s `open/4`, which we bypass). We infer
/// the protocol from `Type` and only validate the domain/type we support.
///
/// OTP: `erts/preloaded/src/prim_socket.erl` `open/4` -> `nif_open/4`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "open", arity = 4, cost = 30)]
pub fn bif_ps_open_4(
    domain: Term,
    typ: Term,
    _protocol: Term,
    _opts: Term,
) -> Result<Term, Exception> {
    let domain = match atom_name(&domain) {
        Some("inet") => SockDomain::Inet,
        Some("inet6") => SockDomain::Inet6,
        _ => return Ok(err_invalid(Term::tuple(vec![atom("domain"), domain]))),
    };
    let typ = match atom_name(&typ) {
        Some("stream") => SockType::Stream,
        Some("dgram") => SockType::Dgram,
        _ => return Ok(err_invalid(Term::tuple(vec![atom("type"), typ]))),
    };

    let (s2_type, s2_proto) = match typ {
        SockType::Stream => (socket2::Type::STREAM, socket2::Protocol::TCP),
        SockType::Dgram => (socket2::Type::DGRAM, socket2::Protocol::UDP),
    };

    let sock = match socket2::Socket::new(s2_domain(domain), s2_type, Some(s2_proto)) {
        Ok(s) => s,
        Err(e) => return Ok(io_err(&e)),
    };

    let (ref_term, key) = mint_ref();
    let slot = Arc::new(Slot {
        domain,
        typ,
        state: Mutex::new(SockState::Raw(sock)),
    });
    table().lock().expect("socket table").insert(key, slot);
    Ok(ok_tuple(ref_term))
}

// ---------------------------------------------------------------------------
// prim_socket:bind/2
// ---------------------------------------------------------------------------

/// `prim_socket:bind(SockRef, SockAddr) -> ok | {error, _}`
///
/// For a UDP (`dgram`) socket we also convert to a `tokio::net::UdpSocket` here
/// so later `sendto`/`recvfrom` traps can drive it via the reactor.
///
/// OTP: `prim_socket.erl` `bind/2` -> `nif_bind/2`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "bind", arity = 2, cost = 15)]
pub fn bif_ps_bind_2(sref: Term, addr: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let sa = match parse_sockaddr(&addr) {
        Some(sa) => sa,
        None => return Ok(err_invalid(Term::tuple(vec![atom("sockaddr"), addr]))),
    };

    let mut st = slot.state.lock().expect("slot lock");
    match &mut *st {
        SockState::Raw(sock) => {
            let s2addr: socket2::SockAddr = sa.into();
            if let Err(e) = sock.bind(&s2addr) {
                return Ok(io_err(&e));
            }
            // A dgram socket is usable immediately after bind; promote it to a
            // reactor-registered tokio UdpSocket so sendto/recvfrom can await.
            if slot.typ == SockType::Dgram {
                if let Err(e) = sock.set_nonblocking(true) {
                    return Ok(io_err(&e));
                }
                let owned = std::mem::replace(&mut *st, SockState::Closed);
                let SockState::Raw(sock) = owned else {
                    unreachable!("checked Raw above")
                };
                let std_udp: std::net::UdpSocket = sock.into();
                match UdpSocket::from_std(std_udp) {
                    Ok(u) => *st = SockState::Udp(Arc::new(u)),
                    Err(e) => return Ok(io_err(&e)),
                }
            }
            Ok(ok())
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

    let mut st = slot.state.lock().expect("slot lock");
    match std::mem::replace(&mut *st, SockState::Closed) {
        SockState::Raw(sock) => {
            if let Err(e) = sock.listen(backlog) {
                *st = SockState::Closed;
                return Ok(io_err(&e));
            }
            if let Err(e) = sock.set_nonblocking(true) {
                *st = SockState::Closed;
                return Ok(io_err(&e));
            }
            let std_listener: std::net::TcpListener = sock.into();
            // `from_std` registers with the reactor; we are on the scheduler
            // thread which already runs inside the daemon's tokio runtime
            // context (mirrors `gen_tcp:listen`).
            match TcpListener::from_std(std_listener) {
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
        other => {
            *st = other;
            Ok(err_atom("einval"))
        }
    }
}

// ---------------------------------------------------------------------------
// prim_socket:accept/2  (traps)
// ---------------------------------------------------------------------------

/// `prim_socket:accept(LSockRef, AccRef) -> {ok, SockRef} | {error, _}`
///
/// Traps and resumes with the accepted connection. `socket.erl`'s
/// `accept_deadline` accepts a direct `{ok, SockRef}` (its `Result` clause), so
/// no `{'$socket', _, select, _}` message is required.
///
/// OTP: `prim_socket.erl` `accept/2` -> `nif_accept/2`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "accept", arity = 2, cost = 50)]
pub fn bif_ps_accept_2(lref: Term, _accref: Term) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&lref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let listener = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Listener(l) => l.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
        }
    };
    let domain = slot.domain;
    trap_io(async move {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                let (ref_term, key) = mint_ref();
                let new_slot = Arc::new(Slot {
                    domain,
                    typ: SockType::Stream,
                    state: Mutex::new(make_stream_state(stream)),
                });
                table().lock().expect("socket table").insert(key, new_slot);
                ok_tuple(ref_term)
            }
            Err(e) => io_err(&e),
        }
    })
}

// ---------------------------------------------------------------------------
// prim_socket:connect/3  (traps) and connect/1 (finalize)
// ---------------------------------------------------------------------------

/// `prim_socket:connect(SockRef, ConnectRef, SockAddr) -> ok | {error, _}`
///
/// Traps: sets the raw socket non-blocking, issues `connect(2)` (EINPROGRESS),
/// converts to a `TcpStream`, and awaits writability (connection completion).
/// Returns `ok` directly, which `socket.erl`'s `connect_deadline` handles via
/// its `Result` clause.
///
/// OTP: `prim_socket.erl` `connect/3` -> `nif_connect/3`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "connect", arity = 3, cost = 30)]
pub fn bif_ps_connect_3(sref: Term, _cref: Term, addr: Term) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let sa = match parse_sockaddr(&addr) {
        Some(sa) => sa,
        None => {
            return Ok(NativeOutcome::Return(err_invalid(Term::tuple(vec![
                atom("sockaddr"),
                addr,
            ]))));
        }
    };
    // Take the raw socket out; leave a Connecting marker so a concurrent op
    // sees a defined state.
    let raw = {
        let mut st = slot.state.lock().expect("slot lock");
        match std::mem::replace(&mut *st, SockState::Connecting) {
            SockState::Raw(s) => s,
            other => {
                *st = other;
                return Ok(NativeOutcome::Return(err_atom("einval")));
            }
        }
    };
    let slot2 = slot.clone();
    trap_io(async move {
        if let Err(e) = raw.set_nonblocking(true) {
            *slot2.state.lock().expect("slot") = SockState::Closed;
            return io_err(&e);
        }
        let s2addr: socket2::SockAddr = sa.into();
        match raw.connect(&s2addr) {
            Ok(()) => {}
            Err(ref e) if connect_in_progress(e) => {}
            Err(e) => {
                *slot2.state.lock().expect("slot") = SockState::Closed;
                return io_err(&e);
            }
        }
        let std_stream: std::net::TcpStream = raw.into();
        let stream = match TcpStream::from_std(std_stream) {
            Ok(s) => s,
            Err(e) => {
                *slot2.state.lock().expect("slot") = SockState::Closed;
                return io_err(&e);
            }
        };
        // Writable => the non-blocking connect has completed (success or error).
        if let Err(e) = stream.writable().await {
            *slot2.state.lock().expect("slot") = SockState::Closed;
            return io_err(&e);
        }
        if let Ok(Some(err)) = stream.take_error() {
            *slot2.state.lock().expect("slot") = SockState::Closed;
            return io_err(&err);
        }
        *slot2.state.lock().expect("slot") = make_stream_state(stream);
        ok()
    })
}

/// `prim_socket:connect(SockRef) -> ok | {error, _}`
///
/// The `select`-path finalize. DREAM's `connect/3` completes the connection
/// synchronously (from `socket.erl`'s perspective) via the trap, so this
/// finalize is only reached if a caller drives the `nowait` API by hand; report
/// the socket's current connected state.
///
/// OTP: `prim_socket.erl` `connect/1` -> `nif_connect/1`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "connect", arity = 1, cost = 10)]
pub fn bif_ps_connect_1(sref: Term) -> Result<Term, Exception> {
    match get_slot(&sref) {
        Some(slot) => match &*slot.state.lock().expect("slot") {
            SockState::Stream(_) => Ok(ok()),
            SockState::Closed => Ok(err_atom("closed")),
            _ => Ok(err_atom("einval")),
        },
        None => Ok(err_atom("closed")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:send/4  (traps)
// ---------------------------------------------------------------------------

/// `prim_socket:send(SockRef, Bin, Flags, SendRef) -> ok | {error, _}`
///
/// `Flags` arrives raw (unencoded); the empty-flag common case needs no
/// decoding. Traps and writes the whole payload, returning `ok`.
///
/// OTP: `prim_socket.erl` `send/4` -> `nif_send/4`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "send", arity = 4, cost = 15)]
pub fn bif_ps_send_4(
    sref: Term,
    bin: Term,
    _flags: Term,
    _sendref: Term,
) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let wr = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Stream(s) => s.wr.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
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
    trap_io(async move {
        let mut g = wr.lock().await;
        match g.write_all(&data).await {
            Ok(()) => ok(),
            Err(e) => io_err(&e),
        }
    })
}

// ---------------------------------------------------------------------------
// prim_socket:recv/4  (traps)
// ---------------------------------------------------------------------------

/// `prim_socket:recv(SockRef, Length, Flags, RecvRef) -> {ok, Bin} | {error, _}`
///
/// `Length == 0` means "return whatever is available" (a single read);
/// `Length > 0` reads exactly that many bytes. `socket.erl`'s `recv_deadline`
/// takes its `{ok, Bin} when Buf =:= []` clause on a direct `{ok, Bin}`, so no
/// select machinery is needed.
///
/// OTP: `prim_socket.erl` `recv/4` -> `nif_recv/4`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "recv", arity = 4, cost = 20)]
pub fn bif_ps_recv_4(
    sref: Term,
    length: Term,
    _flags: Term,
    _recvref: Term,
) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let rd = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Stream(s) => s.rd.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("enotconn"))),
        }
    };
    let want = match length.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => 0,
    };
    trap_io(async move {
        let mut g = rd.lock().await;
        if want == 0 {
            let mut buf = vec![0u8; 65536];
            match g.read(&mut buf).await {
                Ok(0) => err_atom("closed"),
                Ok(n) => {
                    buf.truncate(n);
                    ok_tuple(Term::binary(buf))
                }
                Err(e) => io_err(&e),
            }
        } else {
            let mut buf = vec![0u8; want];
            match g.read_exact(&mut buf).await {
                Ok(_) => ok_tuple(Term::binary(buf)),
                // A short read at EOF loses the partial data (a bounded gap vs
                // OTP's `{error, {Reason, PartialBin}}`); report closed.
                Err(_) => err_atom("closed"),
            }
        }
    })
}

// ---------------------------------------------------------------------------
// prim_socket:sendto/5  (UDP, traps)
// ---------------------------------------------------------------------------

/// `prim_socket:sendto(SockRef, Bin, To, Flags, SendRef) -> ok | {error, _}`
///
/// OTP: `prim_socket.erl` `sendto/5` -> `nif_sendto/5`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sendto", arity = 5, cost = 15)]
pub fn bif_ps_sendto_5(
    sref: Term,
    bin: Term,
    to: Term,
    _flags: Term,
    _sendref: Term,
) -> Result<NativeOutcome, Exception> {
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
    let dest = match parse_sockaddr(&to) {
        Some(sa) => sa,
        None => {
            return Ok(NativeOutcome::Return(err_invalid(Term::tuple(vec![
                atom("sockaddr"),
                to,
            ]))));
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
    trap_io(async move {
        match udp.send_to(&data, dest).await {
            Ok(_) => ok(),
            Err(e) => io_err(&e),
        }
    })
}

// ---------------------------------------------------------------------------
// prim_socket:recvfrom/4  (UDP, traps)
// ---------------------------------------------------------------------------

/// `prim_socket:recvfrom(SockRef, Length, Flags, RecvRef) ->
///      {ok, {Source, Bin}} | {error, _}`
///
/// OTP: `prim_socket.erl` `recvfrom/4` -> `nif_recvfrom/4`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "recvfrom", arity = 4, cost = 20)]
pub fn bif_ps_recvfrom_4(
    sref: Term,
    length: Term,
    _flags: Term,
    _recvref: Term,
) -> Result<NativeOutcome, Exception> {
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
        _ => 65536,
    };
    trap_io(async move {
        let mut buf = vec![0u8; want.max(1)];
        match udp.recv_from(&mut buf).await {
            Ok((n, src)) => {
                buf.truncate(n);
                ok_tuple(Term::tuple(vec![sockaddr_term(&src), Term::binary(buf)]))
            }
            Err(e) => io_err(&e),
        }
    })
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
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "close", arity = 1, cost = 5)]
pub fn bif_ps_close_1(sref: Term) -> Result<Term, Exception> {
    if let Some(key) = ref_key(&sref)
        && let Some(slot) = table().lock().expect("socket table").remove(&key)
    {
        *slot.state.lock().expect("slot") = SockState::Closed;
    }
    Ok(ok())
}

/// `prim_socket:finalize_close(SockRef) -> ok`
///
/// OTP: `prim_socket.erl` `finalize_close/1` -> `nif_finalize_close/1`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "finalize_close", arity = 1, cost = 2)]
pub fn bif_ps_finalize_close_1(_sref: Term) -> Result<Term, Exception> {
    Ok(ok())
}

/// `prim_socket:shutdown(SockRef, How) -> ok | {error, _}`
///
/// `write` / `read_write` half-close the write direction via the tokio write
/// half (`AsyncWriteExt::shutdown`, a safe `shutdown(SHUT_WR)`); `read` is a
/// best-effort no-op (tokio does not expose a read half-close without owning
/// the fd -- a bounded gap). Traps because the write half may be locked by a
/// concurrent send.
///
/// OTP: `prim_socket.erl` `shutdown/2` -> `nif_shutdown/2`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "shutdown", arity = 2, cost = 5)]
pub fn bif_ps_shutdown_2(sref: Term, how: Term) -> Result<NativeOutcome, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(NativeOutcome::Return(err_atom("closed"))),
    };
    let how = match atom_name(&how) {
        Some("read") => Shutdown::Read,
        Some("write") => Shutdown::Write,
        Some("read_write") => Shutdown::ReadWrite,
        _ => return Ok(NativeOutcome::Return(err_atom("einval"))),
    };
    let wr = {
        let st = slot.state.lock().expect("slot lock");
        match &*st {
            SockState::Stream(s) => s.wr.clone(),
            SockState::Closed => return Ok(NativeOutcome::Return(err_atom("closed"))),
            _ => return Ok(NativeOutcome::Return(err_atom("enotconn"))),
        }
    };
    if matches!(how, Shutdown::Read) {
        // No owned read half-close path; report ok (best-effort, documented gap).
        return Ok(NativeOutcome::Return(ok()));
    }
    trap_io(async move {
        let mut g = wr.lock().await;
        match g.shutdown().await {
            Ok(()) => ok(),
            Err(e) => io_err(&e),
        }
    })
}

enum Shutdown {
    Read,
    Write,
    ReadWrite,
}

// ---------------------------------------------------------------------------
// prim_socket:sockname/1, peername/1
// ---------------------------------------------------------------------------

fn local_addr_of(slot: &Slot) -> Option<SocketAddr> {
    let st = slot.state.lock().expect("slot lock");
    match &*st {
        SockState::Listener(l) => l.local_addr().ok(),
        SockState::Stream(s) => Some(s.local),
        SockState::Udp(u) => u.local_addr().ok(),
        SockState::Raw(sock) => sock.local_addr().ok().and_then(|a| a.as_socket()),
        _ => None,
    }
}

/// `prim_socket:sockname(SockRef) -> {ok, SockAddr} | {error, _}`
///
/// OTP: `prim_socket.erl` `sockname/1` -> `nif_sockname/1`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "sockname", arity = 1, cost = 3)]
pub fn bif_ps_sockname_1(sref: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    match local_addr_of(&slot) {
        Some(sa) => Ok(ok_tuple(sockaddr_term(&sa))),
        None => Ok(err_atom("einval")),
    }
}

/// `prim_socket:peername(SockRef) -> {ok, SockAddr} | {error, _}`
///
/// OTP: `prim_socket.erl` `peername/1` -> `nif_peername/1`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "peername", arity = 1, cost = 3)]
pub fn bif_ps_peername_1(sref: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let st = slot.state.lock().expect("slot lock");
    match &*st {
        SockState::Stream(s) => Ok(ok_tuple(sockaddr_term(&s.peer))),
        SockState::Closed => Ok(err_atom("closed")),
        _ => Ok(err_atom("enotconn")),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:setopt/3, getopt/2
// ---------------------------------------------------------------------------

/// `prim_socket:setopt(SockRef, Option, Value) -> ok | {error, _}`
///
/// `Option` arrives raw as `{Level, Name}`. We model `{socket, reuseaddr}` on
/// the pre-bind raw socket (the common server option) and accept the rest
/// leniently. Truly-unknown option *shapes* are rejected.
///
/// OTP: `prim_socket.erl` `setopt/3` (via `enc_sockopt` + `nif_setopt/5`).
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "setopt", arity = 3, cost = 5)]
pub fn bif_ps_setopt_3(sref: Term, option: Term, value: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let (level, name) = match option.view() {
        ReprView::Tuple(e) if e.len() == 2 => (
            atom_name(&e[0]).map(str::to_string),
            atom_name(&e[1]).map(str::to_string),
        ),
        _ => {
            return Ok(err_invalid(Term::tuple(vec![
                atom("socket_option"),
                option,
            ])));
        }
    };
    let bool_val = match value.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    };
    match (level.as_deref(), name.as_deref()) {
        (Some("socket"), Some("reuseaddr")) => {
            if let (Some(b), SockState::Raw(sock)) = (bool_val, &*slot.state.lock().expect("slot"))
                && let Err(e) = sock.set_reuse_address(b)
            {
                return Ok(io_err(&e));
            }
            Ok(ok())
        }
        // Recognised-but-unmodelled options: accept (no DREAM consumer needs
        // them acted on yet). This mirrors the lenient stance the gen_tcp path
        // takes for unmodelled kernel options.
        (Some(_), Some(_)) => Ok(ok()),
        _ => Ok(err_invalid(Term::tuple(vec![
            atom("socket_option"),
            option,
        ]))),
    }
}

/// `prim_socket:getopt(SockRef, Option) -> {ok, Value} | {error, _}`
///
/// Handles the `{otp, domain}` query (used by `socket:bind` for the `any` /
/// `loopback` short forms) plus `{socket, type}` / `{socket, protocol}`. Other
/// options report `{error, {invalid, {socket_option, Option}}}`.
///
/// OTP: `prim_socket.erl` `getopt/2`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "getopt", arity = 2, cost = 5)]
pub fn bif_ps_getopt_2(sref: Term, option: Term) -> Result<Term, Exception> {
    let slot = match get_slot(&sref) {
        Some(s) => s,
        None => return Ok(err_atom("closed")),
    };
    let (level, name) = match option.view() {
        ReprView::Tuple(e) if e.len() == 2 => (
            atom_name(&e[0]).map(str::to_string),
            atom_name(&e[1]).map(str::to_string),
        ),
        _ => {
            return Ok(err_invalid(Term::tuple(vec![
                atom("socket_option"),
                option,
            ])));
        }
    };
    match (level.as_deref(), name.as_deref()) {
        (Some("otp"), Some("domain")) => {
            let d = match slot.domain {
                SockDomain::Inet => "inet",
                SockDomain::Inet6 => "inet6",
            };
            Ok(ok_tuple(atom(d)))
        }
        (Some("socket"), Some("type")) => {
            let t = match slot.typ {
                SockType::Stream => "stream",
                SockType::Dgram => "dgram",
            };
            Ok(ok_tuple(atom(t)))
        }
        (Some("socket"), Some("protocol")) => {
            let p = match slot.typ {
                SockType::Stream => "tcp",
                SockType::Dgram => "udp",
            };
            Ok(ok_tuple(atom(p)))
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

/// `prim_socket:cancel(SockRef, Op, Ref) -> ok | {error, _}`
///
/// DREAM completes wait-bearing ops via traps (never returning `select`), so a
/// pending async op the caller could cancel never exists on the DREAM side.
/// Report `ok` (nothing to cancel).
///
/// OTP: `prim_socket.erl` `cancel/3` -> `nif_cancel/3`.
#[dreamvm_bif_macro::bif(module = "prim_socket", name = "cancel", arity = 3, cost = 3)]
pub fn bif_ps_cancel_3(_sref: Term, _op: Term, _ref: Term) -> Result<Term, Exception> {
    Ok(ok())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn ref_key_roundtrips_through_mint() {
        let (t, key) = mint_ref();
        assert_eq!(ref_key(&t), Some(key));
    }
}
