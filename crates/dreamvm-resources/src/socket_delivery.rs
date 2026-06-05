//! Active-mode socket-message delivery registry.
//!
//! # What this is
//!
//! A process-global registry that bridges socket reader tasks (which live in
//! the socket BIF crates `dreamvm-bif-inet` / `dreamvm-bif-ssl`, where the
//! `OwnedReadHalf` / TLS `ReadHalf` are owned) to the scheduler's mailbox
//! delivery loop (`dreamvm-sched`). It is the socket analogue of
//! `dreamvm_port::PortTable::drain_port_messages`.
//!
//! # Why it lives here (layer placement)
//!
//! Active-mode delivery has two ends in different layers:
//!
//! - The **producer** is a tokio reader task spawned by `inet:setopts` /
//!   `ssl:setopts` (layer 6 / layer 7) when `{active, once | true | N}` is set.
//!   It reads the socket's read half and pushes [`SocketMessage`] values onto a
//!   channel.
//! - The **consumer** is the scheduler's `run_one` (layer 7), which drains the
//!   channel, converts each message to a BEAM mailbox term
//!   (`{tcp, Socket, Data}`, ...), enqueues it to the owner's mailbox, and wakes
//!   a parked owner.
//!
//! The producer and consumer crates do not (and must not) depend on each other:
//! `dreamvm-bif-inet` (6) cannot depend on `dreamvm-sched` (7), and the
//! scheduler should not pull `tokio-rustls` in by depending on
//! `dreamvm-bif-ssl`. `dreamvm-resources` (layer 5) is the lowest crate both
//! sides already depend on -- and a socket is exactly the kind of long-lived
//! `Resource<T>` whose async lifecycle this crate already exists to coordinate
//! (see the crate-level docs on the explicit-close / Drop hook). The registry
//! is therefore the layer-correct shared home: producers (6/7) and the consumer
//! (7) all reach it downward, with no inverted edge.
//!
//! The literal "put the table where `PortTable` lives" suggestion does not work
//! here: `PortTable` is in `dreamvm-port` (layer 7), which `dreamvm-bif-inet`
//! (layer 6) cannot depend on. Ports are opened by the runtime (layer 7);
//! sockets are opened inside the BIF crates, so the shared registry must sit
//! below them, not beside `PortTable`.
//!
//! # Sans-IO
//!
//! This module stays within the layer-5 sans-IO constraint (crate docs / ADR
//! 0002): it holds a `std::sync::mpsc::Receiver` and an active-mode state
//! machine. No tokio, no sockets, no `.await`. The tokio reader task that feeds
//! the channel lives in the socket BIF crates; the `std::sync::mpsc::Sender` it
//! holds is `Send` and works unchanged inside a spawned tokio task.
//!
//! # Active-mode semantics
//!
//! [`ActiveMode`] mirrors OTP's `inet_drv.c` active-state machine
//! (`INET_PASSIVE` / `INET_ACTIVE` / `INET_ONCE` / `INET_MULTI`):
//!
//! - `Passive`: no delivery (passive `recv` only). The default.
//! - `Once`: deliver exactly one message, then revert to `Passive`.
//! - `Multi(n)`: deliver `n` messages, then revert to `Passive` and emit a
//!   `{tcp_passive, S}` / `{ssl_passive, S}` notification.
//! - `True`: deliver continuously; never reverts.
//!
//! OTP: `INET_CHECK_ACTIVE_TO_PASSIVE` in
//! `erts/emulator/drivers/common/inet_drv.c:1552` decrements the active state on
//! each delivered data message; `INET_ONCE`/`INET_MULTI`/`INET_ACTIVE` constants
//! at `inet_drv.c:786-789`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;

use dreamvm_term::{Pid, Term};

/// A datum produced by a socket reader task, awaiting delivery to the owner.
///
/// The variants are transport-agnostic; the wrapping atom (`tcp` vs `ssl`) is
/// selected by the registration's [`SocketKind`], so one type serves both
/// `dreamvm-bif-inet` and `dreamvm-bif-ssl`.
///
/// OTP shapes (`inet_drv.c`): `{tcp, S, Data}` (`tcp_message`,
/// `inet_drv.c:3966`), `{tcp_closed, S}` (`tcp_closed_message`,
/// `inet_drv.c:4037`), `{tcp_error, S, Reason}` (`tcp_error_message`,
/// `inet_drv.c:4058`). SSL mirrors these as `{ssl, S, Data}` /
/// `{ssl_closed, S}` / `{ssl_error, S, Reason}` (`lib/ssl/src/ssl_gen_statem.erl`).
/// UDP delivers `{udp, S, IP, Port, Data}` (`gen_udp.erl` active-mode shape).
#[derive(Debug, Clone)]
pub enum SocketMessage {
    /// Inbound bytes arrived from the peer (TCP / SSL).
    Data(Vec<u8>),
    /// The peer closed the connection (read returned EOF).
    Closed,
    /// A read error occurred; the string is the POSIX-style reason atom name.
    Error(String),
    /// A UDP datagram arrived (active-mode `gen_udp`).
    ///
    /// Carried separately from `Data` because the `{udp, S, IP, Port, Data}`
    /// shape includes the sender address, which TCP's `{tcp, S, Data}` does not.
    Datagram {
        /// Sender address (IP + port).
        from: std::net::SocketAddr,
        /// Datagram payload bytes.
        data: Vec<u8>,
    },
}

/// Selects which atom family wraps delivered messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketKind {
    /// `gen_tcp` socket: `{tcp, ...}` family.
    Tcp,
    /// `ssl` socket: `{ssl, ...}` family.
    Ssl,
    /// `gen_udp` socket: `{udp, ...}` family.
    ///
    /// Active-mode delivery shape: `{udp, Socket, IP, Port, Data}`.
    /// OTP: `lib/kernel/src/gen_udp.erl` active-mode message format.
    Udp,
}

/// Active-mode state, mirroring OTP's `inet_drv.c` active-state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveMode {
    /// No delivery; passive `recv` only (the default).
    Passive,
    /// Deliver exactly one message, then revert to `Passive`.
    Once,
    /// Deliver `N` messages, then revert to `Passive` (+ a passive notification).
    Multi(u32),
    /// Deliver continuously; never reverts.
    True,
}

impl ActiveMode {
    /// Whether this mode currently delivers (i.e. is not `Passive`).
    pub fn is_active(&self) -> bool {
        !matches!(self, ActiveMode::Passive)
    }

    /// Apply OTP's `INET_CHECK_ACTIVE_TO_PASSIVE` transition after one data
    /// message has been delivered. Returns `true` if the transition to
    /// `Passive` just emitted a passive notification (only the `Multi(1) -> 0`
    /// edge does, matching `packet_passive_message`).
    ///
    /// OTP: `inet_drv.c:1554` -- `INET_ONCE` drops straight to `INET_PASSIVE`
    /// with no message; `INET_MULTI` decrements and, on reaching zero, reverts
    /// to passive AND calls `packet_passive_message` (`{tcp_passive, S}`).
    fn consume_one(&mut self) -> bool {
        match self {
            ActiveMode::Once => {
                *self = ActiveMode::Passive;
                false
            }
            ActiveMode::Multi(n) => {
                *n -= 1;
                if *n == 0 {
                    *self = ActiveMode::Passive;
                    true
                } else {
                    false
                }
            }
            ActiveMode::True | ActiveMode::Passive => false,
        }
    }
}

/// One registered active-capable socket.
struct SocketRegistration {
    /// Controlling process: target of all active-mode messages.
    owner: Pid,
    /// The socket term handle (`Repr::Resource`) that user code matches on as
    /// the `Socket` element of each message tuple.
    socket_term: Term,
    /// TCP vs TLS: selects the atom family.
    kind: SocketKind,
    /// Current active-mode state.
    active: ActiveMode,
    /// Channel from the reader task. `None` until a reader task is armed.
    rx: Option<Receiver<SocketMessage>>,
    /// `true` once a `Closed`/`Error` has been observed; further drains skip it.
    finished: bool,
}

/// A message ready for the scheduler to enqueue, with its destination owner and
/// the transport's atom family. Built by [`drain`] from buffered
/// [`SocketMessage`]s after applying the active-mode state machine.
pub struct PendingDelivery {
    /// Destination process.
    pub owner: Pid,
    /// The socket term (`Socket` element of the tuple).
    pub socket_term: Term,
    /// TCP or SSL atom family.
    pub kind: SocketKind,
    /// The payload to wrap.
    pub message: SocketMessage,
    /// `true` if a `{tcp_passive, S}` / `{ssl_passive, S}` notification must
    /// follow this data message (active:N reaching zero).
    pub emit_passive: bool,
}

/// Process-global registry. Keyed by a monotonically-issued registration id.
struct Registry {
    next_id: u64,
    sockets: HashMap<u64, SocketRegistration>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(Registry {
            next_id: 1,
            sockets: HashMap::new(),
        })
    })
}

/// Register a socket for active-mode delivery and return its registration id.
///
/// Called by the socket BIF crates when a socket is created. The socket starts
/// `Passive` with no reader task; [`arm`] attaches the reader channel and the
/// active mode when `setopts({active, _})` is issued.
pub fn register(owner: Pid, socket_term: Term, kind: SocketKind) -> u64 {
    let mut reg = registry().lock().expect("socket registry poisoned");
    let id = reg.next_id;
    reg.next_id += 1;
    reg.sockets.insert(
        id,
        SocketRegistration {
            owner,
            socket_term,
            kind,
            active: ActiveMode::Passive,
            rx: None,
            finished: false,
        },
    );
    id
}

/// Arm (or re-arm) active-mode delivery on a registered socket.
///
/// `rx` is the receiver end of the channel the reader task pushes onto; it is
/// supplied only the first time a reader task is spawned (subsequent re-arms
/// pass `None` to keep the existing channel). `owner` refreshes the controlling
/// process (a `controlling_process/2` may have re-targeted it).
///
/// Returns `false` if the id is unknown (socket already closed/deregistered).
pub fn arm(id: u64, active: ActiveMode, owner: Pid, rx: Option<Receiver<SocketMessage>>) -> bool {
    let mut reg = registry().lock().expect("socket registry poisoned");
    match reg.sockets.get_mut(&id) {
        Some(s) => {
            s.active = active;
            s.owner = owner;
            if rx.is_some() {
                s.rx = rx;
            }
            true
        }
        None => false,
    }
}

/// Read the current active mode of a registration, if it exists.
///
/// Used by `inet:getopts` / `ssl:getopts` to report the real `{active, _}`
/// state (rather than a hardcoded default). Returns `None` for an unknown id
/// (the socket was never armed): the caller reports the default `false`.
pub fn active_mode(id: u64) -> Option<ActiveMode> {
    let reg = registry().lock().expect("socket registry poisoned");
    reg.sockets.get(&id).map(|s| s.active)
}

/// Refresh just the owner pid (called by `controlling_process/2`).
///
/// Returns `false` if the id is unknown.
pub fn set_owner(id: u64, owner: Pid) -> bool {
    let mut reg = registry().lock().expect("socket registry poisoned");
    match reg.sockets.get_mut(&id) {
        Some(s) => {
            s.owner = owner;
            true
        }
        None => false,
    }
}

/// Remove a socket from the registry (on close / owner exit).
pub fn deregister(id: u64) {
    let mut reg = registry().lock().expect("socket registry poisoned");
    reg.sockets.remove(&id);
}

/// Drain all pending socket messages across every armed registration, applying
/// the active-mode state machine.
///
/// For each socket currently in an active mode, this pulls buffered messages
/// from its channel (non-blocking `try_recv`) and emits a [`PendingDelivery`]
/// per message until the active budget is exhausted (`Once` -> 1, `Multi(n)` ->
/// n, `True` -> all buffered). When `Multi` reaches zero, the corresponding
/// delivery carries `emit_passive = true`. A `Closed`/`Error` is delivered once
/// regardless of remaining budget and marks the socket finished.
///
/// Messages that arrive while a socket is `Passive` stay buffered in the channel
/// (they are not pulled), matching OTP: a passive socket queues nothing into the
/// mailbox; the data waits for the next `recv` or the next active arming.
///
/// Called once per scheduler slot. Never blocks.
pub fn drain() -> Vec<PendingDelivery> {
    let mut out = Vec::new();
    let mut reg = registry().lock().expect("socket registry poisoned");

    for s in reg.sockets.values_mut() {
        if s.finished {
            continue;
        }
        let Some(rx) = s.rx.as_ref() else {
            continue;
        };

        // Pull from the channel only while the socket is delivering. A passive
        // socket leaves everything (including a buffered close) in the channel
        // until it is re-armed -- matching OTP, where the close/error message is
        // an active-mode message queued only while the socket is active.
        while s.active.is_active() {
            let msg = match rx.try_recv() {
                Ok(m) => m,
                Err(_) => break, // empty or disconnected: nothing more right now.
            };

            match msg {
                SocketMessage::Data(bytes) => {
                    let emit_passive = s.active.consume_one();
                    out.push(PendingDelivery {
                        owner: s.owner.clone(),
                        socket_term: s.socket_term.clone(),
                        kind: s.kind,
                        message: SocketMessage::Data(bytes),
                        emit_passive,
                    });
                }
                SocketMessage::Datagram { from, data } => {
                    // UDP datagrams use the same active-mode budget as TCP data.
                    // Each datagram is one active-mode credit, matching OTP
                    // `inet_drv.c:1554` -- one message per credit regardless of
                    // whether the message is TCP data or a UDP datagram.
                    let emit_passive = s.active.consume_one();
                    out.push(PendingDelivery {
                        owner: s.owner.clone(),
                        socket_term: s.socket_term.clone(),
                        kind: s.kind,
                        message: SocketMessage::Datagram { from, data },
                        emit_passive,
                    });
                }
                close_or_err @ (SocketMessage::Closed | SocketMessage::Error(_)) => {
                    // A close/error is terminal: deliver once, mark finished, and
                    // stop pulling. OTP delivers `{tcp_closed, S}` then the socket
                    // produces no further active messages.
                    out.push(PendingDelivery {
                        owner: s.owner.clone(),
                        socket_term: s.socket_term.clone(),
                        kind: s.kind,
                        message: close_or_err,
                        emit_passive: false,
                    });
                    s.finished = true;
                    break;
                }
            }
        }
    }

    out
}

/// Build the BEAM mailbox term for a delivery's data/close/error message.
///
/// Shapes (OTP `inet_drv.c` / `ssl` / `gen_udp`):
/// - TCP `Data`  -> `{tcp, Socket, <<Data>>}`
/// - SSL `Data`  -> `{ssl, Socket, <<Data>>}`
/// - `Closed`    -> `{tcp_closed, Socket}` / `{ssl_closed, Socket}` / `{udp_closed, Socket}`
/// - `Error`     -> `{tcp_error, Socket, Reason}` / `{ssl_error, Socket, Reason}` / `{udp_error, Socket, Reason}`
/// - UDP `Datagram { from, data }` -> `{udp, Socket, IP, Port, <<Data>>}`
///
/// The `tcp`/`ssl`/`udp`/`*_closed`/`*_error` atoms are interned via the supplied
/// closure so this module stays free of an atom-table dependency.
pub fn message_term<F>(delivery: &PendingDelivery, mut atom: F) -> Term
where
    F: FnMut(&str) -> Term,
{
    use dreamvm_term::Repr;
    let (data_atom, closed_atom, error_atom) = match delivery.kind {
        SocketKind::Tcp => ("tcp", "tcp_closed", "tcp_error"),
        SocketKind::Ssl => ("ssl", "ssl_closed", "ssl_error"),
        SocketKind::Udp => ("udp", "udp_closed", "udp_error"),
    };
    match &delivery.message {
        SocketMessage::Data(bytes) => Term(Repr::Tuple(vec![
            atom(data_atom),
            delivery.socket_term.clone(),
            Term(Repr::Binary(bytes.clone())),
        ])),
        SocketMessage::Datagram { from, data } => {
            // OTP: `{udp, Socket, IP, Port, Data}`
            // `lib/kernel/src/gen_udp.erl` active-mode message shape.
            let ip_tuple = sockaddr_ip_to_term(from.ip());
            let port_term = Term(Repr::Int(from.port() as i64));
            Term(Repr::Tuple(vec![
                atom(data_atom),
                delivery.socket_term.clone(),
                ip_tuple,
                port_term,
                Term(Repr::Binary(data.clone())),
            ]))
        }
        SocketMessage::Closed => Term(Repr::Tuple(vec![
            atom(closed_atom),
            delivery.socket_term.clone(),
        ])),
        SocketMessage::Error(reason) => Term(Repr::Tuple(vec![
            atom(error_atom),
            delivery.socket_term.clone(),
            atom(reason),
        ])),
    }
}

/// Convert an `IpAddr` to an OTP-style IP-address tuple term.
///
/// IPv4: `{A, B, C, D}`. IPv6: `{S0, .., S7}`.
fn sockaddr_ip_to_term(ip: std::net::IpAddr) -> Term {
    use dreamvm_term::Repr;
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            Term(Repr::Tuple(vec![
                Term(Repr::Int(o[0] as i64)),
                Term(Repr::Int(o[1] as i64)),
                Term(Repr::Int(o[2] as i64)),
                Term(Repr::Int(o[3] as i64)),
            ]))
        }
        std::net::IpAddr::V6(v6) => {
            let segs = v6.segments();
            Term(Repr::Tuple(
                segs.iter().map(|&s| Term(Repr::Int(s as i64))).collect(),
            ))
        }
    }
}

/// Build the `{tcp_passive, Socket}` / `{ssl_passive, Socket}` /
/// `{udp_passive, Socket}` notification term.
///
/// OTP: `packet_passive_message` (`inet_drv.c:4190`), emitted when an active:N
/// socket reverts to passive. For UDP the message is `{udp_passive, Socket}`,
/// matching `lib/kernel/src/gen_udp.erl` active-mode passive notification.
pub fn passive_term<F>(delivery: &PendingDelivery, mut atom: F) -> Term
where
    F: FnMut(&str) -> Term,
{
    use dreamvm_term::Repr;
    let passive_atom = match delivery.kind {
        SocketKind::Tcp => "tcp_passive",
        SocketKind::Ssl => "ssl_passive",
        SocketKind::Udp => "udp_passive",
    };
    Term(Repr::Tuple(vec![
        atom(passive_atom),
        delivery.socket_term.clone(),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// The registry is process-global, and `drain()` pulls from every armed
    /// socket. Parallel tests would race on that shared state (one test's
    /// `drain()` draining another's channel). Serialise the registry tests
    /// behind a lock so each runs against a quiescent registry.
    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn test_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    fn dummy_socket_term() -> Term {
        // An atom stands in for the resource handle in unit tests; the registry
        // does not interpret the term, it only carries it through.
        Term::atom(erly_symbols::Atom::from_utf8(b"socket_handle").expect("atom"))
    }

    #[test]
    fn passive_socket_buffers_and_delivers_nothing() {
        let _g = test_lock();
        let (tx, rx) = channel();
        let id = register(test_pid(1), dummy_socket_term(), SocketKind::Tcp);
        arm(id, ActiveMode::Passive, test_pid(1), Some(rx));
        tx.send(SocketMessage::Data(b"hello".to_vec())).unwrap();

        let delivered = drain();
        assert!(
            delivered.iter().all(|d| !pid_eq(&d.owner, &test_pid(1))),
            "passive socket must deliver nothing"
        );
        deregister(id);
    }

    #[test]
    fn active_once_delivers_exactly_one_then_reverts() {
        let _g = test_lock();
        let (tx, rx) = channel();
        let id = register(test_pid(2), dummy_socket_term(), SocketKind::Tcp);
        arm(id, ActiveMode::Once, test_pid(2), Some(rx));
        tx.send(SocketMessage::Data(b"a".to_vec())).unwrap();
        tx.send(SocketMessage::Data(b"b".to_vec())).unwrap();

        let first = drain();
        let mine: Vec<_> = first
            .iter()
            .filter(|d| pid_eq(&d.owner, &test_pid(2)))
            .collect();
        assert_eq!(mine.len(), 1, "active:once delivers exactly one");
        assert!(!mine[0].emit_passive, "once does not emit a passive notice");

        // Second drain: socket is now passive, second message stays buffered.
        let second = drain();
        assert!(
            second.iter().all(|d| !pid_eq(&d.owner, &test_pid(2))),
            "after once, socket is passive: no further delivery"
        );
        deregister(id);
    }

    #[test]
    fn active_multi_counts_down_and_emits_passive() {
        let _g = test_lock();
        let (tx, rx) = channel();
        let id = register(test_pid(3), dummy_socket_term(), SocketKind::Tcp);
        arm(id, ActiveMode::Multi(2), test_pid(3), Some(rx));
        tx.send(SocketMessage::Data(b"1".to_vec())).unwrap();
        tx.send(SocketMessage::Data(b"2".to_vec())).unwrap();
        tx.send(SocketMessage::Data(b"3".to_vec())).unwrap();

        let delivered: Vec<_> = drain()
            .into_iter()
            .filter(|d| pid_eq(&d.owner, &test_pid(3)))
            .collect();
        assert_eq!(delivered.len(), 2, "active:2 delivers exactly two");
        assert!(!delivered[0].emit_passive, "first does not emit passive");
        assert!(
            delivered[1].emit_passive,
            "second (count -> 0) emits a passive notice"
        );
        deregister(id);
    }

    #[test]
    fn active_true_delivers_all_buffered() {
        let _g = test_lock();
        let (tx, rx) = channel();
        let id = register(test_pid(4), dummy_socket_term(), SocketKind::Tcp);
        arm(id, ActiveMode::True, test_pid(4), Some(rx));
        for i in 0..5 {
            tx.send(SocketMessage::Data(vec![i])).unwrap();
        }
        let delivered: Vec<_> = drain()
            .into_iter()
            .filter(|d| pid_eq(&d.owner, &test_pid(4)))
            .collect();
        assert_eq!(delivered.len(), 5, "active:true delivers all buffered");
        deregister(id);
    }

    #[test]
    fn closed_is_terminal() {
        let _g = test_lock();
        let (tx, rx) = channel();
        let id = register(test_pid(5), dummy_socket_term(), SocketKind::Tcp);
        arm(id, ActiveMode::True, test_pid(5), Some(rx));
        tx.send(SocketMessage::Data(b"x".to_vec())).unwrap();
        tx.send(SocketMessage::Closed).unwrap();
        tx.send(SocketMessage::Data(b"never".to_vec())).unwrap();

        let delivered: Vec<_> = drain()
            .into_iter()
            .filter(|d| pid_eq(&d.owner, &test_pid(5)))
            .collect();
        // Data then Closed; the post-close data is never delivered.
        assert_eq!(delivered.len(), 2);
        assert!(matches!(delivered[0].message, SocketMessage::Data(_)));
        assert!(matches!(delivered[1].message, SocketMessage::Closed));

        // Subsequent drains yield nothing (finished).
        let after = drain();
        assert!(after.iter().all(|d| !pid_eq(&d.owner, &test_pid(5))));
        deregister(id);
    }

    fn pid_eq(a: &Pid, b: &Pid) -> bool {
        a.inner() == b.inner()
    }
}
