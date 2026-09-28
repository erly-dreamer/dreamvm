//! BIF bodies for `gen_udp:*` and the multicast/gethostbyname extensions to
//! `inet:*`.
//!
//! ## Design
//!
//! [`crate::resource::DatagramSocket`] is the backing type: a
//! `tokio::net::UdpSocket` for the inet families, a `tokio::net::UnixDatagram`
//! for a `{local, Path}` socket. Both live in one `UdpSocketState` resource in
//! a registry owned by the current VM, so the whole datagram machinery --
//! passive receive, the active-mode reader, the soft-option store, the wire
//! counters, the owner-EOL sweep -- is written once and only the family-specific
//! construction, peer rendering, and IP-level options branch. Async BIFs
//! (`send/3,4`, `recv/2,3`) trap via `trap_io`; sync
//! BIFs (`open`, `close`, and default-only `controlling_process`) do not.
//!
//! ## Active mode
//!
//! `inet:setopts({active, _})` arms a tokio reader task that pumps
//! `{udp, Socket, IP, Port, Data}` messages, or the six-element form with
//! ancillary IP control values, into the `socket_delivery` registry, from where
//! the scheduler delivers them to the controlling process.
//! Message atoms differ from TCP: `udp` / `udp_closed` / `udp_error` /
//! `udp_passive`. The `SocketKind::Udp` variant in
//! `dreamvm_resources::socket_delivery` carries the right atoms.
//!
//! ## Multicast
//!
//! `inet:setopts` on a UDP socket now handles:
//! `{add_membership, Membership}`, `{drop_membership, Membership}`, multicast
//! lifetime/loop options, and outbound-interface selection. Membership is
//! `{GroupV4, InterfaceV4}` for IPv4 and `{GroupV6, InterfaceIndex}` for IPv6,
//! matching `prim_inet`'s public value shapes. These call the socket's
//! synchronous `setsockopt` helpers (the kernel calls are not async).
//!
//! ## `inet:gethostbyname/{1,2,3}` and timer form
//!
//! Implemented via `tokio::net::lookup_host` (uses the OS `getaddrinfo`). Returns
//! `{ok, Hostent}` on success, `{error, nxdomain}` on failure. The `Hostent`
//! record is `{hostent, Name, Aliases, AddrType, Length, AddrList}` matching
//! OTP's `lib/kernel/include/inet.hrl`.
//!
//! ## OTP BIF surface
//!
//! - `gen_udp:open/1,2`
//! - `gen_udp:close/1`
//! - `gen_udp:send/3,4`
//! - `gen_udp:recv/2,3`
//! - `gen_udp:controlling_process/2` (direct BIF in the default composition,
//!   scheduler transaction in the selected composition)
//! - `inet:gethostbyname/1,2,3` and `gethostbyname_tm/3`
//! - Multicast setopts via `inet:setopts/2`

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::io::{IoSlice, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::os::fd::AsRawFd;
use std::sync::Mutex as StdMutex;
use std::sync::{Arc, Mutex};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeCallInstallRejection,
    TermRefWalkControl, TermRefWalkEdge, TermRefWalkEvent, TermRefWalkVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::{self, ActiveMode, SocketKind};
use dreamvm_resources::socket_delivery::{DatagramAncillary, DatagramFrom};
use dreamvm_term::Pid;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermBuildRejection;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(any(target_os = "linux", target_os = "android"))]
use tokio::io::Interest;
use tokio::net::UdpSocket;
use tokio::sync::Mutex as TokioMutex;

use crate::atoms::{
    atom_badarg, atom_closed, atom_eafnosupport, atom_einval, atom_error, atom_local,
    atom_no_runtime, atom_nxdomain, atom_ok, atom_tclass, atom_timeout, atom_tos, atom_ttl,
};
use crate::resource::{DatagramSocket, Endpoint};
use crate::trap::trap_io;
use crate::trap::trap_io_build;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::trap::{InetTrapAdmission, InetTrapAdmissionError};

// ---------------------------------------------------------------------------
// Resource type
// ---------------------------------------------------------------------------

/// The descriptor identity visible at the classic UDP boundary.
///
/// A reconnect mutates the kernel association in several syscalls. The
/// published snapshot keeps synchronous `peername` and `sockname` observers on
/// one side of that transition: they see the old pair while `transitioning` is
/// set, then the final peer and live local address together.
struct UdpConnectionState {
    transitioning: bool,
    reader_receiving: bool,
    peer: Option<Endpoint>,
    local: Option<Endpoint>,
}

/// Shared reconnect coordination for one datagram descriptor.
struct UdpReconnect {
    state: Mutex<UdpConnectionState>,
    /// Admits one reconnect lifecycle at a time, including its reader pause.
    serial: TokioMutex<()>,
    /// Excludes passive descriptor operations while reconnect mutates the fd.
    io_gate: tokio::sync::RwLock<()>,
    /// Wakes the active reader both to pause and to resume.
    changed: tokio::sync::Notify,
    /// Acknowledges that the active reader has canceled its receive future.
    reader_quiesced: tokio::sync::Notify,
}

/// Shared mutable state for a datagram socket (inet or Unix-domain).
///
/// A single `Arc<tokio::sync::Mutex<Option<Arc<DatagramSocket>>>>` holds the
/// socket. We store an `Arc<DatagramSocket>` (not the socket directly) so the
/// active-mode reader task can clone the `Arc` and use it without holding the
/// outer mutex across an `await`. This mirrors the pattern `ListenerCell` uses
/// for TCP listeners.
///
/// A datagram socket does not split into half-duplex halves the way `TcpStream`
/// does; sends and receives use the same handle, and tokio's datagram types are
/// internally arc-friendly -- but not `Clone`. We wrap in `Arc` so both the BIF
/// callers and the reader task can share the handle without ownership transfer.
#[derive(Clone)]
pub(crate) struct UdpInner {
    /// The live socket (None after close).
    ///
    /// This async mutex serializes concurrent passive `send`/`recv`/`connect`
    /// on one socket (each holds the guard across its `.await`), so it must not
    /// be touched from a synchronous context that cannot afford to wait.
    pub(crate) socket: Arc<TokioMutex<Option<Arc<DatagramSocket>>>>,
    /// A lock-free handle to the same socket, held for the socket's whole
    /// lifetime, used only by synchronous `setsockopt`/`getsockopt` option
    /// paths.
    ///
    /// The inet driver applies socket options directly on the port's fd
    /// (`inet_drv.c:inet_set_opts`); a receive in progress never blocks a
    /// `setopts` control op, and `setsockopt` returns `EINVAL` only when the
    /// kernel rejects the value, never because the socket is busy. Reading the
    /// fd through [`Self::socket`]'s `try_lock` reproduced OTP's `EINVAL`
    /// semantics only when the lock was free; under scheduler load the
    /// active-mode reader's start-up clone or a concurrent passive receive
    /// leaves the lock held, and a valid `setopts` spuriously returned
    /// `{error, einval}`. Keeping the `Arc<DatagramSocket>` alive here (rather
    /// than a bare `RawFd`) applies options without locking and without an
    /// fd-reuse race: the fd stays open until every `UdpInner` clone drops.
    pub(crate) sock_handle: Arc<DatagramSocket>,
    /// One transition authority for the kernel association and its published
    /// peer/local observation. See [`UdpConnectionState`].
    reconnect: Arc<UdpReconnect>,
    /// Broadcast wakeup for everything parked on this socket, fired once by
    /// [`udp_socket_close`].
    ///
    /// Every receive path clones an `Arc<DatagramSocket>` out of
    /// [`Self::socket`] (or reads [`Self::sock_handle`]) and then awaits on the
    /// clone. That clone keeps the descriptor open on its own, so closing the
    /// socket does not end a receive already in flight: without an explicit
    /// wakeup a `gen_udp:recv/2` or `gen_sctp:recv/1` parked in another process
    /// sits on an fd no BEAM process can reach again, where OTP answers each of
    /// them `{error, closed}`.
    ///
    /// `notify_waiters`, not `notify_one`: a close is a state transition every
    /// waiter must observe, and the active-mode reader is no longer the only
    /// one. `notify_waiters` reaches only waiters *already* registered and
    /// stores no permit for later ones, so it is paired with [`Self::closed`],
    /// which a waiter consults after arming.
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
    /// Whether [`udp_socket_close`] has run, for waiters that arrive after
    /// [`Self::shutdown`] has already fired.
    ///
    /// Set before the notification, and read by each waiter *after* it has
    /// armed its `Notified`. Either the waiter observes the flag, or it was
    /// already registered when `notify_waiters` ran; a close landing in the gap
    /// cannot be missed by both.
    ///
    /// The listener cells encode the same state as "the cell is empty" instead.
    /// A datagram socket cannot: [`Self::socket`] is behind an *async* mutex and
    /// `gen_udp:close/1` is a synchronous BIF, so close has no way to take the
    /// descriptor out of it.
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// Local address captured at bind time, retained only as a fallback when
    /// the live descriptor cannot answer `getsockname(2)`.
    ///
    /// Used by tests and the `inet:port/1` / `inet:sockname/1` dispatch paths
    /// once UDP socket lookup is wired. Present in `UdpInner` rather than only
    /// on `UdpSocketState` so the active-mode reader task can access it without
    /// going through the resource table.
    #[allow(dead_code)]
    pub(crate) local_addr: Option<Endpoint>,
    /// Live `{mode, binary | list}` flag, shared with the active-mode reader
    /// task so a `setopts({mode, _})` mid-stream is honoured on the next
    /// datagram. `true` = binary, `false` = list (OTP `gen_udp` default).
    pub(crate) binary_mode: Arc<std::sync::atomic::AtomicBool>,
    /// Live classic `{deliver, term | port}` selector for active datagrams.
    pub(crate) deliver_term: Arc<std::sync::atomic::AtomicBool>,
    /// Live `{header, N}` prefix split used by port-protocol delivery.
    pub(crate) header: Arc<std::sync::atomic::AtomicU32>,
    /// Per-socket wire counters shared by passive and active I/O paths.
    pub(crate) stats: Arc<crate::resource::SocketStats>,
    /// Enabled per-datagram receive controls. A zero mask uses Tokio's normal
    /// `recv_from` path; non-zero selects `recvmsg` so control messages remain
    /// available to the BEAM result.
    receive_control: Arc<std::sync::atomic::AtomicU8>,
    /// Wakes an active reader so a live receive-control option change takes
    /// effect before the next datagram is consumed.
    receive_control_changed: Arc<tokio::sync::Notify>,
    /// Live active-mode delivery budget for the reader task: `-1` unlimited
    /// (`{active, true}`), `0` passive, `N > 0` datagrams still deliverable.
    ///
    /// The datagram counterpart of [`crate::resource::SocketInner::active_budget`].
    /// A TCP reader may keep draining the descriptor while passive because the
    /// bytes it reads stay in the shared `recv_buf` a passive `recv` also reads
    /// from. A datagram has no such shared holding area -- once `recvfrom(2)`
    /// consumes it, it is out of the kernel queue -- so a UDP reader that kept
    /// reading past an `{active, false}` `setopts` swallowed exactly the
    /// datagrams the following `gen_udp:recv/3` was waiting for. The reader
    /// therefore *parks* on a zero budget, leaving the datagram in the kernel
    /// receive queue where the passive path finds it, which is also where OTP's
    /// driver leaves it: `inet_drv.c` deselects `FD_READ` on a passive
    /// descriptor and re-selects on the next `recv` command.
    pub(crate) active_budget: Arc<std::sync::atomic::AtomicI64>,
    /// Wakes a parked reader when [`Self::active_budget`] changes, so a
    /// re-arm to an active mode resumes reading without waiting for a datagram
    /// that the parked reader is not watching for.
    pub(crate) arm_changed: Arc<tokio::sync::Notify>,
    /// Datagrams the reader had already taken off the descriptor when the
    /// socket went passive underneath it.
    ///
    /// The budget is re-read *after* the receive completes, so the one datagram
    /// that can be in flight across an `{active, false}` `setopts` is handed to
    /// the passive path here instead of being pushed into a delivery channel
    /// that a passive registration no longer drains. Bounded by construction:
    /// the reader parks immediately afterwards, so at most one datagram per
    /// active-to-passive transition lands here.
    parked: Arc<Mutex<VecDeque<ReceivedDatagram>>>,
    /// Reusable receive buffer for the passive path.
    ///
    /// A datagram has to land somewhere `recvfrom(2)` can write, and the
    /// buffer has to be big enough for the largest datagram the socket can
    /// deliver, so it is allocated at the IPv4 maximum. Allocating that
    /// 64 KiB afresh per datagram costs more than the receive itself:
    /// `vec![0u8; 65536]` zero-fills memory the kernel is about to overwrite,
    /// and a paired interleaved A/B over loopback measured 1511 ns per
    /// datagram with a fresh buffer against 887 ns reusing one, a 41%
    /// reduction on a 64-byte payload.
    ///
    /// Passive receives already serialize on [`Self::socket`], so this lock is
    /// uncontended; it exists to make the shared buffer's exclusivity explicit
    /// rather than to provide it. The active-mode reader task does not use
    /// this field -- it owns a buffer for the lifetime of its loop.
    recv_scratch: Arc<TokioMutex<Vec<u8>>>,
}

/// The receive-buffer size, the largest datagram an IPv4 socket can deliver.
const RECV_BUFFER_BYTES: usize = 65536;

/// Allocate one receive buffer.
fn recv_buffer() -> Vec<u8> {
    vec![0u8; RECV_BUFFER_BYTES]
}

const RECV_CONTROL_TOS: u8 = 1 << 0;
const RECV_CONTROL_TTL: u8 = 1 << 1;
const RECV_CONTROL_TCLASS: u8 = 1 << 2;

/// The error a closed socket reports to a receive, in flight or not.
///
/// `UnexpectedEof` is what [`io_error_term`] maps to the atom `closed`, which
/// is what OTP's `gen_udp:recv/2,3` answers on a socket that was closed under
/// it (`prim_inet:recvfrom` over a dead port).
fn socket_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "udp socket is closed")
}

impl UdpInner {
    /// Whether the socket has been closed. See [`Self::closed`] for why every
    /// caller must arm its `shutdown.notified()` *before* asking.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Read the last complete peer publication.
    fn connected_peer(&self) -> Option<Endpoint> {
        self.reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned")
            .peer
            .clone()
    }

    /// Replace only the published peer. This is retained for the focused
    /// captured-resource test; production reconnect publishes peer and local
    /// together through [`UdpReconnectTransition::publish`].
    #[cfg(test)]
    fn replace_connected_peer(&self, peer: Option<Endpoint>) {
        self.reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned")
            .peer = peer;
    }

    /// Observe the descriptor's local endpoint without crossing an in-flight
    /// reconnect. The short synchronous lock linearizes an idle `getsockname`
    /// before reconnect begins, or returns the last publication while it runs.
    fn observed_local_endpoint(&self) -> Option<Endpoint> {
        let mut state = self
            .reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned");
        if state.transitioning {
            return state.local.clone().or_else(|| self.local_addr.clone());
        }
        let observed = self
            .sock_handle
            .local_endpoint()
            .or_else(|| state.local.clone())
            .or_else(|| self.local_addr.clone());
        state.local = observed.clone();
        observed
    }

    /// Mark the active reader as owning an in-flight receive, unless reconnect
    /// has already requested a pause.
    fn begin_active_receive(&self) -> bool {
        let mut state = self
            .reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned");
        if state.transitioning {
            return false;
        }
        debug_assert!(!state.reader_receiving, "one active UDP reader per socket");
        state.reader_receiving = true;
        true
    }

    /// Release active-reader ownership and acknowledge a reconnect pause.
    fn end_active_receive(&self) {
        let notify = {
            let mut state = self
                .reconnect
                .state
                .lock()
                .expect("udp reconnect state poisoned");
            state.reader_receiving = false;
            state.transitioning
        };
        if notify {
            self.reconnect.reader_quiesced.notify_waiters();
        }
    }

    /// Wait until an active receive selected the reconnect notification and
    /// dropped its datagram future. No synchronous lock crosses the await.
    pub(crate) async fn wait_active_reader_quiescent(&self) {
        loop {
            let quiesced = self.reconnect.reader_quiesced.notified();
            tokio::pin!(quiesced);
            quiesced.as_mut().enable();
            if !self
                .reconnect
                .state
                .lock()
                .expect("udp reconnect state poisoned")
                .reader_receiving
            {
                return;
            }
            quiesced.await;
        }
    }

    /// Start one cancellation-safe reconnect publication.
    fn begin_reconnect(&self) -> UdpReconnectTransition {
        {
            let mut state = self
                .reconnect
                .state
                .lock()
                .expect("udp reconnect state poisoned");
            debug_assert!(!state.transitioning, "reconnects are write-gate serialized");
            state.transitioning = true;
        }
        self.reconnect.changed.notify_waiters();
        UdpReconnectTransition {
            inner: self.clone(),
            published: false,
            rearmed: false,
        }
    }

    fn reconnecting(&self) -> bool {
        self.reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned")
            .transitioning
    }

    /// Admit one ordinary descriptor operation on a complete old-or-new
    /// association. The fair Tokio read/write lock makes a queued reconnect
    /// writer block later operations; the state check covers the interval
    /// after reconnect marks itself but before it acquires that write lock.
    async fn lock_descriptor_io(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        loop {
            let changed = self.reconnect.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let guard = self.reconnect.io_gate.read().await;
            if !self.reconnecting() {
                return guard;
            }
            drop(guard);
            changed.await;
        }
    }

    fn receives_control(&self) -> bool {
        self.receive_control
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
    }

    fn set_receive_control(&self, bit: u8, enabled: bool) {
        if enabled {
            self.receive_control
                .fetch_or(bit, std::sync::atomic::Ordering::AcqRel);
        } else {
            self.receive_control
                .fetch_and(!bit, std::sync::atomic::Ordering::AcqRel);
        }
        self.receive_control_changed.notify_one();
    }

    /// Publish the reader's delivery budget for `mode` and wake a parked
    /// reader. Called on every arm and re-arm, including the transition to
    /// `Passive`, which is what makes the reader stop draining the descriptor.
    pub(crate) fn arm_budget(&self, mode: ActiveMode) {
        self.active_budget.store(
            crate::resource::active_budget_for(mode),
            std::sync::atomic::Ordering::SeqCst,
        );
        self.arm_changed.notify_one();
    }

    /// Hand a datagram the reader took off the descriptor to the passive path.
    fn park_datagram(&self, datagram: ReceivedDatagram) {
        self.parked
            .lock()
            .expect("udp parked-datagram mutex poisoned")
            .push_back(datagram);
    }

    /// Take the oldest datagram a reader parked on an active-to-passive
    /// transition, if any. The passive receive consults this before touching
    /// the descriptor so the in-flight datagram keeps its arrival order.
    fn take_parked(&self) -> Option<ReceivedDatagram> {
        self.parked
            .lock()
            .expect("udp parked-datagram mutex poisoned")
            .pop_front()
    }

    /// Build the delivery message for one received datagram, honouring the live
    /// `{deliver, _}`, `{mode, _}`, and `{header, _}` options.
    fn datagram_message(
        &self,
        (peer, ancillary, data): ReceivedDatagram,
    ) -> socket_delivery::SocketMessage {
        let port_peer_prefix = encode_udp_port_peer(&peer);
        let from = match peer {
            Endpoint::Inet(addr) => DatagramFrom::Inet(addr),
            Endpoint::Unix(path) => DatagramFrom::Unix(path),
        };
        // Read the live `{mode, _}` flag so a `setopts({mode, _})` mid-stream
        // is honoured on the next datagram.
        let list_mode = !self.binary_mode.load(std::sync::atomic::Ordering::Relaxed);
        if self.deliver_term.load(std::sync::atomic::Ordering::Relaxed) {
            socket_delivery::SocketMessage::Datagram {
                from,
                data,
                ancillary,
                list: list_mode,
            }
        } else {
            let mut raw = port_peer_prefix;
            raw.extend_from_slice(&data);
            socket_delivery::SocketMessage::PortData {
                data: raw,
                list: list_mode,
                header: self.header.load(std::sync::atomic::Ordering::Relaxed),
            }
        }
    }
}

/// A reconnect transition that cannot strand the active reader if its trap is
/// canceled. Normal completion publishes once, releases the async I/O gate,
/// then rearms. Drop recovers the descriptor's live peer/local snapshot and
/// wakes the reader without awaiting.
struct UdpReconnectTransition {
    inner: UdpInner,
    published: bool,
    rearmed: bool,
}

impl UdpReconnectTransition {
    /// Publish one terminal peer/local pair if close has not linearized first.
    ///
    /// Close stores its flag while holding this same state mutex. Therefore a
    /// reconnect either commits one complete pair before close, or observes
    /// close here and leaves the last publication untouched.
    fn publish(&mut self, peer: Option<Endpoint>) -> bool {
        let live_local = self.inner.sock_handle.local_endpoint();
        let mut state = self
            .inner
            .reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned");
        self.published = true;
        if self.inner.is_closed() {
            return false;
        }
        state.peer = peer;
        state.local = live_local
            .or_else(|| state.local.clone())
            .or_else(|| self.inner.local_addr.clone());
        true
    }

    fn rearm(&mut self) {
        {
            let mut state = self
                .inner
                .reconnect
                .state
                .lock()
                .expect("udp reconnect state poisoned");
            state.transitioning = false;
        }
        self.inner.reconnect.changed.notify_waiters();
        self.rearmed = true;
    }
}

impl Drop for UdpReconnectTransition {
    fn drop(&mut self) {
        if !self.published {
            let peer = self.inner.sock_handle.peer_endpoint();
            self.publish(peer);
        }
        if !self.rearmed {
            self.rearm();
        }
    }
}

/// Per-datagram IP options accepted by `gen_udp:send/5`.
///
/// OTP's inet driver reserves room for at most two control messages: one
/// traffic-class value (`tos` or `tclass`) and one `ttl`. We retain the first
/// value for a repeated key, matching the kernel behavior observed through
/// OTP 29 on Linux.
#[derive(Clone, Copy, Default)]
struct SendAncillary {
    tos: Option<u8>,
    ttl: Option<u8>,
    tclass: Option<u8>,
    count: usize,
}

type ReceivedDatagram = (Endpoint, Vec<DatagramAncillary>, Vec<u8>);

/// Resource wrapper for `UdpInner` -- stored in `Resource<UdpSocketState>`.
pub struct UdpSocketState {
    inner: UdpInner,
    /// Controlling process pid (target of active-mode messages).
    owner: Mutex<Option<Pid>>,
    /// Active-mode delivery registration id (set on first `setopts({active,_})`
    /// with a known owner).
    delivery_id: Mutex<Option<u64>>,
    /// The mirrored inet options (`buffer`, `priority`, the recbuf-tracking
    /// flag, `{mode, _}`, ...). UDP sockets have no TCP
    /// `SocketState`, so `inet:getopts` reads these from here. The `binary_mode`
    /// here mirrors the live `inner.binary_mode` atomic (the atomic stays
    /// authoritative for the reader task; this copy keeps `getopts` coherent
    /// without the atomic load when the snapshot path is taken).
    soft_opts: Mutex<crate::resource::SoftOpts>,
}

impl UdpSocketState {
    pub fn with_mode(
        socket: DatagramSocket,
        owner: Option<Pid>,
        binary_mode: bool,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let local_addr = socket.local_endpoint();
        let soft_opts = crate::resource::SoftOpts {
            binary_mode,
            ..Default::default()
        };
        let stats = Arc::new(crate::resource::SocketStats::new(Arc::clone(
            &io_accounting,
        )));
        let socket_arc = Arc::new(socket);
        let reconnect = Arc::new(UdpReconnect {
            state: Mutex::new(UdpConnectionState {
                transitioning: false,
                reader_receiving: false,
                peer: None,
                local: local_addr.clone(),
            }),
            serial: TokioMutex::new(()),
            io_gate: tokio::sync::RwLock::new(()),
            changed: tokio::sync::Notify::new(),
            reader_quiesced: tokio::sync::Notify::new(),
        });
        Self {
            inner: UdpInner {
                socket: Arc::new(TokioMutex::new(Some(Arc::clone(&socket_arc)))),
                sock_handle: socket_arc,
                reconnect,
                shutdown: Arc::new(tokio::sync::Notify::new()),
                closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                local_addr,
                binary_mode: Arc::new(std::sync::atomic::AtomicBool::new(binary_mode)),
                deliver_term: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                header: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                stats,
                receive_control: Arc::new(std::sync::atomic::AtomicU8::new(0)),
                receive_control_changed: Arc::new(tokio::sync::Notify::new()),
                active_budget: Arc::new(std::sync::atomic::AtomicI64::new(0)),
                arm_changed: Arc::new(tokio::sync::Notify::new()),
                parked: Arc::new(Mutex::new(VecDeque::new())),
                recv_scratch: Arc::new(TokioMutex::new(recv_buffer())),
            },
            owner: Mutex::new(owner),
            delivery_id: Mutex::new(None),
            soft_opts: Mutex::new(soft_opts),
        }
    }

    /// Snapshot the soft-option store (for `inet:getopts`).
    pub(crate) fn soft_opts(&self) -> crate::resource::SoftOpts {
        self.soft_opts
            .lock()
            .expect("udp soft_opts poisoned")
            .clone()
    }

    /// Mutate the soft-option store under the lock.
    pub(crate) fn update_soft_opts(&self, f: impl FnOnce(&mut crate::resource::SoftOpts)) {
        let mut opts = self.soft_opts.lock().expect("udp soft_opts poisoned");
        f(&mut opts);
        self.inner
            .binary_mode
            .store(opts.binary_mode, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .deliver_term
            .store(opts.deliver_term, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .header
            .store(opts.header, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn clone_inner(&self) -> UdpInner {
        self.inner.clone()
    }

    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("owner mutex poisoned").clone()
    }

    pub(crate) fn stats_snapshot(&self) -> crate::resource::StatsSnapshot {
        self.inner.stats.snapshot()
    }

    pub(crate) fn set_owner(&self, pid: Pid) {
        *self.owner.lock().expect("owner mutex poisoned") = Some(pid);
    }

    pub(crate) fn delivery_id(&self) -> Option<u64> {
        *self.delivery_id.lock().expect("delivery_id mutex poisoned")
    }

    pub(crate) fn set_delivery_id(&self, id: u64) {
        *self.delivery_id.lock().expect("delivery_id mutex poisoned") = Some(id);
    }

    pub(crate) fn binary_mode(&self) -> bool {
        self.inner
            .binary_mode
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn set_binary_mode(&self, binary: bool) {
        self.inner
            .binary_mode
            .store(binary, std::sync::atomic::Ordering::Relaxed);
        self.update_soft_opts(|so| so.binary_mode = binary);
    }

    pub(crate) fn connected_peer(&self) -> Option<Endpoint> {
        self.inner.connected_peer()
    }

    #[cfg(test)]
    pub(crate) fn replace_connected(&self, peer: Option<Endpoint>) {
        self.inner.replace_connected_peer(peer);
    }
}

// ---------------------------------------------------------------------------
// Per-VM resource table
// ---------------------------------------------------------------------------

/// Live UDP resources owned by one VM.
pub struct UdpRegistry {
    sockets: StdMutex<HashMap<usize, Resource<UdpSocketState>>>,
}

impl UdpRegistry {
    /// Create an empty registry for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sockets: StdMutex::new(HashMap::new()),
        }
    }

    /// Whether this VM retains any UDP socket owned by `owner`.
    #[doc(hidden)]
    #[must_use]
    pub fn has_resources_owned_by(&self, owner: &dreamvm_term::Pid) -> bool {
        self.sockets
            .lock()
            .expect("UDP registry poisoned")
            .values()
            .any(|resource| {
                resource
                    .with_value(|socket| socket.owner().as_ref() == Some(owner))
                    .unwrap_or(false)
            })
    }

    fn insert(&self, key: usize, resource: Resource<UdpSocketState>) {
        self.sockets
            .lock()
            .expect("UDP registry poisoned")
            .insert(key, resource);
    }

    fn get(&self, key: usize) -> Option<Resource<UdpSocketState>> {
        self.sockets
            .lock()
            .expect("UDP registry poisoned")
            .get(&key)
            .cloned()
    }

    fn remove(&self, key: usize) {
        self.sockets
            .lock()
            .expect("UDP registry poisoned")
            .remove(&key);
    }
}

impl Default for UdpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static CURRENT_UDP_REGISTRY: RefCell<Option<Arc<UdpRegistry>>> = const { RefCell::new(None) };
    static STANDALONE_UDP_REGISTRY: Arc<UdpRegistry> = Arc::new(UdpRegistry::new());
}

/// Install the UDP registry for BIFs running on this scheduler thread.
pub fn set_current_udp_registry(registry: Arc<UdpRegistry>) {
    CURRENT_UDP_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the scheduler thread's UDP registry.
pub fn clear_current_udp_registry() {
    CURRENT_UDP_REGISTRY.with(|current| *current.borrow_mut() = None);
}

/// Resolve the scheduler-installed registry.
///
/// The per-thread standalone registry supports direct BIF unit tests that do
/// not construct a scheduler. Production async work must capture a typed
/// resource or registry before leaving the scheduler thread; worker threads do
/// not recover VM ownership from this fallback.
fn current_or_standalone_udp_registry() -> Arc<UdpRegistry> {
    CURRENT_UDP_REGISTRY.with(|current| {
        current
            .borrow()
            .clone()
            .unwrap_or_else(|| STANDALONE_UDP_REGISTRY.with(Arc::clone))
    })
}

pub(crate) fn register_udp(res: Resource<UdpSocketState>) -> (usize, dreamvm_term::ResourceRef) {
    let rref = res.as_resource_ref();
    let key = rref.as_ptr() as usize;
    current_or_standalone_udp_registry().insert(key, res);
    (key, rref)
}

/// Publish a prepared SCTP socket after its selected `{ok, Socket}` terminal
/// has been installed. The SCTP owner retains the private delivery until this
/// insertion succeeds, then arms its reader and transfers that delivery to the
/// socket. Before this call, dropping the preparation releases the descriptor.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn publish_selected_sctp_resource(resource: Resource<UdpSocketState>) {
    let _ = register_udp(resource);
}

pub(crate) fn lookup_udp(rref: &dreamvm_term::ResourceRef) -> Option<Resource<UdpSocketState>> {
    let key = rref.as_ptr() as usize;
    current_or_standalone_udp_registry().get(key)
}

/// Return `true` if `rref` identifies a live (open) UDP socket.
///
/// Used by `bif_setopts_2` and `bif_getopts_2` in `tcp.rs` to distinguish
/// a closed UDP socket (absent from the table) from an open one when detecting
/// stale closed-socket handles.
pub(crate) fn is_live_udp_socket(rref: &dreamvm_term::ResourceRef) -> bool {
    lookup_udp(rref).is_some()
}

// ---------------------------------------------------------------------------
// pub(crate) helpers for inet:getopts/port/sockname UDP dispatch (#if-1)
// ---------------------------------------------------------------------------

/// Return the local [`Endpoint`] for a UDP resource ref, or `None` if the ref
/// does not identify a live UDP socket. A Unix-domain (`{local, Path}`) socket
/// reports `Endpoint::Unix`, so the `sockname` / `port` BIFs render it exactly
/// as they render a Unix-domain `gen_tcp` socket.
///
/// Used by `bif_port_1` and `bif_sockname_1` in `tcp.rs` to extend those BIFs
/// to UDP sockets without duplicating the table lookup logic.
pub(crate) fn try_udp_local_addr(rref: &dreamvm_term::ResourceRef) -> Option<Endpoint> {
    let res = lookup_udp(rref)?;
    let inner = res.with_value(|us| us.clone_inner()).ok()?;
    inner.observed_local_endpoint()
}

/// Return the connected peer of a UDP resource ref, or `None` when the ref is
/// not a live UDP socket or the socket has no peer.
///
/// `gen_udp:connect/3` fixes a default peer, after which OTP's
/// `inet:peername/1` reports it (`getpeername(2)` succeeds on a connected
/// datagram socket). An unconnected socket answers `ENOTCONN`.
pub(crate) fn try_udp_peer_addr(rref: &dreamvm_term::ResourceRef) -> Option<Endpoint> {
    let res = lookup_udp(rref)?;
    res.with_value(|us| us.connected_peer()).ok().flatten()
}

/// Return the live active-mode value for a UDP resource ref, or `None` if the
/// ref does not identify a live UDP socket.
///
/// Used by `bif_getopts_2` in `tcp.rs` so that `{active, _}` getopts on a UDP
/// socket returns the real delivery-registry state.
pub(crate) fn try_udp_active_mode(rref: &dreamvm_term::ResourceRef) -> Option<ActiveMode> {
    let res = lookup_udp(rref)?;
    let delivery_id = res.with_value(|us| us.delivery_id()).ok().flatten()?;
    socket_delivery::active_mode(delivery_id)
}

/// Return the live `{mode, binary | list}` flag for a UDP resource ref
/// (`true` = binary), or `None` if the ref does not identify a live UDP socket.
///
/// Used by `bif_getopts_2` in `tcp.rs` so that `{mode, _}` getopts on a UDP
/// socket returns the socket's real payload mode (the TCP `soft_opts` path
/// reports nothing for a UDP socket).
pub(crate) fn try_udp_binary_mode(rref: &dreamvm_term::ResourceRef) -> Option<bool> {
    let res = lookup_udp(rref)?;
    res.with_value(|us| us.binary_mode()).ok()
}

/// Snapshot the UDP socket's soft-option store for `inet:getopts`, or `None` if
/// the ref does not identify a live UDP socket. Carries `buffer`, `priority`,
/// the watermarks, and `{mode, _}`.
pub(crate) fn try_udp_soft_opts(
    rref: &dreamvm_term::ResourceRef,
) -> Option<crate::resource::SoftOpts> {
    let res = lookup_udp(rref)?;
    res.with_value(|us| us.soft_opts()).ok()
}

/// Read the live kernel options off a UDP socket's fd, or `None` if the ref does
/// not identify a live UDP socket. Reads the fd through the lock-free
/// [`UdpInner::sock_handle`], so a concurrent passive receive or active-mode
/// reader never makes `getopts` observe fewer options than the socket carries.
pub(crate) fn try_udp_kernel_opts(
    rref: &dreamvm_term::ResourceRef,
) -> Option<crate::resource::KernelOptSnapshot> {
    let res = lookup_udp(rref)?;
    let inner = res.with_value(|us| us.clone_inner()).ok()?;
    Some(crate::resource::read_kernel_opts(&*inner.sock_handle))
}

/// Snapshot the owner and wire counters for a live UDP socket.
pub(crate) fn try_udp_info(
    rref: &dreamvm_term::ResourceRef,
) -> Option<(Option<Pid>, crate::resource::StatsSnapshot)> {
    let res = lookup_udp(rref)?;
    res.with_value(|us| (us.owner(), us.stats_snapshot())).ok()
}

/// Run a raw `getsockopt(2)` on a live UDP socket's fd.
///
/// Returns `None` if the rref does not identify a live UDP socket. Reads the fd
/// through the lock-free [`UdpInner::sock_handle`]; used by `inet:getopts/2` for
/// `{raw, P, O, Size}` entries.
pub(crate) fn try_raw_getsockopt(
    rref: &dreamvm_term::ResourceRef,
    level: i32,
    optname: i32,
    size: usize,
) -> Option<Vec<u8>> {
    let res = lookup_udp(rref)?;
    let inner = res.with_value(|us| us.clone_inner()).ok()?;
    crate::raw_sockopt::raw_getsockopt(&*inner.sock_handle, level, optname, size).ok()
}

// ---------------------------------------------------------------------------
// Helpers (shared with tcp.rs via private module visibility)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), inner])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_error()), reason])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg()))
}

/// Classify a UDP socket reference that is not in the live UDP table for the
/// data-path BIFs (`gen_udp:send/3,4`, `gen_udp:recv/2,3`).
///
/// OTP's `gen_udp` wrappers route to the inet driver after `is_port(S)`. A UDP
/// socket DREAM created and has since closed -> `{error, closed}` (the dead-port
/// driver call / `inet_db:lookup_socket/1` miss). Anything that was never one of
/// DREAM's UDP handles is a genuine `badarg`.
///
/// OTP source: `lib/kernel/src/gen_udp.erl` (`send/4`, `recv/2` over a closed
/// port -> `{error, closed}`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_dead_handle(rref: &dreamvm_term::ResourceRef) -> Result<Term, Exception> {
    if crate::tcp::is_closed_handle_pub(rref) {
        return Ok(error_tuple(Term::atom(atom_closed())));
    }
    Err(badarg())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn tokio_handle() -> Result<tokio::runtime::Handle, Exception> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| Exception::error(Term::atom(atom_no_runtime())))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn io_error_term(e: &std::io::Error) -> Term {
    Term::atom(io_error_atom(e))
}

fn io_error_atom(e: &std::io::Error) -> erly_symbols::Atom {
    use std::io::ErrorKind;
    if matches!(
        e.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOPROTOOPT)
    ) {
        return atom_einval();
    }
    // Prefer the errno the host actually set: `std::io::ErrorKind` is coarser
    // than `erl_errno_id` (`EPERM` and `EACCES` share `PermissionDenied`), and
    // an unnamed code would otherwise fall through to `closed`. Same ordering
    // as `tcp.rs`'s `io_error_term`.
    #[cfg(unix)]
    if let Some(atom) = e.raw_os_error().and_then(crate::atoms::posix_errno_atom) {
        return atom;
    }
    match e.kind() {
        ErrorKind::AddrInUse => crate::atoms::atom_eaddrinuse(),
        ErrorKind::ConnectionRefused => crate::atoms::atom_econnrefused(),
        ErrorKind::TimedOut => crate::atoms::atom_etimedout(),
        ErrorKind::NotConnected => crate::atoms::atom_enotconn(),
        ErrorKind::PermissionDenied => crate::atoms::atom_eacces(),
        // The ancillary fallback uses `Unsupported` when this target has no
        // truthful `sendmsg` / `recvmsg` host. The inet option boundary reports
        // that the same way as a host `ENOPROTOOPT`, not as a closed socket.
        ErrorKind::Unsupported => atom_einval(),
        ErrorKind::UnexpectedEof => atom_closed(),
        _ => {
            // POSIX EMFILE = 24. See tcp.rs `io_error_term` for rationale.
            #[cfg(unix)]
            if let Some(24) = e.raw_os_error() {
                return crate::atoms::atom_emfile();
            }
            atom_closed()
        }
    }
}

/// The exact static POSIX spelling used by a selected error exception.
#[cfg(feature = "term-heap-kernel-migration")]
fn io_error_name(error: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    if matches!(
        error.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOPROTOOPT)
    ) {
        return "einval";
    }
    #[cfg(unix)]
    if let Some(name) = error
        .raw_os_error()
        .and_then(crate::atoms::posix_errno_name)
    {
        return name;
    }
    match error.kind() {
        ErrorKind::AddrInUse => "eaddrinuse",
        ErrorKind::ConnectionRefused => "econnrefused",
        ErrorKind::TimedOut => "etimedout",
        ErrorKind::NotConnected => "enotconn",
        ErrorKind::PermissionDenied => "eacces",
        ErrorKind::Unsupported => "einval",
        ErrorKind::UnexpectedEof => "closed",
        _ => {
            #[cfg(unix)]
            if let Some(24) = error.raw_os_error() {
                return "emfile";
            }
            "closed"
        }
    }
}

enum UdpTrapReply {
    Atom(erly_symbols::Atom),
    Error(erly_symbols::Atom),
    Ip(IpAddr),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedUdpReplyResume(UdpTrapReply);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedUdpReplyResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build_udp_trap_reply(self.0, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_reply_resume(reply: UdpTrapReply) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedUdpReplyResume(reply))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedUdpRecvResume {
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedUdpRecvResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            build_udp_recv_io(self.io, self.binary_mode, builder)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_recv_resume(
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedUdpRecvResume { io, binary_mode })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_trap_reply_to_term(reply: UdpTrapReply) -> Term {
    match reply {
        UdpTrapReply::Atom(atom) => Term::atom(atom),
        UdpTrapReply::Error(reason) => error_tuple(Term::atom(reason)),
        UdpTrapReply::Ip(address) => ok_tuple(ip_addr_to_tuple(address)),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl crate::trap::IntoTrapResult for UdpTrapReply {
    fn into_trap_term(self) -> Term {
        udp_trap_reply_to_term(self)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_udp_trap_reply(
    reply: UdpTrapReply,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    match reply {
        UdpTrapReply::Atom(atom) => crate::selected_build::atom_result(builder, atom),
        UdpTrapReply::Error(reason) => crate::selected_build::error_result(builder, reason),
        UdpTrapReply::Ip(address) => {
            let address = crate::selected_build::ip(builder, address)?;
            let result = crate::selected_build::ok_value(builder, address)?;
            builder.select_result(result)
        }
    }
}

/// Parse an IPv4 `{A, B, C, D}` tuple or an IPv6 `{S0,..,S7}` tuple.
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

/// Parse a literal IP-address term to `IpAddr`.
///
/// Accepts a binary/list string IP literal, the `any` / `loopback` atoms, an
/// IPv4 4-tuple, or an IPv6 8-tuple. DNS name strings raise `badarg`: this
/// helper backs the `{ip, _}` bind option and the multicast membership /
/// interface options, where OTP also takes a literal address and never a
/// hostname. (Destination hostnames in `gen_udp:send/3,4` are resolved
/// separately via `crate::tcp::parse_connect_host` + `lookup_host`.)
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_ip_addr(t: &Term) -> Result<IpAddr, Exception> {
    match t.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "any" => Ok(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            "loopback" => Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            s => s.parse::<IpAddr>().map_err(|_| badarg()),
        },
        ReprView::Binary(b) => {
            let s = std::str::from_utf8(b).map_err(|_| badarg())?;
            s.parse::<IpAddr>().map_err(|_| badarg())
        }
        ReprView::Cons(_, _) | ReprView::Nil => {
            let bytes = crate::tcp::collect_list_bytes_pub(t)?;
            let s = String::from_utf8(bytes).map_err(|_| badarg())?;
            s.parse::<IpAddr>().map_err(|_| badarg())
        }
        ReprView::Tuple(elems) => parse_ip_tuple(elems),
        _ => Err(badarg()),
    }
}

/// Parse the value of a `{ip, _}` / `{ifaddr, _}` open option into the address
/// the socket will bind.
///
/// A `{local, Path}` tuple selects a Unix-domain socket (OTP's
/// `inet:local_address()` shape, accepted as a binary or a charlist); anything
/// else is an IP literal handled by [`parse_ip_addr`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_udp_bind_addr(t: &Term) -> Result<UdpBindAddr, Exception> {
    if let ReprView::Tuple(elems) = t.view()
        && let Some(path) = crate::tcp::local_addr_path(elems)
    {
        return Ok(UdpBindAddr::Unix(path));
    }
    parse_ip_addr(t).map(UdpBindAddr::Ip)
}

/// Parse a port number term (integer 0..=65535).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_port(t: &Term) -> Result<u16, Exception> {
    match t.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => Ok(n as u16),
        _ => Err(badarg()),
    }
}

/// Parse a *bind* port for `gen_udp:open` / `inet_udp:open`. Accepts the same
/// `0..=65535` range as [`parse_port`] plus the internal sentinel `-1`, which
/// OTP's `inet_res:udp_connect_fam/4` passes to `gen_udp:open(-1, ...)` to
/// request a bound port with stronger source-port randomization than a plain
/// ephemeral bind. The randomization is a kernel-side hardening detail with no
/// BEAM-observable difference, so DREAM maps `-1` onto port `0` (OS-assigned
/// ephemeral); the resulting socket is behaviourally identical. Before this,
/// `gen_udp:open(-1, _)` raised `badarg`, which crashed every `inet_res:resolve`
/// / `lookup` query (the resolver could never open its query socket).
/// OTP source: `inet_res:resolve/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_bind_port(t: &Term) -> Result<u16, Exception> {
    match t.view() {
        ReprView::Int(-1) => Ok(0),
        _ => parse_port(t),
    }
}

// ---------------------------------------------------------------------------
// Open-options parser
// ---------------------------------------------------------------------------

/// The address a `gen_udp:open` binds to, once the option list has been folded.
///
/// `{ip, _}` / `{ifaddr, _}` select either an IP bind address or -- when the
/// value is a `{local, Path}` tuple -- a Unix-domain socket path. OTP folds the
/// two option names into one `#udp_opts.ifaddr` field with last-wins, and
/// `inet:udp_module/1` routes the resulting address to `inet_udp` or
/// `local_udp`; this enum is that fold's result.
#[derive(Clone, Debug, PartialEq, Eq)]
enum UdpBindAddr {
    /// An IP bind address (`AF_INET` / `AF_INET6`).
    Ip(IpAddr),
    /// A Unix-domain socket path. Empty means "no path": the socket is created
    /// unbound (OTP's `local_udp` autobind end), which is what the bare `local`
    /// family option alone produces.
    Unix(Vec<u8>),
}

struct OpenOpts {
    bind: UdpBindAddr,
    netns: Option<Vec<u8>>,
    /// The bare `local` family option (`gen_udp:open(0, [local, ...])`), which
    /// selects an `AF_UNIX` socket with no bound path unless an explicit
    /// `{ifaddr, {local, Path}}` also appears.
    local_family: bool,
    inet6: bool,
    /// `{reuseport, true}` -- set SO_REUSEPORT before bind so two UDP sockets can
    /// share the port, as under OTP.
    reuseport: bool,
    recbuf: Option<usize>,
    sndbuf: Option<usize>,
    priority: Option<i32>,
    broadcast: bool,
    active: Option<ActiveMode>,
    active_notify_passive: bool,
    recvtos: Option<bool>,
    recvttl: Option<bool>,
    recvtclass: Option<bool>,
    /// `{tos, N}` -- the open-time `IP_TOS` value. `inet_drv.c:inet_set_opts`
    /// sets `propagate = 1` for `INET_OPT_TOS`, so a kernel rejection fails the
    /// whole open; on a Unix-domain socket the write is `ENOPROTOOPT` and
    /// `gen_udp:open` answers `{error, einval}`.
    tos: Option<u32>,
    /// `true` = binary, `false` = list. OTP's `gen_udp` default mode is `list`.
    binary_mode: bool,
    /// `true` = tagged UDP term delivery, `false` = raw port data delivery.
    deliver_term: bool,
    /// Port-data leading list prefix length in binary mode.
    header: u32,
}

impl Default for OpenOpts {
    fn default() -> Self {
        Self {
            bind: UdpBindAddr::Ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            netns: None,
            local_family: false,
            inet6: false,
            reuseport: false,
            recbuf: None,
            sndbuf: None,
            priority: None,
            broadcast: false,
            // OTP `udp_opts` defaults to `[{active, true}]` (`inet_int.hrl`);
            // an open with no `{active, _}` opens an active-true socket.
            active: Some(ActiveMode::True),
            active_notify_passive: false,
            recvtos: None,
            recvttl: None,
            recvtclass: None,
            tos: None,
            // OTP `gen_udp` default mode is `list`.
            binary_mode: false,
            deliver_term: true,
            header: 0,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_open_opts(opts: &Term) -> Result<OpenOpts, Exception> {
    let mut o = OpenOpts::default();
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                apply_open_opt(cell_h, &mut o)?;
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(o)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_open_opt(opt: &Term, o: &mut OpenOpts) -> Result<(), Exception> {
    match opt.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "inet6" => o.inet6 = true,
            "inet" => {} // default; explicit is fine
            // The bare `local` family option: OTP's `inet:udp_module/1` routes
            // the open to `local_udp`, whose socket is `AF_UNIX`/`SOCK_DGRAM`.
            "local" => o.local_family = true,
            "binary" => o.binary_mode = true,
            "list" => o.binary_mode = false,
            _ => {} // unknown bare-atom options: accept-and-ignore
        },
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let key = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Err(badarg()),
            };
            match key.as_str() {
                // `{ip, _}` and its `{ifaddr, _}` alias both set the bind
                // address; OTP folds them into the single `#udp_opts.ifaddr`
                // field with last-wins. `{local, Path}` selects an `AF_UNIX`
                // socket. Before this, `ifaddr` was not recognised at all, so
                // `{ifaddr, {local, Path}}` fell through and silently bound an
                // INET socket at `0.0.0.0`.
                "ip" | "ifaddr" => {
                    o.bind = parse_udp_bind_addr(&elems[1])?;
                }
                "mode" => {
                    o.binary_mode = match elems[1].view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "binary" => true,
                            "list" => false,
                            _ => return Err(badarg()),
                        },
                        _ => return Err(badarg()),
                    };
                }
                "deliver" => {
                    o.deliver_term = match elems[1].view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "term" => true,
                            "port" => false,
                            _ => return Err(badarg()),
                        },
                        _ => return Err(badarg()),
                    };
                }
                "header" => {
                    o.header = match elems[1].view() {
                        ReprView::Int(n) if (0..=i64::from(u32::MAX)).contains(&n) => n as u32,
                        _ => return Err(badarg()),
                    };
                }
                "port" => {
                    // port is the first positional arg to open/2 -- if
                    // it appears in the opts list too, ignore it (OTP does).
                }
                "recbuf" => {
                    o.recbuf = Some(match elems[1].view() {
                        ReprView::Int(n) if n > 0 => n as usize,
                        _ => return Err(badarg()),
                    });
                }
                "sndbuf" => {
                    o.sndbuf = Some(match elems[1].view() {
                        ReprView::Int(n) if n > 0 => n as usize,
                        _ => return Err(badarg()),
                    });
                }
                "priority" => {
                    o.priority = Some(match elems[1].view() {
                        ReprView::Int(n) => i32::try_from(n).map_err(|_| badarg())?,
                        _ => return Err(badarg()),
                    });
                }
                "broadcast" => {
                    o.broadcast = match elems[1].view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "true" => true,
                            "false" => false,
                            _ => return Err(badarg()),
                        },
                        _ => return Err(badarg()),
                    };
                }
                "reuseport" => {
                    o.reuseport = match elems[1].view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "true" => true,
                            "false" => false,
                            _ => return Err(badarg()),
                        },
                        _ => return Err(badarg()),
                    };
                }
                "active" => {
                    // OTP's option encoder (prim_inet:enc_opt_val) throws
                    // einval for a type-mismatched {active, Val}; the public
                    // gen_udp:open/2 path surfaces that as badarg. Reject the
                    // bad value rather than silently creating a passive socket.
                    //
                    // OTP: erts/preloaded/src/prim_inet.erl:2401-2427.
                    match parse_active_value(&elems[1]) {
                        Some(mode) => {
                            o.active = Some(mode);
                            o.active_notify_passive =
                                matches!(elems[1].view(), ReprView::Int(n) if n <= 0);
                        }
                        None => return Err(badarg()),
                    }
                }
                "tos" => {
                    o.tos = Some(match elems[1].view() {
                        ReprView::Int(n) if (0..=255).contains(&n) => n as u32,
                        _ => return Err(badarg()),
                    });
                }
                "recvtos" => o.recvtos = Some(parse_bool(&elems[1])?),
                "recvttl" => o.recvttl = Some(parse_bool(&elems[1])?),
                "recvtclass" => o.recvtclass = Some(parse_bool(&elems[1])?),
                // `packet_size` is a TCP open option. OTP's `udp_options/2`
                // rejects it before opening the driver socket, even though a
                // later `inet:setopts/2` accepts and stores the common driver
                // option without limiting datagram delivery.
                "packet_size" => return Err(badarg()),
                _ => {} // unknown option: accept-and-ignore
            }
        }
        _ => return Err(badarg()),
    }
    Ok(())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_bool(term: &Term) -> Result<bool, Exception> {
    match term.view() {
        ReprView::Atom(atom) if atom.atom().as_str() == "true" => Ok(true),
        ReprView::Atom(atom) if atom.atom().as_str() == "false" => Ok(false),
        _ => Err(badarg()),
    }
}

/// Parse a UDP `active` option value, returning `None` for values OTP rejects
/// with `einval` (which the public API surfaces as `badarg` on open and as
/// `{error, einval}` on setopts).
///
/// OTP's `prim_inet:enc_opt_val` accepts any integer `N` in `[-32768, 32767]`.
/// At open time the count starts at
/// zero, so non-positive `N` produces a passive socket and positive `N`
/// produces `Multi(N)`. Live `setopts` calls use the shared delta transition in
/// [`crate::tcp::transition_active_mode`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_active_value(val: &Term) -> Option<ActiveMode> {
    match val.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "false" => Some(ActiveMode::Passive),
            "true" => Some(ActiveMode::True),
            "once" => Some(ActiveMode::Once),
            _ => None,
        },
        ReprView::Int(n) if (-32768..=32767).contains(&n) => {
            if n <= 0 {
                Some(ActiveMode::Passive)
            } else {
                Some(ActiveMode::Multi(n as u32))
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Active-mode reader task for UDP
// ---------------------------------------------------------------------------

/// Spawn a tokio task that pumps datagrams from `inner` into the delivery
/// channel. Each datagram carries its sender, payload, and received IP control
/// values in one `SocketMessage::Datagram`.
///
/// The task exits when:
/// - the socket is closed (`shutdown` fires, or its `closed` flag is already
///   set when the iteration arms),
/// - the send end of the channel drops (delivery registry deregistered),
/// - a recv error occurs.
///
/// A transition to passive parks the task instead of ending it; that signal is
/// `arm_changed`, not `shutdown`.
fn spawn_udp_reader(
    inner: UdpInner,
    tx: std::sync::mpsc::Sender<socket_delivery::SocketMessage>,
    waker: socket_delivery::SocketDeliveryWaker,
    handle: &tokio::runtime::Handle,
) {
    let shutdown = Arc::clone(&inner.shutdown);

    handle.spawn(async move {
        // Clone the Arc under the mutex briefly, then drop the lock.
        let socket_arc: Option<Arc<DatagramSocket>> = { inner.socket.lock().await.clone() };
        let socket_arc = match socket_arc {
            Some(s) => s,
            None => return, // already closed
        };

        // One landing area for the whole loop. Dropping the receive future at
        // a `select!` arm leaves the buffer untouched: a datagram is consumed
        // by a single syscall, so there is no partially-read state to carry.
        let mut scratch = recv_buffer();
        'reader: loop {
            use std::sync::atomic::Ordering;

            // One close registration per iteration, armed before the closed
            // flag is observed and shared by both of the iteration's parks.
            // `shutdown` is a `notify_waiters` broadcast now that the passive
            // receive path waits on it too, so it stores no permit for a reader
            // that was between iterations when the close landed: the flag is
            // what catches that one. See `UdpInner::closed`.
            let closed = shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.is_closed() {
                break;
            }

            // Passive: do not touch the descriptor. The datagrams stay in the
            // kernel receive queue, which is where `gen_udp:recv/2,3` reads
            // them from and where OTP's driver leaves them while the port is
            // passive. Wait for a re-arm (or close) instead.
            if inner.active_budget.load(Ordering::SeqCst) == 0 {
                tokio::select! {
                    biased;
                    () = &mut closed => break,
                    _ = inner.arm_changed.notified() => continue,
                }
            }

            // Re-armed active with a datagram parked by the previous passive
            // window: deliver it before reading a newer one, so arrival order
            // across the transition is preserved. Each parked datagram spends
            // one credit exactly as a fresh receive would.
            loop {
                let budget = inner.active_budget.load(Ordering::SeqCst);
                if budget == 0 {
                    continue 'reader;
                }
                let Some(datagram) = inner.take_parked() else {
                    break;
                };
                if budget > 0 {
                    inner.active_budget.store(budget - 1, Ordering::SeqCst);
                }
                if tx.send(inner.datagram_message(datagram)).is_err() {
                    break 'reader;
                }
                waker.wake();
            }

            // Register before claiming reader ownership so a reconnect that
            // lands between the state check and `select!` cannot be lost.
            let reconnect_changed = inner.reconnect.changed.notified();
            tokio::pin!(reconnect_changed);
            reconnect_changed.as_mut().enable();
            if !inner.begin_active_receive() {
                tokio::select! {
                    biased;
                    () = &mut closed => break,
                    () = &mut reconnect_changed => continue,
                }
            }

            enum ReaderStep {
                Stop,
                Restart,
                Datagram(std::io::Result<ReceivedDatagram>),
            }

            let receive_control = inner.receives_control();
            let published_peer = inner.connected_peer();
            let step = tokio::select! {
                biased;
                () = &mut closed => ReaderStep::Stop,
                () = &mut reconnect_changed => ReaderStep::Restart,
                _ = inner.arm_changed.notified() => ReaderStep::Restart,
                _ = inner.receive_control_changed.notified() => ReaderStep::Restart,
                result = udp_recv_datagram(
                    &socket_arc,
                    published_peer.as_ref(),
                    receive_control,
                    &mut scratch,
                ) => {
                    ReaderStep::Datagram(result)
                },
            };
            inner.end_active_receive();
            let recv_result = match step {
                ReaderStep::Stop => break,
                ReaderStep::Restart => continue,
                ReaderStep::Datagram(result) => result,
            };
            match recv_result {
                Ok(datagram) => {
                    inner.stats.record_recv(datagram.2.len());
                    // Re-read the budget now that the datagram is off the
                    // descriptor: a `setopts({active, false})` may have landed
                    // while this receive was in flight. Pushing it into the
                    // delivery channel then would strand it, because a passive
                    // registration is not drained. Park it for the passive
                    // receive instead.
                    let budget = inner.active_budget.load(Ordering::SeqCst);
                    if budget == 0 {
                        inner.park_datagram(datagram);
                        continue;
                    }
                    if budget > 0 {
                        inner.active_budget.store(budget - 1, Ordering::SeqCst);
                    }
                    if tx.send(inner.datagram_message(datagram)).is_err() {
                        break;
                    }
                    // Wake a parked scheduler so it drains this datagram
                    // promptly (the active-mode delivery wakeup seam).
                    waker.wake();
                }
                Err(_) => break,
            }
        }
    });
}

/// Encode the peer prefix that OTP's inet driver places before UDP port data.
///
/// `inet_get_address` writes one family byte, a big-endian port, then four or
/// sixteen network-order address bytes (`INET_AF_INET = 1`,
/// `INET_AF_INET6 = 2`). A Unix-domain peer instead writes
/// `INET_AF_LOCAL = 5`, one length byte, and that many path bytes -- no port.
/// An unnamed Unix peer has a zero-length address, which the driver falls
/// through to its `INET_AF_UNSPEC = 0` arm for.
///
/// OTP: `erts/emulator/drivers/common/inet_drv.c` `inet_get_address`.
fn encode_udp_port_peer(peer: &Endpoint) -> Vec<u8> {
    match peer {
        Endpoint::Inet(peer) => {
            let mut encoded = Vec::with_capacity(match peer {
                SocketAddr::V4(_) => 7,
                SocketAddr::V6(_) => 19,
            });
            match peer.ip() {
                IpAddr::V4(address) => {
                    encoded.push(1);
                    encoded.extend_from_slice(&peer.port().to_be_bytes());
                    encoded.extend_from_slice(&address.octets());
                }
                IpAddr::V6(address) => {
                    encoded.push(2);
                    encoded.extend_from_slice(&peer.port().to_be_bytes());
                    encoded.extend_from_slice(&address.octets());
                }
            }
            encoded
        }
        Endpoint::Unix(path) if path.is_empty() => vec![0],
        Endpoint::Unix(path) => {
            let len = path.len().min(255);
            let mut encoded = Vec::with_capacity(2 + len);
            encoded.push(5);
            encoded.push(len as u8);
            encoded.extend_from_slice(&path[..len]);
            encoded
        }
    }
}

/// The `Address` and `Port` terms `gen_udp` reports for one datagram's sender.
///
/// An IP peer is the familiar `{{A,B,C,D} | {S0..S7}, Port}` pair. A
/// Unix-domain peer is `{local, PathBinary}` with a `Port` of `0` -- and an
/// *unnamed* one is `{unspec, <<>>}`: Linux hands `recvfrom(2)` a zero-length
/// address for a sender that never bound a path, which `inet_get_address`
/// resolves through its `AF_UNSPEC` arm.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn datagram_peer_terms(from: &Endpoint) -> (Term, Term) {
    match from {
        Endpoint::Inet(from) => {
            // Build the address tuple directly from the SocketAddr, avoiding a
            // destructure-move of Term (which implements Drop).
            let ip_tuple = match from.ip() {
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
            (ip_tuple, Term::from(from.port() as i64))
        }
        Endpoint::Unix(path) if path.is_empty() => (
            Term::tuple(vec![
                Term::atom(crate::atoms::atom_unspec()),
                Term::binary(Vec::new()),
            ]),
            Term::from(0i64),
        ),
        Endpoint::Unix(path) => (
            Term::tuple(vec![Term::atom(atom_local()), Term::binary(path.clone())]),
            Term::from(0i64),
        ),
    }
}

// ---------------------------------------------------------------------------
// gen_udp:open/1
// ---------------------------------------------------------------------------

/// `gen_udp:open(Port) -> {ok, Socket} | {error, Reason}`
///
/// Open a UDP socket bound to `Port` (0 = OS-assigned).
///
/// OTP: `lib/kernel/src/gen_udp.erl:open/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "open", arity = 1, cost = 15)]
pub fn bif_udp_open_1(port_term: Term) -> Result<Term, Exception> {
    let port = parse_bind_port(&port_term)?;
    bif_udp_open_impl(port, Term::nil())
}

/// Prepared selected UDP open. The delivery registration remains passive until
/// the destination has installed `{ok, Socket}`. Dropping the preparation
/// retracts that private registration and releases the descriptor.
#[cfg(feature = "term-heap-kernel-migration")]
struct PreparedSelectedUdpOpen {
    resource: Option<Resource<UdpSocketState>>,
    socket: dreamvm_term::ResourceRef,
    delivery: Option<u64>,
    owner: Option<Pid>,
    active: Option<ActiveMode>,
    notify_passive: bool,
    handle: tokio::runtime::Handle,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PreparedSelectedUdpOpen {
    fn commit(mut self) {
        let key = self.socket.as_ptr() as usize;
        let resource = self
            .resource
            .take()
            .expect("one selected UDP open publishes its resource once");
        current_or_standalone_udp_registry().insert(key, resource.clone());
        if let (Some(delivery), Some(owner), Some(mode)) =
            (self.delivery.take(), self.owner.clone(), self.active)
        {
            let inner = resource
                .with_value(|state| state.clone_inner())
                .expect("fresh selected UDP resource is open");
            let (tx, rx) = std::sync::mpsc::channel();
            assert!(
                socket_delivery::arm(delivery, mode, owner, Some(rx)),
                "a private selected UDP delivery remains registered through publication"
            );
            inner.arm_budget(mode);
            spawn_udp_reader(inner, tx, socket_delivery::waker(), &self.handle);
            resource
                .with_value(|state| state.set_delivery_id(delivery))
                .expect("fresh selected UDP resource is open");
        }
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            socket_delivery::notify_passive(owner, self.socket.clone(), SocketKind::Udp);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PreparedSelectedUdpOpen {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            socket_delivery::deregister(delivery);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedUdpOpenResult {
    Ready(PreparedSelectedUdpOpen),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedUdpOpenBindFailure {
    Reply(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn prepare_selected_udp_open(port: u16, options: OpenOpts) -> SelectedUdpOpenResult {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return SelectedUdpOpenResult::Raise(ExceptionSpec::NoRuntime),
    };
    let socket = match bind_selected_udp_socket(port, &options) {
        Ok(socket) => socket,
        Err(SelectedUdpOpenBindFailure::Reply(reason)) => {
            return SelectedUdpOpenResult::Error(reason);
        }
        Err(SelectedUdpOpenBindFailure::Raise(exception)) => {
            return SelectedUdpOpenResult::Raise(exception);
        }
    };
    let owner = async_bif::owning_pid_attribution();
    let state = UdpSocketState::with_mode(
        socket,
        owner.clone(),
        options.binary_mode,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    state.update_soft_opts(|soft| {
        soft.deliver_term = options.deliver_term;
        soft.header = options.header;
        if let Some(priority) = options.priority {
            soft.priority = priority;
            soft.priority_explicit = true;
        }
    });
    let mut receive_control = 0;
    if options.recvtos == Some(true) {
        receive_control |= RECV_CONTROL_TOS;
    }
    if options.recvttl == Some(true) {
        receive_control |= RECV_CONTROL_TTL;
    }
    if options.recvtclass == Some(true) {
        receive_control |= RECV_CONTROL_TCLASS;
    }
    state
        .inner
        .receive_control
        .store(receive_control, std::sync::atomic::Ordering::Release);
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    let delivery = if let (Some(owner), Some(mode)) = (owner.clone(), options.active)
        && mode.is_active()
    {
        match socket_delivery::register(owner, socket.clone(), SocketKind::Udp) {
            Some(delivery) => Some(delivery),
            None => return SelectedUdpOpenResult::Raise(ExceptionSpec::Badarg),
        }
    } else {
        None
    };
    SelectedUdpOpenResult::Ready(PreparedSelectedUdpOpen {
        resource: Some(resource),
        socket,
        delivery,
        owner,
        active: options.active,
        notify_passive: options.active_notify_passive,
        handle,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn bind_selected_udp_socket(
    port: u16,
    options: &OpenOpts,
) -> Result<DatagramSocket, SelectedUdpOpenBindFailure> {
    if matches!(&options.bind, UdpBindAddr::Unix(_)) || options.local_family {
        if port != 0 {
            return Err(SelectedUdpOpenBindFailure::Raise(
                ExceptionSpec::FunctionClause,
            ));
        }
        if options.inet6 {
            return Err(SelectedUdpOpenBindFailure::Raise(ExceptionSpec::ExitBadarg));
        }
        let path = match &options.bind {
            UdpBindAddr::Unix(path) => path.as_slice(),
            UdpBindAddr::Ip(_) => &[],
        };
        let socket = crate::resource::bound_unix_socket(path, socket2::Type::DGRAM)
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)))?;
        let socket: std::os::unix::net::UnixDatagram = socket.into();
        apply_selected_udp_common_open_opts(&socket, options)
            .map_err(SelectedUdpOpenBindFailure::Reply)?;
        if options.tos.is_some() {
            return Err(SelectedUdpOpenBindFailure::Reply(atom_einval()));
        }
        apply_udp_receive_options(
            &socket,
            options.recvtos,
            options.recvttl,
            options.recvtclass,
        )
        .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)))?;
        socket
            .set_nonblocking(true)
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)))?;
        return tokio::net::UnixDatagram::from_std(socket)
            .map(DatagramSocket::Unix)
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)));
    }
    let UdpBindAddr::Ip(requested_ip) = &options.bind else {
        unreachable!("the Unix-domain UDP bind was handled first")
    };
    let bind_ip = if options.inet6 && *requested_ip == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    } else {
        *requested_ip
    };
    let address = SocketAddr::new(bind_ip, port);
    let socket = if let Some(path) = options.netns.as_deref() {
        crate::resource::namespace_socket(
            path,
            socket2::Domain::for_address(address),
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .and_then(|socket| {
            if options.reuseport {
                socket.set_reuse_port(true)?;
            }
            socket.bind(&address.into())?;
            Ok(socket.into())
        })
    } else if options.reuseport {
        crate::resource::reuseport_bound_udp_socket(address)
    } else {
        std::net::UdpSocket::bind(address)
    }
    .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)))?;
    apply_selected_udp_common_open_opts(&socket, options)
        .map_err(SelectedUdpOpenBindFailure::Reply)?;
    if let Some(tos) = options.tos {
        crate::resource::socket_set_tos(&socket, tos);
    }
    apply_udp_receive_options(
        &socket,
        options.recvtos,
        options.recvttl,
        options.recvtclass,
    )
    .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)))?;
    socket
        .set_nonblocking(true)
        .map_err(|error| SelectedUdpOpenBindFailure::Reply(io_error_atom(&error)))?;
    tokio::net::UdpSocket::from_std(socket)
        .map(DatagramSocket::Inet)
        .map_err(|error| {
            SelectedUdpOpenBindFailure::Raise(ExceptionSpec::ErrorName(io_error_name(&error)))
        })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn apply_selected_udp_common_open_opts(
    socket: &impl std::os::fd::AsFd,
    options: &OpenOpts,
) -> Result<(), erly_symbols::Atom> {
    let socket_ref = socket2::SockRef::from(socket);
    if options.broadcast {
        socket_ref
            .set_broadcast(true)
            .map_err(|error| io_error_atom(&error))?;
    }
    if let Some(recbuf) = options.recbuf {
        let _ = socket_ref.set_recv_buffer_size(recbuf);
    }
    if let Some(sndbuf) = options.sndbuf {
        let _ = socket_ref.set_send_buffer_size(sndbuf);
    }
    if let Some(priority) = options.priority
        && crate::resource::socket_set_priority(socket, priority).is_err()
    {
        return Err(atom_einval());
    }
    Ok(())
}

/// Selected `gen_udp:open/1` publishes one resource after an exact owned
/// result build, then arms the default active reader for the calling process.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "open", arity = 1, cost = 15)]
pub fn bif_udp_open_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let port = match args.with_term_ref(0, selected_udp_bind_port) {
        Ok(Ok(port)) => port,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    selected_udp_open_terminal(call, args, port, OpenOpts::default(), false)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_bind_port(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<u16, SelectedUdpOpenParseFailure> {
    match value.as_small() {
        Some(-1) => Ok(0),
        Some(port @ 0..=65535) => Ok(port as u16),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_parse_raise<'call>(
    call: &mut NativeCall<'call>,
    failure: SelectedUdpOpenParseFailure,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_udp_close_raise(
        call,
        match failure {
            SelectedUdpOpenParseFailure::Badarg => ExceptionSpec::Badarg,
            SelectedUdpOpenParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
            SelectedUdpOpenParseFailure::Corrupt => ExceptionSpec::RustPanic,
        },
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_open_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    port: u16,
    options: OpenOpts,
    boot_probe: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match prepare_selected_udp_open(port, options) {
        SelectedUdpOpenResult::Error(reason) => selected_udp_error_terminal(call, args, reason),
        SelectedUdpOpenResult::Raise(_) if boot_probe => {
            selected_udp_error_terminal(call, args, atom_eafnosupport())
        }
        SelectedUdpOpenResult::Raise(exception) => selected_udp_close_raise(call, exception),
        SelectedUdpOpenResult::Ready(prepared) => {
            let socket = prepared.socket.clone();
            let outcome = match call.return_built(args, &[], move |builder| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let socket = builder.resource(socket)?;
                let result = builder.tuple(&[ok, socket])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_udp_close_raise(call, selected_udp_install_exception(failure));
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
fn selected_udp_error_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: erly_symbols::Atom,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let error = builder.atom(erly_symbols::Atom::known("error"))?;
        let reason = builder.atom(reason)?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| {
        selected_udp_close_raise(call, selected_udp_install_exception(failure))
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_install_exception(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedUdpOpenParseFailure {
    Badarg,
    SystemLimit,
    Corrupt,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_projection<T>(
    value: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, SelectedUdpOpenParseFailure> {
    value.map_err(|failure| match failure {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            SelectedUdpOpenParseFailure::SystemLimit
        }
        _ => SelectedUdpOpenParseFailure::Corrupt,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_bytes(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Vec<u8>, SelectedUdpOpenParseFailure> {
    if let Some(bytes) = selected_udp_projection(value.as_binary_bytes())? {
        return Ok(bytes);
    }
    let mut bytes = Vec::new();
    let mut failure = None;
    let end = selected_udp_projection(value.visit_list(usize::MAX, |item| {
        let dreamvm_bif_traits::TermRefListItem::Element(element) = item else {
            failure = Some(SelectedUdpOpenParseFailure::Badarg);
            return false;
        };
        match element.as_small() {
            Some(byte @ 0..=255) if bytes.try_reserve(1).is_ok() => {
                bytes.push(byte as u8);
                true
            }
            Some(0..=255) => {
                failure = Some(SelectedUdpOpenParseFailure::SystemLimit);
                false
            }
            _ => {
                failure = Some(SelectedUdpOpenParseFailure::Badarg);
                false
            }
        }
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match end {
        dreamvm_bif_traits::TermRefListVisit::Proper { .. } => Ok(bytes),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_ip(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<IpAddr, SelectedUdpOpenParseFailure> {
    if let Some(atom) = selected_udp_projection(value.as_atom())? {
        return match atom.as_str() {
            "any" => Ok(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            "loopback" => Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            name => name
                .parse()
                .map_err(|_| SelectedUdpOpenParseFailure::Badarg),
        };
    }
    match selected_udp_projection(value.tuple_arity())? {
        Some(4) => {
            let mut octets = [0u8; 4];
            for (index, octet) in octets.iter_mut().enumerate() {
                let number = selected_udp_projection(
                    value.with_tuple_element(index, |part| part.as_small()),
                )?
                .flatten()
                .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
                *octet = u8::try_from(number).map_err(|_| SelectedUdpOpenParseFailure::Badarg)?;
            }
            Ok(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        Some(8) => {
            let mut segments = [0u16; 8];
            for (index, segment) in segments.iter_mut().enumerate() {
                let number = selected_udp_projection(
                    value.with_tuple_element(index, |part| part.as_small()),
                )?
                .flatten()
                .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
                *segment =
                    u16::try_from(number).map_err(|_| SelectedUdpOpenParseFailure::Badarg)?;
            }
            Ok(IpAddr::V6(Ipv6Addr::from(segments)))
        }
        Some(_) => Err(SelectedUdpOpenParseFailure::Badarg),
        None => {
            let bytes = selected_udp_bytes(value)?;
            let address =
                std::str::from_utf8(&bytes).map_err(|_| SelectedUdpOpenParseFailure::Badarg)?;
            address
                .parse()
                .map_err(|_| SelectedUdpOpenParseFailure::Badarg)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_bind_address(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<UdpBindAddr, SelectedUdpOpenParseFailure> {
    if selected_udp_projection(value.tuple_arity())? == Some(2) {
        let tag = selected_udp_projection(value.with_tuple_element(0, |part| part.as_atom()))?
            .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
        if selected_udp_projection(tag)?.is_some_and(|tag| tag.as_str() == "local") {
            let path = selected_udp_projection(value.with_tuple_element(1, selected_udp_bytes))?
                .ok_or(SelectedUdpOpenParseFailure::Badarg)??;
            return Ok(UdpBindAddr::Unix(path));
        }
    }
    selected_udp_ip(value).map(UdpBindAddr::Ip)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_bool(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<bool, SelectedUdpOpenParseFailure> {
    match selected_udp_projection(value.as_atom())?
        .as_ref()
        .map(|atom| atom.as_str())
    {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_active(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<(ActiveMode, bool), SelectedUdpOpenParseFailure> {
    if let Some(atom) = selected_udp_projection(value.as_atom())? {
        return match atom.as_str() {
            "true" => Ok((ActiveMode::True, false)),
            "false" => Ok((ActiveMode::Passive, false)),
            "once" => Ok((ActiveMode::Once, false)),
            _ => Err(SelectedUdpOpenParseFailure::Badarg),
        };
    }
    match value.as_small() {
        Some(count @ -32768..=32767) if count <= 0 => Ok((ActiveMode::Passive, true)),
        Some(count @ 1..=32767) => Ok((ActiveMode::Multi(count as u32), false)),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_open_option(
    option: dreamvm_bif_traits::TermRef<'_>,
    options: &mut OpenOpts,
) -> Result<(), SelectedUdpOpenParseFailure> {
    if let Some(atom) = selected_udp_projection(option.as_atom())? {
        match atom.as_str() {
            "inet6" => options.inet6 = true,
            "local" => options.local_family = true,
            "binary" => options.binary_mode = true,
            "list" => options.binary_mode = false,
            _ => {}
        }
        return Ok(());
    }
    if selected_udp_projection(option.tuple_arity())? != Some(2) {
        return Err(SelectedUdpOpenParseFailure::Badarg);
    }
    let key = selected_udp_projection(option.with_tuple_element(0, |part| part.as_atom()))?
        .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
    let key = selected_udp_projection(key)?.ok_or(SelectedUdpOpenParseFailure::Badarg)?;
    selected_udp_projection(option.with_tuple_element(1, |value| {
        match key.as_str() {
            "ip" | "ifaddr" => options.bind = selected_udp_bind_address(value)?,
            "mode" => {
                let atom = selected_udp_projection(value.as_atom())?
                    .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
                options.binary_mode = match atom.as_str() {
                    "binary" => true,
                    "list" => false,
                    _ => return Err(SelectedUdpOpenParseFailure::Badarg),
                };
            }
            "deliver" => {
                let atom = selected_udp_projection(value.as_atom())?
                    .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
                options.deliver_term = match atom.as_str() {
                    "term" => true,
                    "port" => false,
                    _ => return Err(SelectedUdpOpenParseFailure::Badarg),
                };
            }
            "header" => {
                options.header = u32::try_from(
                    value
                        .as_small()
                        .ok_or(SelectedUdpOpenParseFailure::Badarg)?,
                )
                .map_err(|_| SelectedUdpOpenParseFailure::Badarg)?;
            }
            "recbuf" | "sndbuf" => {
                let size = value
                    .as_small()
                    .filter(|size| *size > 0)
                    .ok_or(SelectedUdpOpenParseFailure::Badarg)?;
                let size =
                    usize::try_from(size).map_err(|_| SelectedUdpOpenParseFailure::Badarg)?;
                if key.as_str() == "recbuf" {
                    options.recbuf = Some(size);
                } else {
                    options.sndbuf = Some(size);
                }
            }
            "priority" => {
                options.priority = Some(
                    i32::try_from(
                        value
                            .as_small()
                            .ok_or(SelectedUdpOpenParseFailure::Badarg)?,
                    )
                    .map_err(|_| SelectedUdpOpenParseFailure::Badarg)?,
                );
            }
            "broadcast" => options.broadcast = selected_udp_bool(value)?,
            "reuseport" => options.reuseport = selected_udp_bool(value)?,
            "active" => {
                let (active, notify_passive) = selected_udp_active(value)?;
                options.active = Some(active);
                options.active_notify_passive = notify_passive;
            }
            "tos" => {
                options.tos = Some(
                    u8::try_from(
                        value
                            .as_small()
                            .ok_or(SelectedUdpOpenParseFailure::Badarg)?,
                    )
                    .map_err(|_| SelectedUdpOpenParseFailure::Badarg)? as u32,
                );
            }
            "recvtos" => options.recvtos = Some(selected_udp_bool(value)?),
            "recvttl" => options.recvttl = Some(selected_udp_bool(value)?),
            "recvtclass" => options.recvtclass = Some(selected_udp_bool(value)?),
            "packet_size" => return Err(SelectedUdpOpenParseFailure::Badarg),
            "netns" => match selected_udp_bytes(value) {
                Ok(path) => options.netns = Some(path),
                Err(SelectedUdpOpenParseFailure::Badarg) => {}
                Err(failure) => return Err(failure),
            },
            "port" => {}
            _ => {}
        }
        Ok(())
    }))?
    .ok_or(SelectedUdpOpenParseFailure::Badarg)??;
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_open_options(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<OpenOpts, SelectedUdpOpenParseFailure> {
    let mut options = OpenOpts::default();
    let mut failure = None;
    let end = selected_udp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            dreamvm_bif_traits::TermRefListItem::Element(option) => {
                if let Err(error) = selected_udp_open_option(option, &mut options) {
                    failure = Some(error);
                }
            }
            dreamvm_bif_traits::TermRefListItem::ImproperTail(_) => {
                failure = Some(SelectedUdpOpenParseFailure::Badarg);
            }
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match end {
        dreamvm_bif_traits::TermRefListVisit::Proper { .. } => Ok(options),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

// ---------------------------------------------------------------------------
// gen_udp:open/2
// ---------------------------------------------------------------------------

/// `gen_udp:open(Port, Opts) -> {ok, Socket} | {error, Reason}`
///
/// Open a UDP socket bound to `Port` with options.
///
/// Recognised options: `{ip, IpAddr}`, `{active, Bool|N|once}`,
/// `{recbuf, N}`, `{sndbuf, N}`, `{broadcast, Bool}`, `inet6`.
///
/// OTP: `lib/kernel/src/gen_udp.erl:open/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "open", arity = 2, cost = 15)]
pub fn bif_udp_open_2(port_term: Term, opts: Term) -> Result<Term, Exception> {
    let port = parse_bind_port(&port_term)?;
    bif_udp_open_impl(port, opts)
}

/// Selected `gen_udp:open/2` folds the complete option list while the
/// arguments remain rooted, then admits one prepared host descriptor.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "open", arity = 2, cost = 15)]
pub fn bif_udp_open_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let port = match args.with_term_ref(0, selected_udp_bind_port) {
        Ok(Ok(port)) => port,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_udp_close_raise(call, ExceptionSpec::NoRuntime);
    }
    match args.with_term_ref(1, selected_udp_open_options) {
        Ok(Ok(options)) => selected_udp_open_terminal(call, args, port, options, false),
        Ok(Err(failure)) => selected_udp_parse_raise(call, failure),
        Err(_) => selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bif_udp_open_impl(port: u16, opts: Term) -> Result<Term, Exception> {
    let _handle = tokio_handle()?;
    let o = parse_open_opts(&opts)?;
    let netns = crate::tcp::opts_netns_path(&opts);

    // A `{local, Path}` bind address -- or the bare `local` family option --
    // selects an `AF_UNIX` `SOCK_DGRAM` socket. OTP's `local_udp:translate_ip`
    // maps the `loopback` / `any` shorthands to the unnamed address `{local,
    // <<>>}`, so a `local` open whose address is not an explicit path is
    // created unbound.
    let unix_path: Option<Vec<u8>> = match (&o.bind, o.local_family) {
        (UdpBindAddr::Unix(path), _) => Some(path.clone()),
        (UdpBindAddr::Ip(_), true) => Some(Vec::new()),
        (UdpBindAddr::Ip(_), false) => None,
    };

    if let Some(path) = unix_path {
        // OTP's `local_udp:getserv/1` has the single clause `getserv(0)`, so a
        // non-zero port with a Unix-domain address is a `function_clause`
        // before any socket is created.
        if port != 0 {
            return Err(Exception::function_clause_no_interner());
        }
        // `inet6` and a Unix-domain address are contradictory families.
        // OTP's `local_udp:open/2` calls `exit(Reason)` on an
        // `inet:udp_options/2` rejection, so the failure class is `exit`, not
        // `error`.
        if o.inet6 {
            return Err(Exception::exit(Term::atom(atom_badarg())));
        }
        return open_unix_datagram(path, o);
    }

    let UdpBindAddr::Ip(requested_ip) = o.bind else {
        unreachable!("the Unix-domain bind address was handled above")
    };
    let bind_ip = if o.inet6 {
        // If caller said `inet6` but didn't specify `{ip, _}`, bind on unspecified v6.
        if requested_ip == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            requested_ip
        }
    } else {
        requested_ip
    };

    let addr = SocketAddr::new(bind_ip, port);

    // Bind synchronously via std then hand to tokio, avoiding nested block_on.
    // Return `{error, Reason}` (not a raised exception) on bind failure,
    // matching OTP's `gen_udp:open` error convention. `{reuseport, true}` must
    // reach SO_REUSEPORT before bind for two sockets to share the port; the
    // default path keeps the untouched std fast bind.
    // `{netns, Path}` fixes the descriptor's network namespace at `socket(2)`,
    // so it is resolved before the bind. An unreachable namespace fails the
    // open with the host's own reason, as OTP reports; accepting the option and
    // binding in the default namespace would silently put the socket on the
    // wrong network.
    let bind_result = match netns.as_deref() {
        Some(path) => crate::resource::namespace_socket(
            path,
            socket2::Domain::for_address(addr),
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .and_then(|socket| {
            if o.reuseport {
                socket.set_reuse_port(true)?;
            }
            socket.bind(&addr.into())?;
            Ok(socket.into())
        }),
        None if o.reuseport => crate::resource::reuseport_bound_udp_socket(addr),
        None => std::net::UdpSocket::bind(addr),
    };
    let std_socket = match bind_result {
        Ok(s) => s,
        Err(e) => return Ok(error_tuple(io_error_term(&e))),
    };
    if let Err(e) = apply_common_open_opts(&std_socket, &o) {
        return Ok(error_tuple(e));
    }
    if let Some(tos) = o.tos {
        crate::resource::socket_set_tos(&std_socket, tos);
    }
    if let Err(error) = apply_udp_receive_options(&std_socket, o.recvtos, o.recvttl, o.recvtclass) {
        return Ok(error_tuple(io_error_term(&error)));
    }
    if let Err(e) = std_socket.set_nonblocking(true) {
        return Ok(error_tuple(io_error_term(&e)));
    }
    let tokio_socket = tokio::net::UdpSocket::from_std(std_socket)
        .map_err(|e| Exception::error(io_error_term(&e)))?;
    register_udp_socket(DatagramSocket::Inet(tokio_socket), o)
}

/// Bind (or leave unbound) an `AF_UNIX` `SOCK_DGRAM` socket and register it in
/// the same UDP registry the inet sockets live in.
///
/// An empty `path` creates the socket unbound -- OTP's unnamed `local_udp` end,
/// whose `inet:sockname` is `{local, <<>>}`. A non-empty path is bound with
/// `bind(2)`; a pre-existing socket file makes that fail with `eaddrinuse`,
/// which DREAM surfaces rather than unlinking silently (matching OTP and the
/// Unix-domain `gen_tcp:listen` path).
///
/// The `IPPROTO_IP`-level open options (`recvtos` / `recvttl` / `recvtclass`)
/// are still handed to the kernel here; it answers `ENOPROTOOPT` on an
/// `AF_UNIX` descriptor, which surfaces as `{error, einval}` exactly as OTP's
/// `inet_set_opts` does.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn open_unix_datagram(path: Vec<u8>, o: OpenOpts) -> Result<Term, Exception> {
    // Built through the shared address helper rather than
    // `UnixDatagram::bind`, whose `Path` argument cannot express the leading
    // NUL of a Linux abstract address (`{local, <<0, "name">>}`), which OTP
    // binds and echoes back from `inet:sockname`.
    let socket = match crate::resource::bound_unix_socket(&path, socket2::Type::DGRAM) {
        Ok(s) => s,
        Err(e) => return Ok(error_tuple(io_error_term(&e))),
    };
    let std_socket: std::os::unix::net::UnixDatagram = socket.into();
    if let Err(e) = apply_common_open_opts(&std_socket, &o) {
        return Ok(error_tuple(e));
    }
    // `IP_TOS` on an `AF_UNIX` descriptor is `ENOPROTOOPT`, and `inet_set_opts`
    // propagates that failure out of the open.
    if o.tos.is_some() {
        return Ok(error_tuple(Term::atom(atom_einval())));
    }
    if let Err(error) = apply_udp_receive_options(&std_socket, o.recvtos, o.recvttl, o.recvtclass) {
        return Ok(error_tuple(io_error_term(&error)));
    }
    if let Err(e) = std_socket.set_nonblocking(true) {
        return Ok(error_tuple(io_error_term(&e)));
    }
    let tokio_socket = match tokio::net::UnixDatagram::from_std(std_socket) {
        Ok(s) => s,
        Err(e) => return Ok(error_tuple(io_error_term(&e))),
    };
    register_udp_socket(DatagramSocket::Unix(tokio_socket), o)
}

/// Apply the `SOL_SOCKET`-level open options every datagram family shares.
///
/// `SO_BROADCAST`, `SO_RCVBUF`, `SO_SNDBUF`, and `SO_PRIORITY` are socket-level
/// options the kernel accepts on an `AF_UNIX` descriptor as readily as on an IP
/// one, so both open paths run this. Buffer sizes are best-effort (the kernel
/// clamps silently), matching `inet_drv.c:inet_set_opts` at open.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_common_open_opts(socket: &impl std::os::fd::AsFd, o: &OpenOpts) -> Result<(), Term> {
    let socket_ref = socket2::SockRef::from(socket);
    if o.broadcast
        && let Err(e) = socket_ref.set_broadcast(true)
    {
        return Err(io_error_term(&e));
    }
    if let Some(recbuf) = o.recbuf {
        let _ = socket_ref.set_recv_buffer_size(recbuf);
    }
    if let Some(sndbuf) = o.sndbuf {
        let _ = socket_ref.set_send_buffer_size(sndbuf);
    }
    if let Some(priority) = o.priority
        && crate::resource::socket_set_priority(socket, priority).is_err()
    {
        return Err(Term::atom(atom_einval()));
    }
    Ok(())
}

/// Wrap a bound datagram socket in a `UdpSocketState`, register it in the
/// per-VM UDP table, and arm the requested active mode. Shared by the inet and
/// Unix-domain open paths: everything past the family-specific bind is
/// identical.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn register_udp_socket(socket: DatagramSocket, o: OpenOpts) -> Result<Term, Exception> {
    let mut receive_control = 0;
    if o.recvtos == Some(true) {
        receive_control |= RECV_CONTROL_TOS;
    }
    if o.recvttl == Some(true) {
        receive_control |= RECV_CONTROL_TTL;
    }
    if o.recvtclass == Some(true) {
        receive_control |= RECV_CONTROL_TCLASS;
    }
    let owner = async_bif::owning_pid_attribution();
    // Clone before moving into UdpSocketState, so we still have it for the
    // active-mode arm below.
    let owner_clone = owner.clone();
    let state = UdpSocketState::with_mode(
        socket,
        owner,
        o.binary_mode,
        dreamvm_resources::io_accounting::current_or_standalone(),
    );
    state.update_soft_opts(|soft| {
        soft.deliver_term = o.deliver_term;
        soft.header = o.header;
    });
    if let Some(priority) = o.priority {
        state.update_soft_opts(|soft| {
            soft.priority = priority;
            soft.priority_explicit = true;
        });
    }
    state
        .inner
        .receive_control
        .store(receive_control, std::sync::atomic::Ordering::Release);
    let state = Resource::new_unregistered(state);
    let (_key, rref) = register_udp(state);
    let socket_term = Term::resource(rref.clone());

    // Arm active mode if requested (or the OTP default `{active, true}` when no
    // `{active, _}` was given). A passive open arms nothing.
    if let Some(mode) = o.active
        && mode.is_active()
        && let Some(owner_pid) = owner_clone.clone()
    {
        apply_udp_active_mode_inner(&socket_term, mode, owner_pid)?;
    }
    if o.active_notify_passive
        && let Some(owner_pid) = owner_clone
    {
        socket_delivery::notify_passive(owner_pid, rref, SocketKind::Udp);
    }

    Ok(ok_tuple(socket_term))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn apply_udp_receive_options(
    socket: &impl std::os::fd::AsFd,
    recvtos: Option<bool>,
    recvttl: Option<bool>,
    recvtclass: Option<bool>,
) -> std::io::Result<()> {
    let socket_ref = socket2::SockRef::from(socket);
    if let Some(enabled) = recvtos {
        socket_ref.set_recv_tos(enabled)?;
    }
    if let Some(enabled) = recvttl {
        let value = i32::from(enabled).to_ne_bytes();
        crate::raw_sockopt::raw_setsockopt(socket, libc::IPPROTO_IP, libc::IP_RECVTTL, &value)?;
    }
    if let Some(enabled) = recvtclass {
        socket_ref.set_recv_tclass_v6(enabled)?;
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn apply_udp_receive_options(
    _socket: &impl std::os::fd::AsFd,
    recvtos: Option<bool>,
    recvttl: Option<bool>,
    recvtclass: Option<bool>,
) -> std::io::Result<()> {
    if [recvtos, recvttl, recvtclass]
        .into_iter()
        .any(|enabled| enabled == Some(true))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "UDP ancillary receive is not hosted on this platform",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// inet_udp:open/1,2 + inet_udp:close/1 -- boot-probe intercept
// ---------------------------------------------------------------------------
//
// `inet_config:set_hostname/0` (`inet_config.erl:226`) opens a throwaway UDP
// probe socket at boot to read the OS hostname:
//
//   case inet_udp:open(0, []) of
//       {ok, U} -> Res = inet:gethostname(U), inet_udp:close(U), set_hostname(Res);
//       _       -> set_hostname({ok, []})
//   end.
//
// `inet_udp:open/2` resolves options via `inet:udp_options/2` then calls
// `inet:open_bind/8` -> `prim_inet:open`, the permanent port-driver stub
// (`{error, eafnosupport}`). So the probe failed and DREAM took the `{ok,[]}`
// clause -> `set_hostname("nohost")` -> `set_search_dom("nodomain")`, leaving
// `inet_db:res_option(domain)` as `"nodomain"` where OTP returns `[]` on a
// dotless hostname. `net_adm:localhost/0` then appended a spurious `.nodomain`
// that never resolved.
//
// DREAM owns a real in-VM UDP socket (`gen_udp:open`), so the probe can succeed:
// `inet_udp:open` routes to the same UDP open path, the boot takes the
// `{ok, U}` clause, `inet:gethostname(U)` (already intercepted, validates the
// retained socket) reads the real OS hostname. On a dotless hostname,
// `set_hostname` takes `{ok, Name}` with `Domain = []` -> domain stays `[]`.
//
// Routing is safe and narrow: the ONLY callers of `inet_udp:open`/`close` in
// OTP are `inet.erl` (the `gen_udp` backend, which DREAM shadows wholesale via
// its `gen_udp:open` BIF, so this path is never reached for normal UDP) and
// `inet_config.erl` (this boot probe). `inet_udp:close/1` -> `inet:udp_close/1`
// guards on `is_port(S)`, which a DREAM UDP resource is not, so `close` must be
// intercepted too or the probe's `inet_udp:close(U)` `function_clause`s.
//
// OTP source: `lib/kernel/src/inet_udp.erl` `open/1,2`, `close/1`;
// `lib/kernel/src/inet_config.erl:226` `set_hostname/0`.

/// Open the boot-probe UDP socket, degrading ANY failure to an `{error, _}`
/// VALUE rather than a raised exception.
///
/// `inet_udp:open/1,2` in OTP always returns `{ok, Socket} | {error, Reason}` --
/// it never raises -- and its boot-probe caller `inet_config:set_hostname/0`
/// relies on that: the `_ -> set_hostname({ok, []})` fallback clause expects a
/// value, and a raised exception would crash the `inet_db` start-up instead of
/// falling through. The native UDP open path raises `no_runtime` when invoked
/// during the in-process kernel boot with no tokio runtime installed (the
/// boot-fixture / unit harness). Catch that (and any other open exception) and
/// return `{error, eafnosupport}` -- the same value the permanent
/// `prim_inet:open` stub used to surface, so the no-runtime boot path falls
/// through to the OTP `{ok, []}` fallback exactly as before this intercept. When
/// a runtime IS present (the daemon / `dreamvm escript`) the probe succeeds and
/// the resolver domain default is OTP-correct.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn boot_probe_udp_open(port: u16, opts: Term) -> Term {
    match bif_udp_open_impl(port, opts) {
        Ok(t) => t,
        Err(_) => error_tuple(Term::atom(atom_eafnosupport())),
    }
}

/// `inet_udp:open(Port) -> {ok, Socket} | {error, Reason}` -- boot-probe
/// intercept routing to DREAM's native UDP open.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet_udp", name = "open", arity = 1, cost = 15)]
pub fn bif_inet_udp_open_1(port_term: Term) -> Result<Term, Exception> {
    let port = parse_bind_port(&port_term)?;
    Ok(boot_probe_udp_open(port, Term::nil()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet_udp", name = "open", arity = 1, cost = 15)]
pub fn bif_inet_udp_open_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match args.with_term_ref(0, selected_udp_bind_port) {
        Ok(Ok(port)) => selected_udp_open_terminal(call, args, port, OpenOpts::default(), true),
        Ok(Err(failure)) => selected_udp_parse_raise(call, failure),
        Err(_) => selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
}

/// `inet_udp:open(Port, Opts) -> {ok, Socket} | {error, Reason}` -- boot-probe
/// intercept routing to DREAM's native UDP open.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet_udp", name = "open", arity = 2, cost = 15)]
pub fn bif_inet_udp_open_2(port_term: Term, opts: Term) -> Result<Term, Exception> {
    let port = parse_bind_port(&port_term)?;
    Ok(boot_probe_udp_open(port, opts))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet_udp", name = "open", arity = 2, cost = 15)]
pub fn bif_inet_udp_open_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let port = match args.with_term_ref(0, selected_udp_bind_port) {
        Ok(Ok(port)) => port,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_udp_error_terminal(call, args, atom_eafnosupport());
    }
    match args.with_term_ref(1, selected_udp_open_options) {
        Ok(Ok(options)) => selected_udp_open_terminal(call, args, port, options, true),
        Ok(Err(_)) => selected_udp_error_terminal(call, args, atom_eafnosupport()),
        Err(_) => selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
}

/// `inet_udp:close(Socket) -> ok` -- boot-probe intercept routing to DREAM's
/// native UDP close (the OTP path `inet:udp_close/1` guards `is_port/1`, which
/// a DREAM UDP resource is not).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet_udp", name = "close", arity = 1, cost = 5)]
pub fn bif_inet_udp_close_1(socket_term: Term) -> Result<Term, Exception> {
    // Reuse the unified close walk; a non-UDP term is `ok` (OTP `udp_close` is
    // lenient -- it never raises on an already-gone socket).
    let _ = try_udp_close(&socket_term);
    Ok(Term::atom(atom_ok()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet_udp", name = "close", arity = 1, cost = 5)]
pub fn bif_inet_udp_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = args.with_term_ref(0, |socket| socket.retain_resource());
    let resource = match resource {
        Ok(Ok(resource)) => resource,
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_udp_close_raise(call, selected_udp_install_exception(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_))
        && let Some(resource) = resource
    {
        close_selected_udp_resource(&resource);
    }
    outcome
}

// ---------------------------------------------------------------------------
// gen_udp:close/1
// ---------------------------------------------------------------------------

/// `gen_udp:close(Socket) -> ok`
///
/// Close a UDP socket. Always returns `ok` (matches OTP).
///
/// OTP: `lib/kernel/src/gen_udp.erl:close/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "close", arity = 1, cost = 5)]
pub fn bif_udp_close_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let key = rref.as_ptr() as usize;

    let registry = current_or_standalone_udp_registry();
    let handles = registry.get(key).and_then(|res| {
        res.with_value(|us| (us.clone_inner(), us.delivery_id()))
            .ok()
    });

    if let Some((inner, delivery_id)) = handles {
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        udp_socket_close(&inner);
        registry.remove(key);
        crate::tcp::mark_closed(&rref);
        crate::tcp::notify_socket_down_atom(key, "normal");
    }

    Ok(Term::atom(atom_ok()))
}

/// Selected `gen_udp:close/1` keeps the exact resource allocation live until
/// its descriptor, active delivery, and monitor terminal are retired.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "close", arity = 1, cost = 5)]
pub fn bif_udp_close_1_selected<'call>(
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
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };

    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_udp_close_raise(call, selected_udp_install_exception(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        close_selected_udp_resource(&resource);
    }
    outcome
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_close_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected inet BIF installs at most one terminal")
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn close_selected_udp_resource(resource: &dreamvm_term::ResourceRef) {
    let key = resource.as_ptr() as usize;
    let registry = current_or_standalone_udp_registry();
    if let Some((inner, delivery_id)) = registry.get(key).and_then(|socket| {
        socket
            .with_value(|state| (state.clone_inner(), state.delivery_id()))
            .ok()
    }) {
        if let Some(delivery_id) = delivery_id {
            socket_delivery::deregister(delivery_id);
        }
        udp_socket_close(&inner);
        registry.remove(key);
        crate::tcp::mark_closed(resource);
        crate::tcp::notify_socket_down_atom(key, "normal");
    }
}

/// End everything parked on this socket. Idempotent.
///
/// Publishes the closed state *before* the notification so a receive that arms
/// its `Notified` after `notify_waiters` has already run still observes the
/// close from the flag rather than parking on a descriptor no BEAM process can
/// reach. See [`UdpInner::shutdown`] for why the wakeup is a broadcast.
fn udp_socket_close(inner: &UdpInner) {
    {
        let _state = inner
            .reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned");
        inner
            .closed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    inner.shutdown.notify_waiters();
    // The socket Arc drops when the last UdpInner clone releases.
}

/// Close a UDP socket identified by a resource term.
///
/// Returns `Some(ok)` if the term resolved to a live UDP socket and it was
/// closed. Returns `None` if the resource ref is not a UDP socket (caller
/// should try the TCP/listener path).
///
/// Used by `bif_inet_close_1` in `tcp.rs` to implement `inet:close/1` with
/// unified TCP+UDP dispatch without duplicating the UDP table walk.
///
/// OTP: `lib/kernel/src/inet.erl:close/1` delegates to `prim_inet:close`,
/// which routes by socket type internally.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn try_udp_close(socket_term: &Term) -> Option<Term> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return None,
    };

    let key = rref.as_ptr() as usize;

    let registry = current_or_standalone_udp_registry();
    let handles = registry.get(key).and_then(|res| {
        res.with_value(|us| (us.clone_inner(), us.delivery_id()))
            .ok()
    })?;

    let (inner, delivery_id) = handles;
    if let Some(id) = delivery_id {
        socket_delivery::deregister(id);
    }
    udp_socket_close(&inner);
    registry.remove(key);
    crate::tcp::mark_closed(&rref);
    crate::tcp::notify_socket_down_atom(key, "normal");

    Some(Term::atom(atom_ok()))
}

// ---------------------------------------------------------------------------
// Owner-EOL sweep
// ---------------------------------------------------------------------------

/// Close and deregister all UDP sockets owned by `owner`. Returns count closed.
///
/// Called from the scheduler's process-exit path alongside
/// `close_owned_sockets_for_owner` for TCP.
pub fn close_owned_udp_for_owner(
    registry: &UdpRegistry,
    owner: &dreamvm_term::Pid,
    handle: &tokio::runtime::Handle,
) -> usize {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        close_owned_udp_for_owner_with_reason(
            registry,
            &crate::monitor::current_or_standalone_monitor_registry(),
            owner,
            handle,
            &crate::tcp::socket_monitor_reason("normal"),
        )
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        close_owned_udp_for_owner_with_owned_reason(
            registry,
            &crate::monitor::current_or_standalone_monitor_registry(),
            owner,
            handle,
            &dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
        )
    }
}

/// Close an exiting process's UDP resources and propagate its actual exit
/// reason to socket monitors.
///
/// # Panics
///
/// Panics if `registry`'s socket mutex is poisoned, which only happens if
/// a prior holder of that lock panicked while it was held.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn close_owned_udp_for_owner_with_reason(
    registry: &UdpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    _handle: &tokio::runtime::Handle,
    reason: &Term,
) -> usize {
    close_owned_udp_for_owner_with_retained_reason(registry, monitor_registry, owner, reason)
}

/// Close an exiting process's selected UDP resources and retain its immutable
/// exit reason for every socket monitor.
///
/// # Panics
///
/// Panics if `registry`'s socket mutex is poisoned.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn close_owned_udp_for_owner_with_owned_reason(
    registry: &UdpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    _handle: &tokio::runtime::Handle,
    reason: &dreamvm_term::OwnedTerm,
) -> usize {
    close_owned_udp_for_owner_with_retained_reason(registry, monitor_registry, owner, reason)
}

fn close_owned_udp_for_owner_with_retained_reason(
    registry: &UdpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    reason: &crate::tcp::RetainedSocketMonitorReason,
) -> usize {
    let victims: Vec<(usize, dreamvm_term::ResourceRef, UdpInner, Option<u64>)> = registry
        .sockets
        .lock()
        .expect("UDP registry poisoned")
        .iter()
        .filter_map(|(key, res)| {
            res.with_value(|us| {
                if us.owner().as_ref() == Some(owner) {
                    Some((
                        *key,
                        res.as_resource_ref(),
                        us.clone_inner(),
                        us.delivery_id(),
                    ))
                } else {
                    None
                }
            })
            .ok()
            .flatten()
        })
        .collect();

    for (key, rref, inner, delivery_id) in &victims {
        if let Some(id) = delivery_id {
            socket_delivery::deregister(*id);
        }
        udp_socket_close(inner);
        registry.remove(*key);
        crate::tcp::mark_closed(rref);
        crate::tcp::notify_retained_socket_down(monitor_registry, *key, reason);
    }

    victims.len()
}

// ---------------------------------------------------------------------------
// gen_udp:send/3 -- {Socket, {IP, Port}, Data}
// ---------------------------------------------------------------------------

/// `gen_udp:send(Socket, {IP, Port}, Data) -> ok | {error, Reason}`
///
/// Send a datagram to the given `{IP, Port}` destination.
///
/// OTP: `lib/kernel/src/gen_udp.erl:send/3`
// ---------------------------------------------------------------------------
// gen_udp:send/4 -- (Socket, IP, Port, Data)
// ---------------------------------------------------------------------------

/// `gen_udp:send(Socket, Host, Port, Data) -> ok | {error, Reason}`
///
/// Send a datagram to `Host:Port`. `Host` accepts the full
/// `gen_tcp:connect/3` address space -- IP literals (atom / binary / list /
/// tuple) and DNS hostnames (resolved via `tokio::net::lookup_host`). `Port`
/// accepts an integer or a service-name atom (resolved via `/etc/services`).
/// This mirrors OTP's `gen_udp:send/4`, which resolves `Host` with
/// `Mod:getaddr/1` and `Port` with `Mod:getserv/1` before the driver call.
///
/// OTP: `gen_udp:send/4`.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_send_destination(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<(crate::tcp::ConnectHost, u16), SelectedUdpOpenParseFailure> {
    if selected_udp_projection(value.tuple_arity())? != Some(2) {
        return Err(SelectedUdpOpenParseFailure::Badarg);
    }
    let first = selected_udp_projection(value.with_tuple_element(0, |first| first.as_atom()))?
        .ok_or(SelectedUdpOpenParseFailure::Corrupt)?;
    if selected_udp_projection(first)?.is_some_and(|atom| atom.as_str() == "local") {
        let path = selected_udp_projection(value.with_tuple_element(1, selected_udp_bytes))?
            .ok_or(SelectedUdpOpenParseFailure::Corrupt)??;
        return Ok((crate::tcp::ConnectHost::Unix(path), 0));
    }
    let host = selected_udp_projection(value.with_tuple_element(0, selected_udp_connect_host))?
        .ok_or(SelectedUdpOpenParseFailure::Corrupt)??;
    let port = selected_udp_projection(value.with_tuple_element(1, selected_udp_connect_port))?
        .ok_or(SelectedUdpOpenParseFailure::Corrupt)??;
    Ok((host, port))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_send_resolved_admit<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: dreamvm_term::ResourceRef,
    host: crate::tcp::ConnectHost,
    port: u16,
    data: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(socket) = lookup_udp(&resource) else {
        return if crate::tcp::is_closed_handle_pub(&resource) {
            selected_udp_error_terminal(call, args, atom_closed())
        } else {
            selected_udp_close_raise(call, ExceptionSpec::Badarg)
        };
    };
    let inner = match socket.with_value(|socket| socket.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
    };
    match trap_io(
        async move { udp_send_resolved(&inner, host, port, data).await },
        || UdpTrapReply::Error(atom_closed()),
        selected_udp_reply_resume,
        || selected_udp_reply_resume(UdpTrapReply::Error(atom_closed())),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_udp_reply_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

/// Selected destination send resolves a `{Host, Port}` or `{local, Path}`
/// while rooted, then gives the host worker only detached address and bytes.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 3, cost = 15)]
pub fn bif_udp_send_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let (host, port) = match args.with_term_ref(1, selected_udp_send_destination) {
        Ok(Ok(destination)) => destination,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(2, selected_udp_send_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    selected_udp_send_resolved_admit(call, args, resource, host, port, data)
}

/// Selected host and port send retains the same lexical order as the classic
/// producer: port service, host address, then iodata before socket admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 4, cost = 15)]
pub fn bif_udp_send_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let port = match args.with_term_ref(2, selected_udp_connect_port) {
        Ok(Ok(port)) => port,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let host = match args.with_term_ref(1, selected_udp_connect_host) {
        Ok(Ok(host)) => host,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(3, selected_udp_send_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    selected_udp_send_resolved_admit(call, args, resource, host, port, data)
}

/// Resolve a `(Host, Port)` send destination to candidate `SocketAddr`s.
///
/// An IP literal yields a single address. A hostname is resolved via
/// `tokio::net::lookup_host`, which may return both IPv4 and IPv6 records
/// (OTP's `getaddr/1` resolves the same set). A resolution failure or empty
/// result yields the `nxdomain` atom (OTP `inet:format_error(nxdomain)`).
async fn resolve_send_dest(
    host: crate::tcp::ConnectHost,
    port: u16,
) -> Result<Vec<Endpoint>, erly_symbols::Atom> {
    match host {
        crate::tcp::ConnectHost::Ip(ip) => Ok(vec![Endpoint::Inet(SocketAddr::new(ip, port))]),
        // A `{local, Path}` destination needs no resolution: the path IS the
        // address. `Port` is the redundant zero OTP's `local_udp:send/4` clause
        // requires, and it never reaches the wire.
        crate::tcp::ConnectHost::Unix(path) => Ok(vec![Endpoint::Unix(path)]),
        crate::tcp::ConnectHost::Name(name) => {
            match tokio::net::lookup_host((name.as_str(), port)).await {
                Ok(it) => {
                    let addrs: Vec<Endpoint> = it.map(Endpoint::Inet).collect();
                    if addrs.is_empty() {
                        Err(atom_nxdomain())
                    } else {
                        Ok(addrs)
                    }
                }
                Err(_) => Err(atom_nxdomain()),
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn nix_io_error(error: nix::errno::Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(error as i32)
}

/// Receive one datagram and the IP control messages enabled on its socket.
///
/// `tokio::net::UdpSocket` does not expose `recvmsg(2)`. Nix supplies the safe
/// syscall wrapper; Tokio's `async_io` keeps its readiness state coherent with
/// the rest of the socket implementation.
///
/// `scratch` is the caller-owned landing area, `RECV_BUFFER_BYTES` long. The
/// returned payload is an exact-size copy of the bytes the kernel wrote, so
/// the buffer is free for the next datagram the moment this returns; see
/// [`UdpInner::recv_scratch`] for why it is not allocated here.
fn same_endpoint(left: &Endpoint, right: &Endpoint) -> bool {
    match (left, right) {
        (Endpoint::Inet(left), Endpoint::Inet(right)) => left == right,
        (Endpoint::Unix(left), Endpoint::Unix(right)) => left == right,
        _ => false,
    }
}

/// Receive from the published connected peer, discarding datagrams that were
/// queued from another sender while reconnect had the descriptor temporarily
/// disassociated. `recv_from` retains the real sender identity while
/// propagating the same asynchronous descriptor errors as `recv`.
async fn udp_recv_from_connected_peer(
    socket: &DatagramSocket,
    expected_peer: &Endpoint,
    scratch: &mut [u8],
) -> std::io::Result<ReceivedDatagram> {
    if matches!(expected_peer, Endpoint::Unix(_)) {
        let bytes = socket.recv(scratch).await?;
        return Ok((expected_peer.clone(), Vec::new(), scratch[..bytes].to_vec()));
    }
    loop {
        let (bytes, actual_peer) = socket.recv_from(scratch).await?;
        if same_endpoint(&actual_peer, expected_peer) {
            return Ok((actual_peer, Vec::new(), scratch[..bytes].to_vec()));
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
async fn udp_recv_datagram(
    socket: &DatagramSocket,
    published_peer: Option<&Endpoint>,
    receive_control: bool,
    scratch: &mut [u8],
) -> std::io::Result<ReceivedDatagram> {
    // The connected driver path does not return ancillary values. Preserve
    // sender identity long enough to reject a datagram queued during the
    // reconnect's AF_UNSPEC window; otherwise `recv(2)` would relabel that
    // stale datagram as the newly published peer.
    if let Some(peer) = published_peer {
        return udp_recv_from_connected_peer(socket, peer, scratch).await;
    }
    // The `recvmsg(2)` path exists only to collect `IPPROTO_IP` control values,
    // which an `AF_UNIX` socket can never carry (its `recvtos`/`recvttl`/
    // `recvtclass` setopts are refused by the kernel), so a Unix-domain socket
    // always takes the plain `recvfrom` path.
    let Some(socket) = socket.as_inet().filter(|_| receive_control) else {
        let (bytes, peer) = socket.recv_from(scratch).await?;
        return Ok((peer, Vec::new(), scratch[..bytes].to_vec()));
    };
    // `async_io` may call its closure on any worker thread and more than
    // once, so the borrow is handed over through a lock rather than captured
    // directly. It is never contended: one receive owns the buffer.
    let scratch = std::sync::Mutex::new(scratch);
    socket
        .async_io(Interest::READABLE, || {
            use nix::sys::socket::{ControlMessageOwned, MsgFlags, SockaddrStorage, recvmsg};

            let mut buffer = scratch.lock().expect("udp recv scratch poisoned");
            let mut cmsg_buffer = nix::cmsg_space!(libc::c_int, u8, libc::c_int);
            let (peer, ancillary, bytes) = {
                let mut iov = [IoSliceMut::new(&mut buffer[..])];
                let message = recvmsg::<SockaddrStorage>(
                    socket.as_raw_fd(),
                    &mut iov,
                    Some(&mut cmsg_buffer),
                    MsgFlags::empty(),
                )
                .map_err(nix_io_error)?;

                let peer = match message.address {
                    Some(address) => {
                        if let Some(address) = address.as_sockaddr_in() {
                            SocketAddr::from(address.to_owned())
                        } else if let Some(address) = address.as_sockaddr_in6() {
                            SocketAddr::from(address.to_owned())
                        } else {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "UDP recvmsg returned a non-IP peer",
                            ));
                        }
                    }
                    None => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "UDP recvmsg omitted the peer address",
                        ));
                    }
                };

                let mut ancillary = Vec::new();
                for control in message.cmsgs().map_err(nix_io_error)? {
                    match control {
                        ControlMessageOwned::Ipv4Ttl(value) => {
                            if let Ok(value) = u8::try_from(value) {
                                ancillary.push(DatagramAncillary::Ttl(value));
                            }
                        }
                        ControlMessageOwned::Ipv4Tos(value) => {
                            ancillary.push(DatagramAncillary::Tos(value));
                        }
                        ControlMessageOwned::Ipv6TClass(value) => {
                            if let Ok(value) = u8::try_from(value) {
                                ancillary.push(DatagramAncillary::TClass(value));
                            }
                        }
                        _ => {}
                    }
                }
                (Endpoint::Inet(peer), ancillary, message.bytes)
            };
            Ok((peer, ancillary, buffer[..bytes].to_vec()))
        })
        .await
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
async fn udp_recv_datagram(
    socket: &DatagramSocket,
    published_peer: Option<&Endpoint>,
    _receive_control: bool,
    scratch: &mut [u8],
) -> std::io::Result<ReceivedDatagram> {
    if let Some(peer) = published_peer {
        return udp_recv_from_connected_peer(socket, peer, scratch).await;
    }
    let (bytes, peer) = socket.recv_from(scratch).await?;
    Ok((peer, Vec::new(), scratch[..bytes].to_vec()))
}

/// Send one datagram with per-message IPv4 or IPv6 control values.
#[cfg(any(target_os = "linux", target_os = "android"))]
async fn udp_send_ancillary(
    socket: &UdpSocket,
    destination: SocketAddr,
    data: &[u8],
    ancillary: SendAncillary,
) -> std::io::Result<usize> {
    socket
        .async_io(Interest::WRITABLE, || {
            use nix::sys::socket::{ControlMessage, MsgFlags, SockaddrIn, SockaddrIn6, sendmsg};

            let iov = [IoSlice::new(data)];
            match destination {
                SocketAddr::V4(address) => {
                    let ttl = ancillary.ttl.map(i32::from);
                    let mut controls = Vec::with_capacity(2);
                    if let Some(value) = ttl.as_ref() {
                        controls.push(ControlMessage::Ipv4Ttl(value));
                    }
                    if let Some(value) = ancillary.tos.as_ref() {
                        controls.push(ControlMessage::Ipv4Tos(value));
                    }
                    sendmsg(
                        socket.as_raw_fd(),
                        &iov,
                        &controls,
                        MsgFlags::empty(),
                        Some(&SockaddrIn::from(address)),
                    )
                    .map_err(nix_io_error)
                }
                SocketAddr::V6(address) => {
                    let tclass = ancillary.tclass.map(i32::from);
                    let mut controls = Vec::with_capacity(1);
                    if let Some(value) = tclass.as_ref() {
                        controls.push(ControlMessage::Ipv6TClass(value));
                    }
                    sendmsg(
                        socket.as_raw_fd(),
                        &iov,
                        &controls,
                        MsgFlags::empty(),
                        Some(&SockaddrIn6::from(address)),
                    )
                    .map_err(nix_io_error)
                }
            }
        })
        .await
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
async fn udp_send_ancillary(
    _socket: &UdpSocket,
    _destination: SocketAddr,
    _data: &[u8],
    _ancillary: SendAncillary,
) -> std::io::Result<usize> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "per-datagram IP options are not hosted on this platform",
    ))
}

/// Resolve `host`/`port` and send `data`, trying each candidate address until
/// one succeeds. Resolving `"localhost"` yields both `127.0.0.1` and `::1`;
/// an IPv4-bound socket cannot send to the IPv6 record, so we fall through to
/// the next address rather than failing on the first family mismatch.
async fn udp_send_resolved(
    inner: &UdpInner,
    host: crate::tcp::ConnectHost,
    port: u16,
    data: Vec<u8>,
) -> UdpTrapReply {
    let dests = match resolve_send_dest(host, port).await {
        Ok(d) => d,
        Err(reason) => return UdpTrapReply::Error(reason),
    };
    let mut last_err = None;
    for dest in &dests {
        match udp_send(inner, dest, data.clone()).await {
            Ok(()) => return UdpTrapReply::Atom(atom_ok()),
            Err(e) => last_err = Some(e),
        }
    }
    UdpTrapReply::Error(io_error_atom(
        &last_err.expect("non-empty dest list had an error"),
    ))
}

async fn udp_send_resolved_ancillary(
    inner: &UdpInner,
    host: crate::tcp::ConnectHost,
    port: u16,
    data: Vec<u8>,
    ancillary: SendAncillary,
) -> UdpTrapReply {
    let dests = match resolve_send_dest(host, port).await {
        Ok(d) => d,
        Err(reason) => return UdpTrapReply::Error(reason),
    };
    let _io_guard = inner.lock_descriptor_io().await;
    let socket = { inner.socket.lock().await.clone() };
    let Some(socket) = socket else {
        return UdpTrapReply::Error(atom_closed());
    };

    // Per-datagram IP control messages are `IPPROTO_IP` / `IPPROTO_IPV6`
    // values; a Unix-domain destination has no such thing, and OTP's
    // `local_udp:send/4` only accepts the empty ancillary list (a non-empty one
    // reaches `inet_drv`'s cmsg encoder, which rejects it).
    let Some(inet_socket) = socket.as_inet() else {
        return UdpTrapReply::Error(atom_einval());
    };
    let mut last_err = None;
    for destination in dests {
        let Endpoint::Inet(destination) = destination else {
            return UdpTrapReply::Error(atom_einval());
        };
        match udp_send_ancillary(inet_socket, destination, &data, ancillary).await {
            Ok(bytes) => {
                inner.stats.record_send(bytes);
                return UdpTrapReply::Atom(atom_ok());
            }
            Err(error) => last_err = Some(error),
        }
    }
    UdpTrapReply::Error(io_error_atom(
        &last_err.expect("non-empty destination list had an error"),
    ))
}

async fn udp_send(inner: &UdpInner, dest: &Endpoint, data: Vec<u8>) -> Result<(), std::io::Error> {
    let _io_guard = inner.lock_descriptor_io().await;
    let guard = inner.socket.lock().await;
    match &*guard {
        Some(sock) => {
            let n = sock.send_to(&data, dest).await?;
            inner.stats.record_send(n);
            Ok(())
        }
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "udp socket closed",
        )),
    }
}

// ---------------------------------------------------------------------------
// gen_udp:recv/2
// ---------------------------------------------------------------------------

/// `gen_udp:recv(Socket, Length) -> {ok, {IP, Port, Data}} | {error, Reason}`
///
/// Receive a UDP datagram in passive mode. `Length` is accepted but ignored
/// (UDP datagrams are not framed; the OS delivers the whole datagram).
///
/// OTP: `lib/kernel/src/gen_udp.erl:recv/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "recv", arity = 2, cost = 20)]
pub fn bif_udp_recv_2(socket_term: Term, length_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        // The public gen_udp clause is guarded by is_port(Socket).
        _ => return Err(Exception::function_clause_no_interner()),
    };

    // Length is retained only for API compatibility, but prim_inet still
    // validates the driver command's unsigned 32-bit field. The public recv/2
    // clause separately requires an integer, so a non-integer is
    // function_clause while an out-of-range integer reaches the driver as
    // {error, einval}.
    let valid_length = match length_term.view() {
        ReprView::Int(n) => (0..=i64::from(u32::MAX)).contains(&n),
        ReprView::BigInt(_) => false,
        _ => return Err(Exception::function_clause_no_interner()),
    };
    if !valid_length {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    let res = match lookup_udp(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(udp_dead_handle(&rref)?)),
    };
    // A passive `recv` on a socket in any active mode is `{error, einval}` in
    // OTP -- the driver refuses (`prim_inet:recv0` -> `ctl` returns einval when
    // the socket is active). DREAM previously trapped, stealing the datagram
    // from (or deadlocking against) the active-mode reader task.
    if udp_is_active(&res) {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }
    let (inner, binary_mode) = res
        .with_value(|us| (us.clone_inner(), us.binary_mode()))
        .map_err(|_| badarg())?;

    // Split async I/O from the payload BUILD so a list-mode datagram's charlist
    // is consed in-slot at resume (GC-reclaimable) rather than off-slot on a
    // tokio worker. See `trap_io_build`.
    trap_io_build(
        async move { udp_recv(&inner, None).await },
        move |io| udp_recv_io_to_term(io, binary_mode),
        #[cfg(feature = "term-heap-kernel-migration")]
        move |io, builder| build_udp_recv_io(io, binary_mode, builder),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedUdpRecvLength {
    Valid,
    Invalid,
    NotInteger,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_recv_length(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<SelectedUdpRecvLength, SelectedUdpOpenParseFailure> {
    match selected_udp_projection(value.class())? {
        dreamvm_term::LexicalTermClass::Integer => match value.as_small() {
            Some(length) if (0..=i64::from(u32::MAX)).contains(&length) => {
                Ok(SelectedUdpRecvLength::Valid)
            }
            _ => Ok(SelectedUdpRecvLength::Invalid),
        },
        _ => Ok(SelectedUdpRecvLength::NotInteger),
    }
}

/// Selected passive receive leaves datagram bytes off the process heap until
/// the destination resumes. The host operation preserves the existing close,
/// reconnect, active-reader handoff, and cancellation behavior.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "recv", arity = 2, cost = 20)]
pub fn bif_udp_recv_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    match args.with_term_ref(1, selected_udp_recv_length) {
        Ok(Ok(SelectedUdpRecvLength::Valid)) => {}
        Ok(Ok(SelectedUdpRecvLength::Invalid)) => {
            return selected_udp_error_terminal(call, args, atom_einval());
        }
        Ok(Ok(SelectedUdpRecvLength::NotInteger)) => {
            return selected_udp_close_raise(call, ExceptionSpec::FunctionClause);
        }
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
    selected_udp_recv_admit(call, args, resource, None)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_recv_admit<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: dreamvm_term::ResourceRef,
    timeout_ms: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(socket) = lookup_udp(&resource) else {
        return if crate::tcp::is_closed_handle_pub(&resource) {
            selected_udp_error_terminal(call, args, atom_closed())
        } else {
            selected_udp_close_raise(call, ExceptionSpec::Badarg)
        };
    };
    if udp_is_active(&socket) {
        return selected_udp_error_terminal(call, args, atom_einval());
    }
    let (inner, binary_mode) =
        match socket.with_value(|socket| (socket.clone_inner(), socket.binary_mode())) {
            Ok(state) => state,
            Err(_) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        };
    // The generic host trap detaches a Tokio producer when its owner drops the
    // pending trap. A receive must stop reading after its caller exits, or it
    // could consume another process's later datagram. Dropping the sender
    // wakes this host branch and drops its pending receive.
    let (cancel_sender, cancel_receiver) = tokio::sync::oneshot::channel::<()>();
    match trap_io_build(
        async move {
            tokio::select! {
                biased;
                _ = cancel_receiver => Err(socket_closed_error()),
                received = async {
                    match timeout_ms {
                        None => udp_recv(&inner, None).await,
                        Some(milliseconds) => {
                            match tokio::time::timeout(
                                std::time::Duration::from_millis(milliseconds),
                                udp_recv(&inner, None),
                            ).await {
                                Ok(received) => received,
                                Err(_) => Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    "timeout",
                                )),
                            }
                        }
                    }
                } => received,
            }
        },
        || Err(socket_closed_error()),
        move |io| selected_udp_recv_resume(io, binary_mode),
        move || selected_udp_recv_resume(Err(socket_closed_error()), binary_mode),
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => {
            match call.return_built(args, &[], move |builder| {
                build_udp_recv_native(io, binary_mode, builder)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    selected_udp_close_raise(call, selected_udp_install_exception(failure))
                }
            }
        }
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let _cancel_on_drop = cancel_sender;
                future.await
            }))
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

/// Build the udp recv `{ok, {IP, Port, Data}}` / `{error, _}` term from the raw
/// I/O result, honouring `{mode, _}`. Run in-slot at resume (the `trap_io_build`
/// build closure) so a list-mode `Data` charlist is GC-reclaimable.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_recv_io_to_term(io: Result<ReceivedDatagram, std::io::Error>, binary_mode: bool) -> Term {
    match io {
        Ok((from, ancillary, data)) => ok_tuple(udp_recv_tuple(from, ancillary, data, binary_mode)),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            error_tuple(Term::atom(atom_timeout()))
        }
        Err(e) => error_tuple(io_error_term(&e)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_udp_recv_io(
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match io {
        Ok((from, ancillary, data)) => {
            let (address, port) = match from {
                Endpoint::Inet(from) => (
                    crate::selected_build::ip(builder, from.ip())?,
                    builder.small(i64::from(from.port()))?,
                ),
                Endpoint::Unix(path) if path.is_empty() => {
                    let family = crate::selected_build::atom(builder, "unspec")?;
                    let path = crate::selected_build::binary(builder, Vec::new())?;
                    (
                        crate::selected_build::tuple(builder, &[family, path])?,
                        builder.small(0)?,
                    )
                }
                Endpoint::Unix(path) => {
                    let family = crate::selected_build::atom(builder, "local")?;
                    let path = crate::selected_build::binary(builder, path)?;
                    (
                        crate::selected_build::tuple(builder, &[family, path])?,
                        builder.small(0)?,
                    )
                }
            };
            let payload = crate::selected_build::bytes(builder, &data, binary_mode)?;
            let inner = if ancillary.is_empty() {
                crate::selected_build::tuple(builder, &[address, port, payload])?
            } else {
                let mut values = Vec::with_capacity(ancillary.len());
                for item in ancillary {
                    let (name, value) = match item {
                        DatagramAncillary::Ttl(value) => ("ttl", value),
                        DatagramAncillary::Tos(value) => ("tos", value),
                        DatagramAncillary::TClass(value) => ("tclass", value),
                    };
                    let name = crate::selected_build::atom(builder, name)?;
                    let value = builder.small(i64::from(value))?;
                    values.push(crate::selected_build::tuple(builder, &[name, value])?);
                }
                let ancillary = crate::selected_build::list(builder, &values)?;
                crate::selected_build::tuple(builder, &[address, port, ancillary, payload])?
            };
            crate::selected_build::ok_value(builder, inner)?
        }
        Err(error) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                atom_timeout()
            } else {
                io_error_atom(&error)
            };
            crate::selected_build::error(builder, reason)?
        }
    };
    builder.select_result(result)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_udp_recv_native_ip<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    address: IpAddr,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut fields = Vec::new();
    fields
        .try_reserve_exact(if address.is_ipv4() { 4 } else { 8 })
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    match address {
        IpAddr::V4(address) => {
            for octet in address.octets() {
                fields.push(builder.small(i64::from(octet))?);
            }
        }
        IpAddr::V6(address) => {
            for segment in address.segments() {
                fields.push(builder.small(i64::from(segment))?);
            }
        }
    }
    builder.tuple(&fields)
}

/// Off-slot completion uses the same output shape as the destination resume
/// recipe. It builds directly into the selected caller instead of creating an
/// owning `Term` or returning process storage from the worker.
#[cfg(feature = "term-heap-kernel-migration")]
fn build_udp_recv_native(
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
    builder: &mut NativeBuild<'_, '_>,
) -> Result<(), RegionSetTermBuildRejection> {
    let result = match io {
        Ok((from, ancillary, data)) => {
            let (address, port) = match from {
                Endpoint::Inet(from) => (
                    build_udp_recv_native_ip(builder, from.ip())?,
                    builder.small(i64::from(from.port()))?,
                ),
                Endpoint::Unix(path) => {
                    let family = builder.atom(erly_symbols::Atom::known(if path.is_empty() {
                        "unspec"
                    } else {
                        "local"
                    }))?;
                    let path = builder.binary(path)?;
                    (builder.tuple(&[family, path])?, builder.small(0)?)
                }
            };
            let payload = if binary_mode {
                builder.binary(data)?
            } else {
                let mut tail = builder.nil()?;
                for byte in data.into_iter().rev() {
                    let head = builder.small(i64::from(byte))?;
                    tail = builder.cons(head, tail)?;
                }
                tail
            };
            let inner = if ancillary.is_empty() {
                builder.tuple(&[address, port, payload])?
            } else {
                let mut items = Vec::new();
                items
                    .try_reserve_exact(ancillary.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for item in ancillary {
                    let (name, value) = match item {
                        DatagramAncillary::Ttl(value) => ("ttl", value),
                        DatagramAncillary::Tos(value) => ("tos", value),
                        DatagramAncillary::TClass(value) => ("tclass", value),
                    };
                    let name = builder.atom(erly_symbols::Atom::known(name))?;
                    let value = builder.small(i64::from(value))?;
                    items.push(builder.tuple(&[name, value])?);
                }
                let mut list = builder.nil()?;
                for item in items.into_iter().rev() {
                    list = builder.cons(item, list)?;
                }
                builder.tuple(&[address, port, list, payload])?
            };
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.tuple(&[ok, inner])?
        }
        Err(error) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                atom_timeout()
            } else {
                io_error_atom(&error)
            };
            let error = builder.atom(erly_symbols::Atom::known("error"))?;
            let reason = builder.atom(reason)?;
            builder.tuple(&[error, reason])?
        }
    };
    builder.select(result)
}

/// Return `true` if the UDP socket is currently in an active mode (`once`,
/// `true`, or `N`). A passive `recv` on an active socket is `{error, einval}`.
fn udp_is_active(res: &Resource<UdpSocketState>) -> bool {
    let delivery_id = res.with_value(|us| us.delivery_id()).ok().flatten();
    match delivery_id {
        Some(id) => socket_delivery::active_mode(id)
            .map(|m| m.is_active())
            .unwrap_or(false),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// gen_udp:recv/3
// ---------------------------------------------------------------------------

/// `gen_udp:recv(Socket, Length, Timeout) -> {ok, {IP, Port, Data}} | {error, Reason}`
///
/// Receive a UDP datagram with a timeout in milliseconds.
///
/// OTP: `lib/kernel/src/gen_udp.erl:recv/3`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "recv", arity = 3, cost = 20)]
pub fn bif_udp_recv_3(
    socket_term: Term,
    length_term: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        // Unlike recv/2, the public recv/3 clause guards only Socket. Length
        // and Timeout are validated by prim_inet and therefore answer einval.
        _ => return Err(Exception::function_clause_no_interner()),
    };

    let valid_length = matches!(
        length_term.view(),
        ReprView::Int(n) if (0..=i64::from(u32::MAX)).contains(&n)
    );
    if !valid_length {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    // prim_inet accepts finite timeouts in 0..16#ffffffff (exclusive upper
    // bound), plus infinity. Invalid terms are driver-level einval values.
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if (0..i64::from(u32::MAX)).contains(&n) => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_einval()),
            )));
        }
    };

    let res = match lookup_udp(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(udp_dead_handle(&rref)?)),
    };
    if udp_is_active(&res) {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }
    let (inner, binary_mode) = res
        .with_value(|us| (us.clone_inner(), us.binary_mode()))
        .map_err(|_| badarg())?;

    // Split async I/O from the payload BUILD (#47); timeout still applies to the
    // I/O, the term builds in-slot at resume via `trap_io_build`.
    trap_io_build(
        async move {
            match timeout_ms {
                None => udp_recv(&inner, None).await,
                Some(ms) => {
                    let dur = std::time::Duration::from_millis(ms);
                    match tokio::time::timeout(dur, udp_recv(&inner, None)).await {
                        Ok(r) => r,
                        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                    }
                }
            }
        },
        move |io| udp_recv_io_to_term(io, binary_mode),
        #[cfg(feature = "term-heap-kernel-migration")]
        move |io, builder| build_udp_recv_io(io, binary_mode, builder),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedUdpRecvTimeout {
    Infinite,
    Finite(u64),
    Invalid,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_recv_timeout(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<SelectedUdpRecvTimeout, SelectedUdpOpenParseFailure> {
    if let Some(milliseconds) = value.as_small() {
        return Ok(if (0..i64::from(u32::MAX)).contains(&milliseconds) {
            SelectedUdpRecvTimeout::Finite(milliseconds as u64)
        } else {
            SelectedUdpRecvTimeout::Invalid
        });
    }
    Ok(
        if selected_udp_projection(value.as_atom())?.is_some_and(|atom| atom.as_str() == "infinity")
        {
            SelectedUdpRecvTimeout::Infinite
        } else {
            SelectedUdpRecvTimeout::Invalid
        },
    )
}

/// Selected timed receive shares the passive owner and cancellation path with
/// `recv/2`. Only its lexical length and deadline rules differ.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "recv", arity = 3, cost = 20)]
pub fn bif_udp_recv_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    match args.with_term_ref(1, selected_udp_recv_length) {
        Ok(Ok(SelectedUdpRecvLength::Valid)) => {}
        Ok(Ok(SelectedUdpRecvLength::Invalid | SelectedUdpRecvLength::NotInteger)) => {
            return selected_udp_error_terminal(call, args, atom_einval());
        }
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
    let timeout_ms = match args.with_term_ref(2, selected_udp_recv_timeout) {
        Ok(Ok(SelectedUdpRecvTimeout::Infinite)) => None,
        Ok(Ok(SelectedUdpRecvTimeout::Finite(milliseconds))) => Some(milliseconds),
        Ok(Ok(SelectedUdpRecvTimeout::Invalid)) => {
            return selected_udp_error_terminal(call, args, atom_einval());
        }
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    selected_udp_recv_admit(call, args, resource, timeout_ms)
}

/// Receive one datagram for the passive path, ending early if the socket is
/// closed under the caller.
///
/// The close race covers the whole body, not just the receive: a passive caller
/// that is still queued on [`UdpInner::socket`] behind another receive is just
/// as parked as one already sitting on the descriptor, and `gen_udp:close/1`
/// owes both of them `{error, closed}`.
async fn udp_recv(
    inner: &UdpInner,
    _max_len: Option<usize>,
) -> Result<ReceivedDatagram, std::io::Error> {
    loop {
        let io_guard = inner.lock_descriptor_io().await;
        let reconnect_changed = inner.reconnect.changed.notified();
        tokio::pin!(reconnect_changed);
        reconnect_changed.as_mut().enable();
        if inner.reconnecting() {
            drop(io_guard);
            reconnect_changed.await;
            continue;
        }

        // A datagram the active-mode reader had already taken off the
        // descriptor when the socket went passive underneath it comes first:
        // it arrived before anything still queued in the kernel, and it is
        // already counted in `stats`.
        if let Some(datagram) = inner.take_parked() {
            return Ok(datagram);
        }

        // Arm the close signal before observing the closed flag, so a close
        // landing between the two is seen by one of them rather than missed by
        // both.
        let closed = inner.shutdown.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if inner.is_closed() {
            return Err(socket_closed_error());
        }

        let published_peer = inner.connected_peer();
        let receive = async {
            let guard = inner.socket.lock().await;
            match &*guard {
                Some(sock) => {
                    // Retain the outer guard across the receive so concurrent
                    // passive callers cannot consume the same socket at once.
                    let mut scratch = inner.recv_scratch.lock().await;
                    let (peer, ancillary, data) = udp_recv_datagram(
                        sock,
                        published_peer.as_ref(),
                        inner.receives_control(),
                        &mut scratch,
                    )
                    .await?;
                    inner.stats.record_recv(data.len());
                    Ok((peer, ancillary, data))
                }
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "udp socket closed",
                )),
            }
        };

        let received = tokio::select! {
            biased;
            () = &mut closed => return Err(socket_closed_error()),
            () = &mut reconnect_changed => None,
            received = receive => Some(received),
        };
        drop(io_guard);
        if let Some(received) = received {
            return received;
        }
    }
}

/// Build the `{IP, Port, Data}` inner tuple for `{ok, {IP, Port, Data}}`.
///
/// `Data` is a binary in `{mode, binary}` and a charlist in `{mode, list}`,
/// matching OTP's `gen_udp:recv` payload shape (the driver renders the datagram
/// per the socket's mode option).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_recv_tuple(
    from: Endpoint,
    ancillary: Vec<DatagramAncillary>,
    data: Vec<u8>,
    binary_mode: bool,
) -> Term {
    let (ip_tuple, port_term) = datagram_peer_terms(&from);
    let data_term = if binary_mode {
        Term::binary(data)
    } else {
        data.iter().rev().fold(Term::nil(), |tail, &b| {
            Term::cons(Term::from(b as i64), tail)
        })
    };
    if ancillary.is_empty() {
        Term::tuple(vec![ip_tuple, port_term, data_term])
    } else {
        let ancillary_term = ancillary.iter().rev().fold(Term::nil(), |tail, item| {
            let (name, value) = match item {
                DatagramAncillary::Ttl(value) => (atom_ttl(), *value),
                DatagramAncillary::Tos(value) => (atom_tos(), *value),
                DatagramAncillary::TClass(value) => (atom_tclass(), *value),
            };
            Term::cons(
                Term::tuple(vec![Term::atom(name), Term::from(value as i64)]),
                tail,
            )
        });
        Term::tuple(vec![ip_tuple, port_term, ancillary_term, data_term])
    }
}

// ---------------------------------------------------------------------------
// gen_udp:controlling_process/2
// ---------------------------------------------------------------------------

/// `gen_udp:controlling_process(Socket, NewOwner) -> ok | {error, Reason}`
///
/// Default-composition transfer of a UDP socket to `NewOwner`. OTP's
/// `udp_controlling_process/2` rejects a transfer by a non-owner with
/// `{error, not_owner}`, mirroring the TCP path.
///
/// OTP: `gen_udp:controlling_process/2` -> `inet:udp_controlling_process/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "controlling_process", arity = 2, cost = 5)]
pub fn bif_udp_controlling_process_2(socket_term: Term, pid_term: Term) -> Result<Term, Exception> {
    udp_controlling_process(socket_term, pid_term)
}

/// The default-composition `controlling_process/2` transfer for every
/// datagram-registry socket. `gen_sctp:controlling_process/2` reaches the same
/// body there because OTP routes both through `inet:udp_controlling_process/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn udp_controlling_process(
    socket_term: Term,
    pid_term: Term,
) -> Result<Term, Exception> {
    let (rref, new_owner) = match (socket_term.view(), pid_term.view()) {
        (ReprView::Resource(r), ReprView::Pid(p)) => ((*r).clone(), (*p).clone()),
        _ => return Err(badarg()),
    };

    let Some(res) = lookup_udp(&rref) else {
        return Ok(error_tuple(Term::atom(atom_einval())));
    };

    // Owner gate: only the current controlling process may transfer the
    // socket. Skipped when either the current owner or the caller pid is
    // unknown (see the TCP counterpart for the rationale).
    if let (Some(current_owner), Some(caller)) = (
        res.with_value(|us| us.owner()).unwrap_or(None),
        async_bif::owning_pid_attribution(),
    ) && current_owner != caller
    {
        return Ok(error_tuple(Term::atom(crate::atoms::atom_not_owner())));
    }

    let delivery_id = match res.with_value(|us| {
        us.set_owner(new_owner.clone());
        us.delivery_id()
    }) {
        Ok(id) => id,
        Err(_) => return Ok(error_tuple(Term::atom(atom_einval()))),
    };

    if let Some(id) = delivery_id {
        socket_delivery::set_owner(id, new_owner);
    }

    Ok(Term::atom(atom_ok()))
}

/// Does `msg` belong to the active-mode message stream of UDP `socket`?
///
/// This is the UDP counterpart to `tcp::is_sync_input_message`. It identifies
/// the mailbox terms `inet:udp_sync_input/2` forwards when
/// `gen_udp:controlling_process/2` transfers ownership. The default interpreter
/// drives the sweep with this predicate. The selected scheduler transaction
/// applies the same grammar through its paused source.
///
/// Forwarded shapes (OTP `inet:udp_sync_input/2`):
/// - `{udp, S, _IP, _Port, _Data}`
/// - `{udp_closed, S}`
/// - `{S, {data, _Data}}`
/// - `{inet_async, S, _Ref, _Status}`
/// - `{inet_reply, S, _Status}`
/// - `{sctp, S, _Address, _Port, _Payload}`
///
/// OTP: `inet:udp_sync_input/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn is_udp_sync_input_message(msg: &Term, socket: &Term) -> bool {
    let ReprView::Tuple(elems) = msg.view() else {
        return false;
    };
    match elems {
        // {udp, S, _IP, _Port, _Data}
        [tag, s, _, _, _] if crate::tcp::is_atom_named(tag, "udp") && s == socket => true,
        // {sctp, S, _Address, _Port, _Payload}
        [tag, s, _, _, _] if crate::tcp::is_atom_named(tag, "sctp") && s == socket => true,
        // {udp_closed, S}
        [tag, s] if crate::tcp::is_atom_named(tag, "udp_closed") && s == socket => true,
        // {S, {data, _Data}} -- the socket itself is the tag element.
        [s, payload] if s == socket && crate::tcp::is_data_tuple(payload) => true,
        // {inet_async, S, _Ref, _Status}
        [tag, s, _, _] if crate::tcp::is_atom_named(tag, "inet_async") && s == socket => true,
        // {inet_reply, S, _Status}
        [tag, s, _] if crate::tcp::is_atom_named(tag, "inet_reply") && s == socket => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// gen_udp:connect/3
// ---------------------------------------------------------------------------

/// `gen_udp:connect(Socket, Address, Port) -> ok | {error, Reason}`
///
/// Fix a default peer for the UDP socket. After a successful connect,
/// `gen_udp:send/2` may be used (it targets the connected peer), and the OS
/// filters inbound datagrams to that peer. `Address` accepts the full
/// `gen_tcp:connect/3` address space (IP literals + DNS hostnames); `Port`
/// accepts an integer or a service-name atom.
///
/// OTP: `lib/kernel/src/gen_udp.erl:connect/3` -> `inet_udp:connect/3`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "connect", arity = 3, cost = 15)]
pub fn bif_udp_connect_3(
    socket_term: Term,
    addr_term: Term,
    port_term: Term,
) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let dest_port = crate::tcp::resolve_port(&port_term)?;
    let host = crate::tcp::parse_connect_host(&addr_term)?;

    let res = match lookup_udp(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(udp_dead_handle(&rref)?)),
    };
    let inner = res
        .with_value(|us| us.clone_inner())
        .map_err(|_| badarg())?;

    trap_io(
        async move {
            let dests = match resolve_send_dest(host, dest_port).await {
                Ok(d) => d,
                Err(reason) => return UdpTrapReply::Error(reason),
            };
            if inner.is_closed() {
                return UdpTrapReply::Error(atom_closed());
            }
            udp_reconnect_resolved(&inner, dests).await
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        udp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_udp_trap_reply,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_connect_port(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<u16, SelectedUdpOpenParseFailure> {
    if let Some(port) = value.as_small() {
        return u16::try_from(port).map_err(|_| SelectedUdpOpenParseFailure::Badarg);
    }
    let name =
        selected_udp_projection(value.as_atom())?.ok_or(SelectedUdpOpenParseFailure::Badarg)?;
    crate::tcp::service_name_to_port(name.as_str()).ok_or(SelectedUdpOpenParseFailure::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_connect_host(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<crate::tcp::ConnectHost, SelectedUdpOpenParseFailure> {
    if let Some(arity) = selected_udp_projection(value.tuple_arity())? {
        if arity == 2 {
            let family = selected_udp_projection(
                selected_udp_projection(value.with_tuple_element(0, |part| part.as_atom()))?
                    .ok_or(SelectedUdpOpenParseFailure::Badarg)?,
            )?;
            if family.as_ref().is_some_and(|atom| atom.as_str() == "local") {
                let path =
                    selected_udp_projection(value.with_tuple_element(1, selected_udp_bytes))?
                        .ok_or(SelectedUdpOpenParseFailure::Badarg)??;
                return Ok(crate::tcp::ConnectHost::Unix(path));
            }
        }
        return selected_udp_ip(value).map(crate::tcp::ConnectHost::Ip);
    }
    let text = if let Some(atom) = selected_udp_projection(value.as_atom())? {
        match atom.as_str() {
            "any" => {
                return Ok(crate::tcp::ConnectHost::Ip(IpAddr::V4(
                    Ipv4Addr::UNSPECIFIED,
                )));
            }
            "loopback" => {
                return Ok(crate::tcp::ConnectHost::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
            }
            name => {
                let mut text = String::new();
                text.try_reserve(name.len())
                    .map_err(|_| SelectedUdpOpenParseFailure::SystemLimit)?;
                text.push_str(name);
                text
            }
        }
    } else {
        String::from_utf8(selected_udp_bytes(value)?)
            .map_err(|_| SelectedUdpOpenParseFailure::Badarg)?
    };
    Ok(match text.parse::<IpAddr>() {
        Ok(address) => crate::tcp::ConnectHost::Ip(address),
        Err(_) => crate::tcp::ConnectHost::Name(text),
    })
}

/// Selected UDP connect resolves only host data on the worker. The existing
/// reconnect transaction publishes one peer snapshot after the descriptor
/// operation commits, and the terminal is built under the caller's owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "connect", arity = 3, cost = 15)]
pub fn bif_udp_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let port = match args.with_term_ref(2, selected_udp_connect_port) {
        Ok(Ok(port)) => port,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let host = match args.with_term_ref(1, selected_udp_connect_host) {
        Ok(Ok(host)) => host,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_udp(&resource) else {
        return if crate::tcp::is_closed_handle_pub(&resource) {
            selected_udp_error_terminal(call, args, atom_closed())
        } else {
            selected_udp_close_raise(call, ExceptionSpec::Badarg)
        };
    };
    let inner = match socket.with_value(|socket| socket.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
    };
    let host = async move {
        let destinations = match resolve_send_dest(host, port).await {
            Ok(destinations) => destinations,
            Err(reason) => return UdpTrapReply::Error(reason),
        };
        if inner.is_closed() {
            return UdpTrapReply::Error(atom_closed());
        }
        udp_reconnect_resolved(&inner, destinations).await
    };
    match trap_io(
        host,
        || UdpTrapReply::Error(atom_closed()),
        selected_udp_reply_resume,
        || selected_udp_reply_resume(UdpTrapReply::Error(atom_closed())),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_udp_reply_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

/// Replace a datagram socket's kernel peer and publish its terminal snapshot.
///
/// Every await is followed by a close check before reconnect advances. The
/// final publication shares the synchronous reconnect-state mutex with close,
/// so close and commit have one unambiguous winner without holding that mutex
/// across any await.
async fn udp_reconnect_resolved(inner: &UdpInner, dests: Vec<Endpoint>) -> UdpTrapReply {
    // `UdpSocket::connect` only sets the default peer (no handshake); try each
    // resolved address (a v4-bound socket cannot connect a v6 peer). The
    // reconnect marker pauses the active reader and keeps synchronous observers
    // on the old publication. The write gate then serializes the descriptor
    // mutation against passive I/O and every send path.
    let _serial = inner.reconnect.serial.lock().await;
    if inner.is_closed() {
        return UdpTrapReply::Error(atom_closed());
    }
    let mut transition = inner.begin_reconnect();
    inner.wait_active_reader_quiescent().await;
    if inner.is_closed() {
        return UdpTrapReply::Error(atom_closed());
    }
    let io_guard = inner.reconnect.io_gate.write().await;
    if inner.is_closed() {
        return UdpTrapReply::Error(atom_closed());
    }
    let guard = inner.socket.lock().await;
    if inner.is_closed() {
        return UdpTrapReply::Error(atom_closed());
    }
    let Some(sock) = &*guard else {
        drop(guard);
        drop(io_guard);
        transition.rearm();
        return UdpTrapReply::Error(atom_closed());
    };
    #[cfg(target_os = "linux")]
    let was_connected = inner.connected_peer().is_some();
    // OTP applies this workaround only to Linux IP datagrams. Without it,
    // Linux retains the source address selected for the old route and can
    // reject an otherwise valid reconnect with EINVAL. Cleanup is best effort,
    // exactly as in `packet_inet_ctl(INET_REQ_CONNECT)`.
    #[cfg(target_os = "linux")]
    if was_connected && matches!(sock.as_ref(), DatagramSocket::Inet(_)) {
        if inner.is_closed() {
            return UdpTrapReply::Error(atom_closed());
        }
        let _ = crate::raw_sockopt::disconnect_datagram_peer(sock.as_ref());
    }
    let mut outcome = None;
    for dest in dests {
        if inner.is_closed() {
            return UdpTrapReply::Error(atom_closed());
        }
        let connected = sock.connect(&dest).await;
        if inner.is_closed() {
            return UdpTrapReply::Error(atom_closed());
        }
        match connected {
            Ok(()) => {
                outcome = Some(Ok(dest));
                break;
            }
            Err(error) => {
                // Save the connect errno before cleanup: the inet driver
                // returns this reason even if AF_UNSPEC disassociation changes
                // errno. A failed syscall leaves no old peer.
                if !matches!(sock.as_ref(), DatagramSocket::Sctp(_)) {
                    if inner.is_closed() {
                        return UdpTrapReply::Error(atom_closed());
                    }
                    let _ = crate::raw_sockopt::disconnect_datagram_peer(sock.as_ref());
                }
                outcome = Some(Err(error));
            }
        }
    }
    let outcome = outcome.expect("non-empty destination list has an outcome");
    let reply = match &outcome {
        Ok(_) => UdpTrapReply::Atom(atom_ok()),
        Err(error) => UdpTrapReply::Error(io_error_atom(error)),
    };
    if !transition.publish(outcome.ok()) {
        return UdpTrapReply::Error(atom_closed());
    }
    drop(guard);
    drop(io_guard);
    transition.rearm();
    reply
}

#[cfg(test)]
fn set_connected_peer(resource: &Resource<UdpSocketState>, peer: Option<Endpoint>) {
    let _ = resource.with_value(|socket| socket.replace_connected(peer));
}

// ---------------------------------------------------------------------------
// gen_udp:send/2 -- connected send
// ---------------------------------------------------------------------------

/// `gen_udp:send(Socket, Packet) -> ok | {error, Reason}`
///
/// Send a datagram on a connected UDP socket (see `connect/3`). Sending on a
/// socket that was never connected is `{error, einval}`, matching OTP's
/// addressless inet-driver send.
///
/// OTP: `lib/kernel/src/gen_udp.erl:send/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 2, cost = 15)]
pub fn bif_udp_send_2(socket_term: Term, data_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let data = crate::tcp::extract_iodata_pub(&data_term)?;

    let res = match lookup_udp(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(udp_dead_handle(&rref)?)),
    };
    let inner = res
        .with_value(|us| us.clone_inner())
        .map_err(|_| badarg())?;

    trap_io(
        async move {
            match udp_send_connected(&inner, data).await {
                Ok(()) => UdpTrapReply::Atom(atom_ok()),
                Err(e) => UdpTrapReply::Error(io_error_atom(&e)),
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        udp_trap_reply_to_term,
        #[cfg(feature = "term-heap-kernel-migration")]
        build_udp_trap_reply,
    )
}

/// Flatten full `iodata()` while the argument remains under its lexical root.
/// The selected walk uses an explicit owner stack, so nesting cannot consume
/// the native call stack. A binary is valid at the root or as an improper
/// list tail; integers are valid only as list heads.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_send_iodata(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Vec<u8>, SelectedUdpOpenParseFailure> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let walk = selected_udp_projection(value.walk_selected(|event| match event {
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
                            .map_err(|_| SelectedUdpOpenParseFailure::SystemLimit)
                            .map(|()| {
                                bytes.push(byte);
                                TermRefWalkControl::Skip
                            }),
                        None => Err(SelectedUdpOpenParseFailure::Badarg),
                    }
                }
                Ok(dreamvm_term::LexicalTermClass::Binary { .. }) => {
                    let copied = selected_udp_projection(value.with_binary_bytes(|source| {
                        bytes
                            .try_reserve(source.len())
                            .map_err(|_| SelectedUdpOpenParseFailure::SystemLimit)?;
                        bytes.extend_from_slice(source);
                        Ok::<(), SelectedUdpOpenParseFailure>(())
                    }));
                    copied.and_then(|copied| {
                        copied
                            .ok_or(SelectedUdpOpenParseFailure::Badarg)?
                            .map(|()| TermRefWalkControl::Skip)
                    })
                }
                Ok(_) => Err(SelectedUdpOpenParseFailure::Badarg),
                Err(rejection) => Err(match rejection {
                    dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                        SelectedUdpOpenParseFailure::SystemLimit
                    }
                    _ => SelectedUdpOpenParseFailure::Corrupt,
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
            Err(SelectedUdpOpenParseFailure::Badarg)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_reply_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: UdpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        UdpTrapReply::Atom(atom) => match call.return_atom(args, atom) {
            Ok(outcome) => outcome,
            Err(failure) => selected_udp_close_raise(call, selected_udp_install_exception(failure)),
        },
        UdpTrapReply::Error(reason) => selected_udp_error_terminal(call, args, reason),
        UdpTrapReply::Ip(_) => selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
}

/// Selected connected send retains the concrete socket owner and copies the
/// iodata before yielding. The worker carries only bytes and a host socket;
/// its reply is built after the destination process resumes.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 2, cost = 15)]
pub fn bif_udp_send_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(1, selected_udp_send_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_udp(&resource) else {
        return if crate::tcp::is_closed_handle_pub(&resource) {
            selected_udp_error_terminal(call, args, atom_closed())
        } else {
            selected_udp_close_raise(call, ExceptionSpec::Badarg)
        };
    };
    let inner = match socket.with_value(|socket| socket.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
    };
    let host = async move {
        match udp_send_connected(&inner, data).await {
            Ok(()) => UdpTrapReply::Atom(atom_ok()),
            Err(error) => UdpTrapReply::Error(io_error_atom(&error)),
        }
    };
    match trap_io(
        host,
        || UdpTrapReply::Error(atom_closed()),
        selected_udp_reply_resume,
        || selected_udp_reply_resume(UdpTrapReply::Error(atom_closed())),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_udp_reply_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

/// Send through the kernel's current datagram association.
///
/// Taking the socket guard before reading the logical peer makes a successful
/// reconnect and its peer replacement indivisible with respect to send/2. A
/// failed reconnect clears the peer before releasing the same guard.
async fn udp_send_connected(inner: &UdpInner, data: Vec<u8>) -> Result<(), std::io::Error> {
    let _io_guard = inner.lock_descriptor_io().await;
    let guard = inner.socket.lock().await;
    let Some(sock) = &*guard else {
        return Err(socket_closed_error());
    };
    if inner.connected_peer().is_none() {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    let sent = match sock.as_ref() {
        DatagramSocket::Inet(socket) => socket.send(&data).await?,
        DatagramSocket::Unix(socket) => socket.send(&data).await?,
        DatagramSocket::Sctp(_) => {
            return Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP));
        }
    };
    inner.stats.record_send(sent);
    Ok(())
}

// ---------------------------------------------------------------------------
// gen_udp:send/5 -- (Socket, Host, Port, AncData, Data)
// ---------------------------------------------------------------------------

/// `gen_udp:send(Socket, Host, Port, AncData, Data) -> ok | {error, Reason}`
///
/// Send a datagram to `Host:Port` with ancillary data. OTP equates
/// `send(S, Host, Port, [], Packet)` with `send/4`. On Linux and Android, `AncData` accepts `{tos, Byte}`, `{ttl, Byte}`, and
/// `{tclass, Byte}`. The applicable IPv4 or IPv6 values are passed to
/// `sendmsg(2)` for this datagram without changing the socket defaults. Other
/// targets reject non-empty ancillary data with `{error, einval}`. A non-list
/// `AncData` is a `badarg` (OTP's `is_list(AncData)` guard fails the clause);
/// malformed items return `{error, einval}` from the inet-driver boundary.
///
/// OTP: `gen_udp:send/4,5`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 5, cost = 15)]
pub fn bif_udp_send_5(
    socket_term: Term,
    host_term: Term,
    port_term: Term,
    anc_term: Term,
    data_term: Term,
) -> Result<NativeOutcome, Exception> {
    let Some(ancillary) = parse_send_ancillary(&anc_term)? else {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    };

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let dest_port = crate::tcp::resolve_port(&port_term)?;
    let host = crate::tcp::parse_connect_host(&host_term)?;
    let data = crate::tcp::extract_iodata_pub(&data_term)?;

    let res = match lookup_udp(&rref) {
        Some(res) => res,
        None => return Ok(NativeOutcome::Return(udp_dead_handle(&rref)?)),
    };
    let inner = res
        .with_value(|us| us.clone_inner())
        .map_err(|_| badarg())?;

    if ancillary.count == 0 {
        trap_io(
            async move { udp_send_resolved(&inner, host, dest_port, data).await },
            #[cfg(feature = "term-heap-kernel-migration")]
            udp_trap_reply_to_term,
            #[cfg(feature = "term-heap-kernel-migration")]
            build_udp_trap_reply,
        )
    } else {
        trap_io(
            async move { udp_send_resolved_ancillary(&inner, host, dest_port, data, ancillary).await },
            #[cfg(feature = "term-heap-kernel-migration")]
            udp_trap_reply_to_term,
            #[cfg(feature = "term-heap-kernel-migration")]
            build_udp_trap_reply,
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_ancillary_item(
    item: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<(erly_symbols::Atom, u8)>, SelectedUdpOpenParseFailure> {
    if selected_udp_projection(item.tuple_arity())? != Some(2) {
        return Ok(None);
    }
    let name = selected_udp_projection(
        selected_udp_projection(item.with_tuple_element(0, |value| value.as_atom()))?
            .ok_or(SelectedUdpOpenParseFailure::Corrupt)?,
    )?;
    let Some(name) = name else {
        return Ok(None);
    };
    let value = selected_udp_projection(item.with_tuple_element(1, |value| value.as_small()))?
        .ok_or(SelectedUdpOpenParseFailure::Corrupt)?;
    Ok(value
        .and_then(|value| u8::try_from(value).ok())
        .map(|value| (name, value)))
}

/// The public OTP clause requires a proper list. A well-shaped list with
/// unsupported entries is the inet driver's `{error, einval}`; an improper
/// spine is `badarg` even when an earlier item exceeded the driver's limit.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_udp_send_ancillary(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<SendAncillary>, SelectedUdpOpenParseFailure> {
    let mut ancillary = SendAncillary::default();
    let mut invalid = false;
    let mut failure = None;
    let end = selected_udp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            dreamvm_bif_traits::TermRefListItem::ImproperTail(_) => {
                failure = Some(SelectedUdpOpenParseFailure::Badarg);
                return false;
            }
            dreamvm_bif_traits::TermRefListItem::Element(item) => {
                ancillary.count = ancillary.count.saturating_add(1);
                if ancillary.count > 2 {
                    invalid = true;
                    return true;
                }
                match selected_udp_ancillary_item(item) {
                    Ok(Some((name, value))) => match name.as_str() {
                        "tos" if ancillary.tos.is_none() => ancillary.tos = Some(value),
                        "ttl" if ancillary.ttl.is_none() => ancillary.ttl = Some(value),
                        "tclass" if ancillary.tclass.is_none() => ancillary.tclass = Some(value),
                        "tos" | "ttl" | "tclass" => {}
                        _ => invalid = true,
                    },
                    Ok(None) => invalid = true,
                    Err(error) => {
                        failure = Some(error);
                        return false;
                    }
                }
            }
        }
        true
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match end {
        dreamvm_bif_traits::TermRefListVisit::Proper { .. } => Ok((!invalid).then_some(ancillary)),
        dreamvm_bif_traits::TermRefListVisit::Improper { .. }
        | dreamvm_bif_traits::TermRefListVisit::Stopped { .. }
        | dreamvm_bif_traits::TermRefListVisit::Limit { .. }
        | dreamvm_bif_traits::TermRefListVisit::Cycle { .. } => {
            Err(SelectedUdpOpenParseFailure::Badarg)
        }
    }
}

/// Selected ancillary send keeps address, iodata, and control parsing under
/// lexical roots. The worker receives only host values; the resumed caller
/// builds its `ok` or `{error, Reason}` terminal.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 5, cost = 15)]
pub fn bif_udp_send_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let ancillary = match args.with_term_ref(3, selected_udp_send_ancillary) {
        Ok(Ok(Some(ancillary))) => ancillary,
        Ok(Ok(None)) => return selected_udp_error_terminal(call, args, atom_einval()),
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let port = match args.with_term_ref(2, selected_udp_connect_port) {
        Ok(Ok(port)) => port,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let host = match args.with_term_ref(1, selected_udp_connect_host) {
        Ok(Ok(host)) => host,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let data = match args.with_term_ref(4, selected_udp_send_iodata) {
        Ok(Ok(data)) => data,
        Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_udp(&resource) else {
        return if crate::tcp::is_closed_handle_pub(&resource) {
            selected_udp_error_terminal(call, args, atom_closed())
        } else {
            selected_udp_close_raise(call, ExceptionSpec::Badarg)
        };
    };
    let inner = match socket.with_value(|socket| socket.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => return selected_udp_close_raise(call, ExceptionSpec::Badarg),
    };
    let host = async move {
        if ancillary.count == 0 {
            udp_send_resolved(&inner, host, port, data).await
        } else {
            udp_send_resolved_ancillary(&inner, host, port, data, ancillary).await
        }
    };
    match trap_io(
        host,
        || UdpTrapReply::Error(atom_closed()),
        selected_udp_reply_resume,
        || selected_udp_reply_resume(UdpTrapReply::Error(atom_closed())),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_udp_reply_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

/// Decode the public ancillary-data list. `None` is an inet-driver `einval`;
/// an improper or non-list outer term is the public function-clause `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_send_ancillary(term: &Term) -> Result<Option<SendAncillary>, Exception> {
    let mut result = SendAncillary::default();
    let mut too_many = false;
    let mut current = term;
    loop {
        match current.view() {
            ReprView::Nil => return Ok((!too_many).then_some(result)),
            ReprView::Cons(head, tail) => {
                result.count += 1;
                if result.count > 2 {
                    // Finish walking the spine so an improper list still
                    // fails the public `is_list/1` guard with `badarg`.
                    too_many = true;
                    current = tail;
                    continue;
                }
                let ReprView::Tuple(elements) = head.view() else {
                    return Ok(None);
                };
                if elements.len() != 2 {
                    return Ok(None);
                }
                let (ReprView::Atom(name), ReprView::Int(value)) =
                    (elements[0].view(), elements[1].view())
                else {
                    return Ok(None);
                };
                let Ok(value) = u8::try_from(value) else {
                    return Ok(None);
                };
                match name.atom().as_str() {
                    "tos" => {
                        if result.tos.is_none() {
                            result.tos = Some(value);
                        }
                    }
                    "ttl" => {
                        if result.ttl.is_none() {
                            result.ttl = Some(value);
                        }
                    }
                    "tclass" => {
                        if result.tclass.is_none() {
                            result.tclass = Some(value);
                        }
                    }
                    _ => return Ok(None),
                }
                current = tail;
            }
            _ => return Err(badarg()),
        }
    }
}

// ---------------------------------------------------------------------------
// inet:setopts/2 -- UDP socket multicast + active-mode extensions
// ---------------------------------------------------------------------------

/// Attempt to apply multicast and active-mode options to a UDP socket.
///
/// Called from `bif_setopts_2` in `tcp.rs` when the socket term resolves to
/// a UDP resource rather than a TCP resource. Returns `Ok(())` if the socket
/// was UDP and all options were applied. Returns `Err(None)` if the socket is
/// not UDP (caller should continue with TCP path). Returns `Err(Some(term))` if
/// an option application failed.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn try_udp_setopts(socket_term: &Term, opts: &Term) -> Result<Option<Term>, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Ok(None), // not a resource at all
    };

    let Some(res) = lookup_udp(&rref) else {
        return Ok(None); // not a UDP socket
    };

    let inner = res
        .with_value(|us| us.clone_inner())
        .map_err(|_| badarg())?;

    let is_sctp = crate::sctp::is_live_sctp_socket(&rref);
    let mut active_sets: Vec<crate::tcp::ParsedActiveOpt> = Vec::new();
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                // Mirror the inet-driver soft options into the UDP store and
                // reject genuinely-unknown option names, sharing the exact same
                // parse + accept/reject machinery as the TCP path so the two
                // socket kinds agree on the OTP `type_opt` boundary. The kernel
                // SO_* + multicast writes happen in `apply_udp_setopts_opt`.
                // Apply live descriptor options before updating the mirrored
                // state. In particular, a rejected SO_PRIORITY must leave the
                // prior named value intact, matching OTP.
                // An `sctp_*` name on an SCTP descriptor is written straight
                // to `IPPROTO_SCTP`; the shared parser below would otherwise
                // accept-and-ignore it, which is exactly the silent wrong
                // answer this family must not produce.
                if is_sctp
                    && crate::sctp::is_sctp_option_name(cell_h)
                    && let Some(outcome) = crate::sctp::with_sctp_socket(&rref, |socket| {
                        crate::sctp_opts::apply_setopt(socket, cell_h)
                    })
                {
                    match outcome {
                        crate::sctp_opts::SetOutcome::Applied => {
                            current = cell_t;
                            continue;
                        }
                        crate::sctp_opts::SetOutcome::Unsupported
                        | crate::sctp_opts::SetOutcome::Invalid
                        | crate::sctp_opts::SetOutcome::Failed(_) => {
                            return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                        }
                    }
                }
                if let Some(err_term) = apply_udp_setopts_opt(cell_h, &inner)? {
                    return Ok(Some(err_term));
                }

                match crate::tcp::parse_setopts_entry(cell_h)? {
                    crate::tcp::SetoptsEntry::Reject => {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    }
                    crate::tcp::SetoptsEntry::BadActive => {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    }
                    crate::tcp::SetoptsEntry::Active(active) => active_sets.push(active),
                    crate::tcp::SetoptsEntry::Soft(set) => {
                        res.with_value(|us| {
                            us.update_soft_opts(|so| crate::tcp::apply_soft_opt(so, &set))
                        })
                        .map_err(|_| badarg())?;
                    }
                    // A datagram descriptor has no read half, so there is no
                    // live `SocketInner::exit_on_close` for it; OTP still
                    // stores and answers the flag, so it lands in the soft
                    // store the datagram `getopts` reads.
                    crate::tcp::SetoptsEntry::ExitOnClose(value) => {
                        res.with_value(|us| us.update_soft_opts(|so| so.exit_on_close = value))
                            .map_err(|_| badarg())?;
                    }
                    // `{raw, Protocol, OptNum, ValBin}` -- pass-through to
                    // setsockopt(2) on the UDP socket fd.
                    crate::tcp::SetoptsEntry::RawSocket {
                        level,
                        optname,
                        val,
                    } if crate::raw_sockopt::raw_setsockopt(
                        &*inner.sock_handle,
                        level,
                        optname,
                        &val,
                    )
                    .is_err() =>
                    {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    }
                    _ => {}
                }
                // `{mode, binary | list}` (and the bare `binary` / `list`
                // aliases) switch the payload shape. Applied live via the
                // shared atomic, so the active-mode reader honours it on the
                // next datagram.
                if let Some(binary) = parse_mode_entry_opt(cell_h) {
                    res.with_value(|us| us.set_binary_mode(binary))
                        .map_err(|_| badarg())?;
                }
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }

    let owner = res.with_value(|us| us.owner()).map_err(|_| badarg())?;
    let delivery_id = res
        .with_value(|us| us.delivery_id())
        .map_err(|_| badarg())?;
    let mut active_mode = delivery_id
        .and_then(socket_delivery::active_mode)
        .unwrap_or(ActiveMode::Passive);

    // Match inet_drv's encoded-buffer order: entries are applied from the end
    // of the Erlang list toward the front, and each numeric value is a delta.
    for update in active_sets.into_iter().rev() {
        let (next_mode, notify_passive) =
            match crate::tcp::transition_active_mode(active_mode, update) {
                Ok(next) => next,
                Err(()) => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
            };

        // An SCTP descriptor arms its own reader and its own message family;
        // everything else about the transition is shared.
        let kind = if is_sctp {
            SocketKind::Sctp
        } else {
            SocketKind::Udp
        };
        if let Some(pid) = owner.clone() {
            if next_mode.is_active() {
                if is_sctp {
                    crate::sctp::arm_active_mode(
                        socket_term,
                        next_mode,
                        pid.clone(),
                        &tokio_handle()?,
                    )?;
                } else {
                    apply_udp_active_mode_inner(socket_term, next_mode, pid.clone())?;
                }
            } else {
                if let Some(id) = res
                    .with_value(|us| us.delivery_id())
                    .map_err(|_| badarg())?
                {
                    socket_delivery::arm(id, next_mode, pid.clone(), None);
                }
                // Park the datagram reader. Without this it keeps draining the
                // descriptor, and every datagram it takes is one the following
                // `gen_udp:recv/2,3` never sees. SCTP runs its own reader and
                // does not consult this budget.
                if !is_sctp {
                    inner.arm_budget(next_mode);
                }
            }
            if notify_passive && let ReprView::Resource(socket) = socket_term.view() {
                socket_delivery::notify_passive(pid, socket.clone(), kind);
            }
        }
        active_mode = next_mode;
    }

    Ok(Some(Term::atom(atom_ok())))
}

/// Apply one already validated, detached classic inet option to this UDP
/// resource. The caller owns the reversed OTP option walk and stops on the
/// first reported driver error. This method never reads a process-local term.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedUdpMembership {
    V4 {
        group: Ipv4Addr,
        interface: Ipv4Addr,
        index: u32,
    },
    V6 {
        group: Ipv6Addr,
        index: u32,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedUdpSetOpt {
    MulticastTtl(u32),
    MulticastLoop(bool),
    MulticastIf(u32),
    Membership {
        join: bool,
        membership: SelectedUdpMembership,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn apply_selected_udp_setopt(
    resource: &dreamvm_term::ResourceRef,
    option: &crate::tcp::SelectedInetSetOpt,
) -> Result<(), erly_symbols::Atom> {
    let socket = lookup_udp(resource).ok_or(atom_einval())?;
    let inner = socket
        .with_value(|state| state.clone_inner())
        .map_err(|_| atom_einval())?;
    match option {
        crate::tcp::SelectedInetSetOpt::Udp(option) => {
            let sock = inner.sock_handle.as_inet().ok_or(atom_einval())?;
            match option {
                SelectedUdpSetOpt::MulticastTtl(ttl) => {
                    // inet_drv leaves propagation disabled for multicast
                    // writes, so a kernel rejection does not change `ok`.
                    let _ = sock.set_multicast_ttl_v4(*ttl);
                }
                SelectedUdpSetOpt::MulticastLoop(on) => {
                    let _ = sock.set_multicast_loop_v4(*on);
                }
                SelectedUdpSetOpt::MulticastIf(encoded) => {
                    let sock_ref = socket2::SockRef::from(sock);
                    if sock.local_addr().is_ok_and(|address| address.is_ipv6()) {
                        let _ = sock_ref.set_multicast_if_v6(encoded.to_be());
                    } else {
                        let address = Ipv4Addr::from(encoded.to_be_bytes());
                        let _ = sock_ref.set_multicast_if_v4(&address);
                    }
                }
                SelectedUdpSetOpt::Membership { join, membership } => {
                    let is_v6 = sock.local_addr().is_ok_and(|address| address.is_ipv6());
                    match membership {
                        SelectedUdpMembership::V4 {
                            group,
                            interface,
                            index,
                        } if !is_v6 => {
                            // On Linux, OTP passes `ip_mreqn`, including the
                            // index. All host errors remain nonpropagating.
                            #[cfg(any(target_os = "linux", target_os = "android"))]
                            {
                                let mut request = [0u8; 12];
                                request[..4].copy_from_slice(&group.octets());
                                request[4..8].copy_from_slice(&interface.octets());
                                request[8..].copy_from_slice(&(*index as i32).to_ne_bytes());
                                let option = if *join {
                                    libc::IP_ADD_MEMBERSHIP
                                } else {
                                    libc::IP_DROP_MEMBERSHIP
                                };
                                let _ = crate::raw_sockopt::raw_setsockopt(
                                    sock,
                                    libc::IPPROTO_IP,
                                    option,
                                    &request,
                                );
                            }
                            #[cfg(not(any(target_os = "linux", target_os = "android")))]
                            {
                                if *index != 0 {
                                    return Err(atom_einval());
                                }
                                let _ = if *join {
                                    sock.join_multicast_v4(*group, *interface)
                                } else {
                                    sock.leave_multicast_v4(*group, *interface)
                                };
                            }
                        }
                        SelectedUdpMembership::V6 { group, index } if is_v6 => {
                            let _ = if *join {
                                sock.join_multicast_v6(group, *index)
                            } else {
                                sock.leave_multicast_v6(group, *index)
                            };
                        }
                        _ => return Err(atom_einval()),
                    }
                }
            }
        }
        crate::tcp::SelectedInetSetOpt::Sctp(option) => {
            return crate::sctp::with_sctp_socket(resource, |descriptor| {
                crate::sctp_opts::apply_selected_open_option(descriptor, option)
            })
            .ok_or(atom_einval())?
            .map_err(|_| atom_einval());
        }
        crate::tcp::SelectedInetSetOpt::Kernel(kernel, soft) => {
            let applied = kernel.apply(&*inner.sock_handle);
            if applied.is_err() && kernel.propagates_setopt_error() {
                return Err(atom_einval());
            }
            if applied.is_ok() {
                match kernel {
                    crate::tcp::ConnectKernelOpt::RecvTos(enabled) => {
                        inner.set_receive_control(RECV_CONTROL_TOS, *enabled);
                    }
                    crate::tcp::ConnectKernelOpt::RecvTclass(enabled) => {
                        inner.set_receive_control(RECV_CONTROL_TCLASS, *enabled);
                    }
                    crate::tcp::ConnectKernelOpt::RecvTtl(enabled) => {
                        inner.set_receive_control(RECV_CONTROL_TTL, *enabled);
                    }
                    _ => {}
                }
            }
            if let Some(soft) = soft {
                socket
                    .with_value(|state| {
                        state.update_soft_opts(|opts| crate::tcp::apply_soft_opt(opts, soft))
                    })
                    .map_err(|_| atom_einval())?;
            }
        }
        crate::tcp::SelectedInetSetOpt::Action(action) => match action {
            crate::tcp::SetoptsEntry::Soft(soft) => {
                socket
                    .with_value(|state| {
                        state.update_soft_opts(|opts| crate::tcp::apply_soft_opt(opts, soft))
                    })
                    .map_err(|_| atom_einval())?;
            }
            crate::tcp::SetoptsEntry::SendTimeout(timeout) => {
                socket
                    .with_value(|state| {
                        state.update_soft_opts(|opts| opts.send_timeout_ms = *timeout)
                    })
                    .map_err(|_| atom_einval())?;
            }
            crate::tcp::SetoptsEntry::SendTimeoutClose(close) => {
                socket
                    .with_value(|state| {
                        state.update_soft_opts(|opts| opts.send_timeout_close = *close)
                    })
                    .map_err(|_| atom_einval())?;
            }
            crate::tcp::SetoptsEntry::ExitOnClose(exit) => {
                socket
                    .with_value(|state| state.update_soft_opts(|opts| opts.exit_on_close = *exit))
                    .map_err(|_| atom_einval())?;
            }
            crate::tcp::SetoptsEntry::Active(update) => {
                // The SCTP reader owns a different publication protocol. Its
                // typed active transition is the remaining selected seam.
                if crate::sctp::is_live_sctp_socket(resource) {
                    return Err(atom_einval());
                }
                let (owner, delivery) = socket
                    .with_value(|state| (state.owner(), state.delivery_id()))
                    .map_err(|_| atom_einval())?;
                let current = delivery
                    .and_then(socket_delivery::active_mode)
                    .unwrap_or(ActiveMode::Passive);
                let (mode, notify_passive) = crate::tcp::transition_active_mode(current, *update)
                    .map_err(|_| atom_einval())?;
                if let Some(owner) = owner {
                    if let Some(delivery) = delivery {
                        if !socket_delivery::arm(delivery, mode, owner.clone(), None) {
                            return Err(atom_einval());
                        }
                        inner.arm_budget(mode);
                    } else if mode.is_active() {
                        let handle =
                            tokio::runtime::Handle::try_current().map_err(|_| atom_no_runtime())?;
                        let delivery = socket_delivery::register(
                            owner.clone(),
                            resource.clone(),
                            SocketKind::Udp,
                        )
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
                        spawn_udp_reader(inner, tx, socket_delivery::waker(), &handle);
                    }
                    if notify_passive {
                        socket_delivery::notify_passive(owner, resource.clone(), SocketKind::Udp);
                    }
                }
            }
            crate::tcp::SetoptsEntry::Other => {}
            _ => return Err(atom_einval()),
        },
    }
    Ok(())
}

/// Parse a `{mode, binary | list}` tuple or a bare `binary` / `list` atom from
/// a setopts entry, returning `Some(true)` for binary, `Some(false)` for list,
/// `None` for any other option. Used by `try_udp_setopts` to switch the live
/// payload mode.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_mode_entry_opt(opt: &Term) -> Option<bool> {
    match opt.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "binary" => Some(true),
            "list" => Some(false),
            _ => None,
        },
        ReprView::Tuple(elems) if elems.len() == 2 => {
            if let (ReprView::Atom(key), ReprView::Atom(val)) = (elems[0].view(), elems[1].view())
                && key.atom().as_str() == "mode"
            {
                return match val.atom().as_str() {
                    "binary" => Some(true),
                    "list" => Some(false),
                    _ => None,
                };
            }
            None
        }
        _ => None,
    }
}

/// Run a synchronous `setsockopt` against the UDP socket's fd through the
/// lock-free [`UdpInner::sock_handle`], so a concurrent receive never causes a
/// live option write to be skipped.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn udp_apply_kernel(inner: &UdpInner, f: impl FnOnce(&DatagramSocket)) {
    f(&inner.sock_handle);
}

/// Apply a single setopts option to the UDP socket inner state.
/// Returns `Some(error_term)` if the option application failed.
/// Returns `None` if the option was handled or ignored.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_udp_setopts_opt(opt: &Term, inner: &UdpInner) -> Result<Option<Term>, Exception> {
    // These are all synchronous `setsockopt`-backed writes (multicast
    // membership/ttl/loop, priority, recvtos/recvttl/recvtclass). Tokio's
    // `UdpSocket` exposes them as sync methods that call `setsockopt` directly,
    // no await needed, so they run against the lock-free `inner.sock_handle`.
    //
    // They deliberately do NOT touch `inner.socket` (the async I/O mutex). OTP's
    // inet driver applies these options straight to the port's fd
    // (`inet_drv.c:inet_set_opts`); a receive in progress never blocks a
    // `setopts` control op, and `setsockopt` reports `EINVAL` only when the
    // kernel rejects the value. Gating the write behind the async mutex's
    // `try_lock` used to surface a spurious `{error, einval}` whenever the
    // active-mode reader's start-up clone or a concurrent passive receive held
    // the lock under scheduler load -- a BEAM divergence, since the value was
    // valid. The lock-free handle preserves OTP's "kernel decides" semantics.

    match opt.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let key_str = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Ok(None),
            };
            match key_str.as_str() {
                "add_membership" | "drop_membership" => {
                    let membership = match parse_membership(&elems[1]) {
                        Ok(membership) => membership,
                        Err(_) => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
                    };
                    // Multicast membership is an `IPPROTO_IP`/`IPPROTO_IPV6`
                    // concept: `inet_drv.c:inet_set_opts` returns -1 (einval)
                    // when the descriptor family is neither, which is what a
                    // Unix-domain socket is.
                    let Some(sock) = inner.sock_handle.as_inet() else {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    };
                    let socket_is_v6 = sock.local_addr().is_ok_and(|addr| addr.is_ipv6());
                    match membership {
                        UdpMembership::V4 { group, interface } if !socket_is_v6 => {
                            let result = if key_str == "add_membership" {
                                sock.join_multicast_v4(group, interface)
                            } else {
                                sock.leave_multicast_v4(group, interface)
                            };
                            if let Err(error) = result {
                                return Ok(Some(error_tuple(io_error_term(&error))));
                            }
                        }
                        UdpMembership::V6 { group, interface } if socket_is_v6 => {
                            #[cfg(not(target_os = "nto"))]
                            let result = if key_str == "add_membership" {
                                sock.join_multicast_v6(&group, interface)
                            } else {
                                sock.leave_multicast_v6(&group, interface)
                            };
                            // `inet_drv` does not propagate host errors for
                            // membership writes. A value with the right
                            // public shape therefore returns `ok` even when
                            // the kernel declines it.
                            #[cfg(not(target_os = "nto"))]
                            let _ = result;
                            #[cfg(target_os = "nto")]
                            return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                        }
                        _ => {
                            return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                        }
                    }
                    Ok(None)
                }
                // `{multicast_ttl, N}` / `{multicast_loop, Bool}` reach
                // `IP_MULTICAST_TTL` / `IP_MULTICAST_LOOP`. `inet_drv.c`'s
                // `inet_set_opts` leaves `propagate` at 0 for both, so a kernel
                // rejection is swallowed and the call still answers `ok` -- as
                // it does on a Unix-domain socket, where the write is
                // `ENOPROTOOPT`.
                "multicast_ttl" => {
                    let ttl = match elems[1].view() {
                        ReprView::Int(n) if (0..=255).contains(&n) => n as u32,
                        _ => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
                    };
                    if let Some(sock) = inner.sock_handle.as_inet() {
                        let _ = sock.set_multicast_ttl_v4(ttl);
                    }
                    Ok(None)
                }
                "multicast_loop" => {
                    let on = match elems[1].view() {
                        ReprView::Atom(a) => match a.atom().as_str() {
                            "true" => true,
                            "false" => false,
                            _ => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
                        },
                        _ => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
                    };
                    if let Some(sock) = inner.sock_handle.as_inet() {
                        let _ = sock.set_multicast_loop_v4(on);
                    }
                    Ok(None)
                }
                // `{recbuf, N}` / `{sndbuf, N}` -> SO_RCVBUF / SO_SNDBUF, applied
                // live to the UDP fd. `recbuf` also bumps the soft `buffer` when
                // `buffer` was not set explicitly (inet_drv.c:7325).
                "recbuf" => {
                    if let ReprView::Int(n) = elems[1].view()
                        && n > 0
                    {
                        udp_apply_kernel(inner, |fd| {
                            crate::resource::socket_set_recbuf(fd, n as usize)
                        });
                    }
                    Ok(None)
                }
                "sndbuf" => {
                    if let ReprView::Int(n) = elems[1].view()
                        && n > 0
                    {
                        udp_apply_kernel(inner, |fd| {
                            crate::resource::socket_set_sndbuf(fd, n as usize)
                        });
                    }
                    Ok(None)
                }
                // `{ttl, N}` -> IP_TTL, applied live to the UDP fd. `inet_drv.c`
                // sets `propagate = 1` for `INET_OPT_TTL`, so a rejection is
                // reported -- the Unix-domain case.
                "ttl" => {
                    if let ReprView::Int(n) = elems[1].view()
                        && n >= 0
                    {
                        let Some(sock) = inner.sock_handle.as_inet() else {
                            return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                        };
                        crate::resource::socket_set_ttl(sock, n as u32);
                    }
                    Ok(None)
                }
                // `{tos, N}` -> IP_TOS, applied live to the UDP fd. Unlike the
                // multicast options, `inet_drv.c` sets `propagate = 1` for
                // `INET_OPT_TOS`, so a kernel rejection IS reported -- which is
                // how a Unix-domain socket answers `{error, einval}` here.
                "tos" => {
                    if let ReprView::Int(n) = elems[1].view()
                        && n >= 0
                    {
                        let Some(sock) = inner.sock_handle.as_inet() else {
                            return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                        };
                        crate::resource::socket_set_tos(sock, n as u32);
                    }
                    Ok(None)
                }
                "priority" => {
                    let priority = match elems[1].view() {
                        ReprView::Int(n) => match i32::try_from(n) {
                            Ok(priority) => priority,
                            Err(_) => {
                                return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                            }
                        },
                        _ => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
                    };
                    if crate::resource::socket_set_priority(&*inner.sock_handle, priority).is_err()
                    {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    }
                    Ok(None)
                }
                // `{broadcast, Bool}` / `{dontroute, Bool}` -> the matching
                // `SOL_SOCKET` flag on the live fd. Both are socket-level, so
                // they apply to a Unix-domain descriptor as readily as an IP
                // one, and `inet_drv.c` leaves `propagate` at 0 for them, so a
                // host rejection is swallowed. The UDP path was missing these
                // entirely: `setopts({broadcast, true})` answered `ok` while
                // `getopts([broadcast])`, which reads the live fd, still
                // reported `false`.
                "broadcast" => {
                    if let ReprView::Atom(v) = elems[1].view() {
                        let on = v.atom().as_str() == "true";
                        udp_apply_kernel(inner, |fd| crate::resource::socket_set_broadcast(fd, on));
                    }
                    Ok(None)
                }
                "dontroute" => {
                    if let ReprView::Atom(v) = elems[1].view() {
                        let on = v.atom().as_str() == "true";
                        udp_apply_kernel(inner, |fd| crate::resource::socket_set_dontroute(fd, on));
                    }
                    Ok(None)
                }
                // The remaining `SOL_SOCKET` flags. `getopts` reads all three
                // back off the live fd, so accepting the set without the write
                // -- which the UDP path did -- reported the old value on the
                // next read. They are socket-level, so the kernel takes them on
                // a datagram descriptor exactly as on a stream one.
                "reuseaddr" => {
                    if let ReprView::Atom(v) = elems[1].view() {
                        let on = v.atom().as_str() == "true";
                        udp_apply_kernel(inner, |fd| crate::resource::socket_set_reuseaddr(fd, on));
                    }
                    Ok(None)
                }
                "keepalive" => {
                    if let ReprView::Atom(v) = elems[1].view() {
                        let on = v.atom().as_str() == "true";
                        udp_apply_kernel(inner, |fd| crate::resource::socket_set_keepalive(fd, on));
                    }
                    Ok(None)
                }
                "linger" => {
                    if let ReprView::Tuple(l) = elems[1].view()
                        && l.len() == 2
                        && let ReprView::Atom(onoff) = l[0].view()
                        && let ReprView::Int(seconds) = l[1].view()
                        && seconds >= 0
                    {
                        let on = onoff.atom().as_str() == "true";
                        udp_apply_kernel(inner, |fd| {
                            crate::resource::socket_set_linger(fd, on, seconds as u32)
                        });
                    }
                    Ok(None)
                }
                // `{reuseport, Bool}` -> SO_REUSEPORT on the live UDP fd. On an
                // already-bound socket this only stores the flag (getsockopt
                // round-trips it); the before-bind write that enables port
                // sharing happens in the open path. OTP: prim_inet.erl:1712.
                "reuseport" => {
                    if let ReprView::Atom(v) = elems[1].view() {
                        let on = v.atom().as_str() == "true";
                        udp_apply_kernel(inner, |fd| {
                            crate::resource::socket_set_reuse_port(fd, on)
                        });
                    }
                    Ok(None)
                }
                "recvtos" | "recvttl" | "recvtclass" => {
                    let enabled = match parse_bool(&elems[1]) {
                        Ok(enabled) => enabled,
                        Err(_) => return Ok(Some(error_tuple(Term::atom(atom_einval())))),
                    };
                    // The `IP_RECVTOS` / `IP_RECVTTL` / `IPV6_RECVTCLASS`
                    // writes are IP-level; a Unix-domain descriptor answers
                    // `ENOPROTOOPT`, which `inet_set_opts` propagates.
                    let Some(socket) = inner.sock_handle.as_inet() else {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    };
                    let (bit, result) = match key_str.as_str() {
                        "recvtos" => (
                            RECV_CONTROL_TOS,
                            apply_udp_receive_options(socket, Some(enabled), None, None),
                        ),
                        "recvttl" => (
                            RECV_CONTROL_TTL,
                            apply_udp_receive_options(socket, None, Some(enabled), None),
                        ),
                        "recvtclass" => (
                            RECV_CONTROL_TCLASS,
                            apply_udp_receive_options(socket, None, None, Some(enabled)),
                        ),
                        _ => unreachable!(),
                    };
                    if let Err(error) = result {
                        return Ok(Some(error_tuple(io_error_term(&error))));
                    }
                    inner.set_receive_control(bit, enabled);
                    Ok(None)
                }
                "multicast_if" => {
                    // `inet_drv.c` returns -1 (einval) unless the descriptor
                    // family is AF_INET or AF_INET6.
                    let Some(sock) = inner.sock_handle.as_inet() else {
                        return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                    };
                    let sock_ref = socket2::SockRef::from(sock);
                    if sock.local_addr().is_ok_and(|addr| addr.is_ipv6()) {
                        let ReprView::Int(index) = elems[1].view() else {
                            return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                        };
                        // Pinned inet_drv applies `htonl` to this index and
                        // suppresses a host rejection. Preserve both details
                        // so raw descriptor readback stays differential.
                        let _ = sock_ref.set_multicast_if_v6((index as u32).to_be());
                    } else {
                        let iface_v4 = match parse_ip_addr(&elems[1]) {
                            Ok(IpAddr::V4(iface)) => iface,
                            _ => {
                                return Ok(Some(error_tuple(Term::atom(atom_einval()))));
                            }
                        };
                        if let Err(error) = sock_ref.set_multicast_if_v4(&iface_v4) {
                            return Ok(Some(error_tuple(io_error_term(&error))));
                        }
                    }
                    Ok(None)
                }
                _ => Ok(None), // other options: accept-and-ignore
            }
        }
        ReprView::Atom(_) => Ok(None), // bare-atom option: accept-and-ignore
        _ => Err(badarg()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UdpMembership {
    V4 {
        group: Ipv4Addr,
        interface: Ipv4Addr,
    },
    V6 {
        group: Ipv6Addr,
        interface: u32,
    },
}

/// Parse `prim_inet`'s public membership value. IPv4 identifies the interface
/// by address; IPv6 identifies it by the host interface index.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_membership(t: &Term) -> Result<UdpMembership, Exception> {
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let ReprView::Tuple(group_parts) = elems[0].view() else {
                return Err(badarg());
            };
            match group_parts.len() {
                4 => {
                    let IpAddr::V4(group) = parse_ip_tuple(group_parts)? else {
                        unreachable!("four-part IP parsed as IPv6")
                    };
                    let interface = if matches!(
                        elems[1].view(),
                        ReprView::Atom(atom) if atom.atom().as_str() == "any"
                    ) {
                        Ipv4Addr::UNSPECIFIED
                    } else if let ReprView::Tuple(interface_parts) = elems[1].view() {
                        let IpAddr::V4(interface) = parse_ip_tuple(interface_parts)? else {
                            return Err(badarg());
                        };
                        interface
                    } else {
                        return Err(badarg());
                    };
                    Ok(UdpMembership::V4 { group, interface })
                }
                8 => {
                    let IpAddr::V6(group) = parse_ip_tuple(group_parts)? else {
                        unreachable!("eight-part IP parsed as IPv4")
                    };
                    let ReprView::Int(interface) = elems[1].view() else {
                        return Err(badarg());
                    };
                    Ok(UdpMembership::V6 {
                        group,
                        interface: interface as u32,
                    })
                }
                _ => Err(badarg()),
            }
        }
        _ => Err(badarg()),
    }
}

/// Arm (or re-arm) active mode on the UDP socket.
///
/// Separated out so it can be called both from `bif_udp_open_impl` (when the
/// opts list includes `{active, _}`) and from `try_udp_setopts`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_udp_active_mode_inner(
    socket_term: &Term,
    mode: ActiveMode,
    owner: Pid,
) -> Result<(), Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Ok(()),
    };
    let Some(res) = lookup_udp(&rref) else {
        return Ok(());
    };

    let (existing_id, inner) = res
        .with_value(|us| (us.delivery_id(), us.clone_inner()))
        .map_err(|_| badarg())?;

    if let Some(id) = existing_id {
        socket_delivery::arm(id, mode, owner, None);
        // Publish the reader's budget after the registry accepts the arm, then
        // wake it: a reader parked on the previous passive window resumes here.
        inner.arm_budget(mode);
        return Ok(());
    }

    // First arming: register + spawn reader.
    let handle = tokio_handle()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let id = socket_delivery::register(owner.clone(), rref, SocketKind::Udp).ok_or_else(badarg)?;
    socket_delivery::arm(id, mode, owner, Some(rx));
    // Seed the reader's delivery budget before it starts reading.
    inner.arm_budget(mode);
    spawn_udp_reader(inner, tx, socket_delivery::waker(), &handle);
    res.with_value(|us| us.set_delivery_id(id))
        .map_err(|_| badarg())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// inet:gethostbyname/1,2
// ---------------------------------------------------------------------------

/// `inet:gethostbyname(Hostname) -> {ok, Hostent} | {error, posix()}`
///
/// Resolve `Hostname` to IPv4 addresses. Returns an OTP `hostent` record.
///
/// OTP: `lib/kernel/src/inet.erl:gethostbyname/1`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyname", arity = 1, cost = 30)]
pub fn bif_gethostbyname_1(hostname: Term) -> Result<NativeOutcome, Exception> {
    bif_gethostbyname_impl(hostname, false)
}

/// `inet:gethostbyname(Hostname, Family) -> {ok, Hostent} | {error, posix()}`
///
/// Resolve `Hostname` for `Family` (`inet` or `inet6`).
///
/// OTP's `gethostbyname/2` is a thin shim over `gethostbyname_tm/3`, so a
/// bad family (`any`, `local`, a non-atom, ...) answers `{error,einval}`
/// rather than raising; resolution reaches `gethostbyname_string/2` with a
/// `Type` that matches no clause and falls through to `{error,einval}`.
/// Probed against OTP 29.0.5: `inet:gethostbyname("127.0.0.1", any) =>
/// {error,einval}` and likewise for `frobnicate`, `123`, `{a,b}`. Mirror the
/// `_tm` variant exactly.
///
/// OTP: `lib/kernel/src/inet.erl:gethostbyname/2`
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyname", arity = 2, cost = 30)]
pub fn bif_gethostbyname_2(hostname: Term, family: Term) -> Result<NativeOutcome, Exception> {
    let want_v6 = match family.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "inet" => false,
            "inet6" => true,
            _ => {
                return Ok(NativeOutcome::Return(error_tuple(
                    Term::atom(atom_einval()),
                )));
            }
        },
        _ => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_einval()),
            )));
        }
    };
    bif_gethostbyname_impl(hostname, want_v6)
}

/// `inet:gethostbyname_tm(Name, Type, Timer) -> {ok, hostent()} | {error, posix()}`
///
/// The timer-bearing internal entry point, *exported* from `inet`.
/// `inet:getaddrs_tm/3` bottoms out here, so a `gen_tcp`/`ssh` connect to a
/// literal IP string reaches it. Without this intercept it crashes
/// `{could_not_start_server,inet_gethost_native}` for every argument once
/// `lookup` is `[native]` (DREAM ships no native resolver port).
///
/// Unlike the exported `gethostbyname/2`, the `_tm` path answers a bad family
/// (`any`, `local`, ...) with `{error,einval}` rather than raising; the
/// resolution reaches `gethostbyname_string/2` with a `Type` that matches no
/// clause and falls through to `{error,einval}` (probed against OTP 29.0.5:
/// `inet:gethostbyname_tm("127.0.0.1", any, infinity) => {error,einval}`). The
/// `Timer` is dropped (literal/loopback are synchronous, the name path traps).
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedHostentReply {
    Found {
        name: String,
        want_v6: bool,
        addresses: Vec<IpAddr>,
    },
    Error(erly_symbols::Atom),
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedHostentResume(SelectedHostentReply);

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SelectedHostentResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.0 {
            SelectedHostentReply::SystemLimit => {
                context.raise_term(dreamvm_error::Class::Error, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(reason)
                })
            }
            reply => context.return_term(move |builder, roots| {
                debug_assert!(roots.is_empty());
                match reply {
                    SelectedHostentReply::Found {
                        name,
                        want_v6,
                        addresses,
                    } => build_hostent_result(Some(addresses), name, want_v6, builder),
                    SelectedHostentReply::Error(reason) => {
                        crate::selected_build::error_result(builder, reason)
                    }
                    SelectedHostentReply::SystemLimit => unreachable!("handled above"),
                }
            }),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hostent_resume(reply: SelectedHostentReply) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedHostentResume(reply))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_gethostbyname_name(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<String>, SelectedUdpOpenParseFailure> {
    if let Some(atom) = selected_udp_projection(value.as_atom())? {
        return Ok(Some(atom.as_str().to_owned()));
    }
    if let Some(bytes) = selected_udp_projection(value.as_binary_bytes())? {
        return String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| SelectedUdpOpenParseFailure::Badarg);
    }
    match selected_udp_projection(value.class())? {
        dreamvm_term::LexicalTermClass::ListCell | dreamvm_term::LexicalTermClass::Nil => {
            String::from_utf8(selected_udp_bytes(value)?)
                .map(Some)
                .map_err(|_| SelectedUdpOpenParseFailure::Badarg)
        }
        _ => Ok(None),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_hostent_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: SelectedHostentReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        SelectedHostentReply::Error(reason) => selected_udp_error_terminal(call, args, reason),
        SelectedHostentReply::SystemLimit => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
        SelectedHostentReply::Found { addresses, .. } if addresses.is_empty() => {
            selected_udp_error_terminal(call, args, atom_nxdomain())
        }
        SelectedHostentReply::Found {
            name,
            want_v6,
            addresses,
        } => call
            .return_built(args, &[], move |builder| {
                let tag = builder.atom(erly_symbols::Atom::known("hostent"))?;
                let mut name_list = builder.nil()?;
                for character in name.chars().rev() {
                    let head = builder.small(i64::from(u32::from(character)))?;
                    name_list = builder.cons(head, name_list)?;
                }
                let aliases = builder.nil()?;
                let family = builder.atom(erly_symbols::Atom::known(if want_v6 {
                    "inet6"
                } else {
                    "inet"
                }))?;
                let length = builder.small(if want_v6 { 16 } else { 4 })?;
                let mut address_list = builder.nil()?;
                for address in addresses.into_iter().rev() {
                    let mut fields = Vec::new();
                    fields
                        .try_reserve_exact(if address.is_ipv4() { 4 } else { 8 })
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    match address {
                        IpAddr::V4(address) => {
                            for octet in address.octets() {
                                fields.push(builder.small(i64::from(octet))?);
                            }
                        }
                        IpAddr::V6(address) => {
                            for segment in address.segments() {
                                fields.push(builder.small(i64::from(segment))?);
                            }
                        }
                    }
                    let address = builder.tuple(&fields)?;
                    address_list = builder.cons(address, address_list)?;
                }
                let hostent =
                    builder.tuple(&[tag, name_list, aliases, family, length, address_list])?;
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let result = builder.tuple(&[ok, hostent])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_udp_close_raise(call, selected_udp_install_exception(failure))
            }),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyname_tm", arity = 3, cost = 30)]
pub fn bif_gethostbyname_tm_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let family = match args.with_term_ref(1, |value| value.as_atom()) {
        Ok(Ok(Some(family))) => family,
        Ok(Ok(None)) => return selected_udp_error_terminal(call, args, atom_einval()),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let want_v6 = match family.as_str() {
        "inet" => false,
        "inet6" => true,
        _ => return selected_udp_error_terminal(call, args, atom_einval()),
    };
    let name = match args.with_term_ref(0, selected_gethostbyname_name) {
        Ok(Ok(Some(name))) => name,
        Ok(Ok(None)) | Ok(Err(SelectedUdpOpenParseFailure::Badarg)) => {
            return selected_udp_error_terminal(call, args, atom_einval());
        }
        Ok(Err(SelectedUdpOpenParseFailure::SystemLimit))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(SelectedUdpOpenParseFailure::Corrupt)) | Err(_) => {
            return selected_udp_close_raise(call, ExceptionSpec::RustPanic);
        }
    };
    let literal = if want_v6 {
        name.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
    } else {
        crate::address::parse_ipv4_relaxed(&name).map(IpAddr::V4)
    };
    if let Some(address) = literal {
        let mut addresses = Vec::new();
        if addresses.try_reserve_exact(1).is_err() {
            return selected_udp_close_raise(call, ExceptionSpec::SystemLimit);
        }
        addresses.push(address);
        return selected_hostent_terminal(
            call,
            args,
            SelectedHostentReply::Found {
                name,
                want_v6,
                addresses,
            },
        );
    }
    match trap_io(
        async move {
            let addresses = match tokio::net::lookup_host((name.as_str(), 0)).await {
                Ok(addresses) => addresses,
                Err(_) => return SelectedHostentReply::Error(atom_nxdomain()),
            };
            let mut selected = Vec::new();
            for address in addresses.map(|socket| socket.ip()) {
                if address.is_ipv6() != want_v6 {
                    continue;
                }
                if selected.try_reserve(1).is_err() {
                    return SelectedHostentReply::SystemLimit;
                }
                selected.push(address);
            }
            SelectedHostentReply::Found {
                name,
                want_v6,
                addresses: selected,
            }
        },
        || SelectedHostentReply::Error(atom_nxdomain()),
        selected_hostent_resume,
        || selected_hostent_resume(SelectedHostentReply::Error(atom_nxdomain())),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_hostent_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

/// `inet:gethostbyname(Name, Family, Timeout) -> {ok, hostent()} | {error, posix()}`
///
/// The *exported* arity-3 form. It is a thin wrapper that starts a timer and
/// tail-calls the internal `gethostbyname_tm/3`, so it behaves identically to
/// that function, including a bad family (`any`, a non-`inet`/`inet6` atom, a
/// non-atom) answering `{error,einval}` rather than raising (probed against OTP
/// 29.0.5: `inet:gethostbyname("127.0.0.1", any, infinity) => {error,einval}`).
///
/// This is the entry point `net_adm:names/0`, `erl_epmd:getepmdbyname/2`, and
/// any caller that resolves a host with an explicit timeout reach via a
/// cross-module `call_ext`. Intercepting the public arity-3 BIF directly is
/// required because `gethostbyname/3`'s *local* call to `gethostbyname_tm/3`
/// does NOT hit the BIF dispatch (only cross-module `call_ext` does), so the
/// `gethostbyname_tm/3` intercept alone does not cover it. The local call runs
/// the real bytecode and crashes
/// `{could_not_start_server,inet_gethost_native}` under the default `[native]`
/// lookup. The `Timeout` is dropped (literal/loopback are synchronous, the name
/// path traps, the same stance the `_tm` variants take).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "inet", name = "gethostbyname", arity = 3, cost = 30)]
pub fn bif_gethostbyname_3(
    hostname: Term,
    family: Term,
    _timeout: Term,
) -> Result<NativeOutcome, Exception> {
    let want_v6 = match family.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "inet" => false,
            "inet6" => true,
            _ => {
                return Ok(NativeOutcome::Return(error_tuple(
                    Term::atom(atom_einval()),
                )));
            }
        },
        _ => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_einval()),
            )));
        }
    };
    bif_gethostbyname_impl(hostname, want_v6)
}

/// `inet:ip(Ip | Name) -> {ok, ip_address()} | {error, posix()}`
///
/// OTP (`inet:ip/1`):
///
/// ```erlang
/// ip({A,B,C,D}) when ?ip(A,B,C,D) -> {ok, {A,B,C,D}};
/// ip(Name) ->
///     case gethostbyname(Name) of
///         {ok, Ent} -> {ok, hd(Ent#hostent.h_addr_list)};
///         Error -> Error
///     end.
/// ```
///
/// A valid IPv4 4-tuple short-circuits; anything else (a string, atom, or any
/// other tuple -- including a valid IPv6 8-tuple) routes through
/// `gethostbyname/1` and yields the first resolved address.
///
/// This must be intercepted as a whole: OTP's `ip(Name)` reaches
/// `gethostbyname(Name)` via a *local* call inside `inet.erl`, which does NOT
/// hit DREAM's BIF dispatch (only a cross-module `call_ext` does). So the real
/// `ip/1` bytecode bottoms out in the missing `inet_gethost_native` port and
/// crashes `{could_not_start_server,inet_gethost_native}` for every string/atom
/// Name under the default `[native]` lookup -- the same reason `gethostbyname/3`
/// is intercepted directly above. The family is `inet` (OTP's `gethostbyname/1`
/// defaults to `inet` unless `res_option(inet6)` is set, which DREAM leaves
/// false).
#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedInetIpArg {
    Direct(IpAddr),
    Name(String),
    Einval,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inet_ip_arg(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<SelectedInetIpArg, SelectedUdpOpenParseFailure> {
    if selected_udp_projection(value.tuple_arity())? == Some(4) {
        let mut octets = [0u8; 4];
        let mut valid = true;
        for (index, octet) in octets.iter_mut().enumerate() {
            match selected_udp_projection(
                value.with_tuple_element(index, |field| field.as_small()),
            )? {
                Some(Some(byte @ 0..=255)) => *octet = byte as u8,
                _ => valid = false,
            }
        }
        if valid {
            return Ok(SelectedInetIpArg::Direct(IpAddr::V4(Ipv4Addr::from(
                octets,
            ))));
        }
    }
    if let Some(atom) = selected_udp_projection(value.as_atom())? {
        return Ok(SelectedInetIpArg::Name(atom.as_str().to_owned()));
    }
    if let Some(bytes) = selected_udp_projection(value.as_binary_bytes())? {
        return String::from_utf8(bytes)
            .map(SelectedInetIpArg::Name)
            .map_err(|_| SelectedUdpOpenParseFailure::Badarg);
    }
    match selected_udp_projection(value.class())? {
        dreamvm_term::LexicalTermClass::ListCell | dreamvm_term::LexicalTermClass::Nil => {
            String::from_utf8(selected_udp_bytes(value)?)
                .map(SelectedInetIpArg::Name)
                .map_err(|_| SelectedUdpOpenParseFailure::Badarg)
        }
        _ => Ok(SelectedInetIpArg::Einval),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_inet_ip_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: UdpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        UdpTrapReply::Error(reason) => selected_udp_error_terminal(call, args, reason),
        UdpTrapReply::Ip(address) => call
            .return_built(args, &[], move |builder| {
                let mut fields = Vec::new();
                fields
                    .try_reserve_exact(if address.is_ipv4() { 4 } else { 8 })
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                match address {
                    IpAddr::V4(address) => {
                        for octet in address.octets() {
                            fields.push(builder.small(i64::from(octet))?);
                        }
                    }
                    IpAddr::V6(address) => {
                        for segment in address.segments() {
                            fields.push(builder.small(i64::from(segment))?);
                        }
                    }
                }
                let address = builder.tuple(&fields)?;
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                let result = builder.tuple(&[ok, address])?;
                builder.select(result)
            })
            .unwrap_or_else(|failure| {
                selected_udp_close_raise(call, selected_udp_install_exception(failure))
            }),
        UdpTrapReply::Atom(_) => selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "inet", name = "ip", arity = 1, cost = 30)]
pub fn bif_ip_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let arg = match args.with_term_ref(0, selected_inet_ip_arg) {
        Ok(Ok(arg)) => arg,
        Ok(Err(SelectedUdpOpenParseFailure::Badarg)) => {
            return selected_udp_close_raise(call, ExceptionSpec::Badarg);
        }
        Ok(Err(SelectedUdpOpenParseFailure::SystemLimit)) => {
            return selected_udp_close_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(SelectedUdpOpenParseFailure::Corrupt)) | Err(_) => {
            return selected_udp_close_raise(call, ExceptionSpec::RustPanic);
        }
    };
    let name = match arg {
        SelectedInetIpArg::Direct(address) => {
            return selected_inet_ip_terminal(call, args, UdpTrapReply::Ip(address));
        }
        SelectedInetIpArg::Einval => {
            return selected_inet_ip_terminal(call, args, UdpTrapReply::Error(atom_einval()));
        }
        SelectedInetIpArg::Name(name) => name,
    };
    if let Ok(address) = name.parse::<IpAddr>() {
        return selected_inet_ip_terminal(call, args, UdpTrapReply::Ip(address));
    }
    match trap_io(
        async move {
            match tokio::net::lookup_host((name.as_str(), 0)).await {
                Ok(addresses) => addresses
                    .map(|address| address.ip())
                    .find(IpAddr::is_ipv4)
                    .map(UdpTrapReply::Ip)
                    .unwrap_or_else(|| UdpTrapReply::Error(atom_nxdomain())),
                Err(_) => UdpTrapReply::Error(atom_nxdomain()),
            }
        },
        || UdpTrapReply::Error(atom_nxdomain()),
        selected_udp_reply_resume,
        || selected_udp_reply_resume(UdpTrapReply::Error(atom_nxdomain())),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_inet_ip_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_udp_close_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_udp_close_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bif_gethostbyname_impl(hostname: Term, want_v6: bool) -> Result<NativeOutcome, Exception> {
    let name: String = match hostname.view() {
        ReprView::Binary(b) => std::str::from_utf8(b).map_err(|_| badarg())?.to_string(),
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Cons(_, _) | ReprView::Nil => {
            let bytes = crate::tcp::collect_list_bytes_pub(&hostname)?;
            String::from_utf8(bytes).map_err(|_| badarg())?
        }
        _ => return Err(badarg()),
    };

    // If the name is already an IP literal, skip DNS -- literal IPs parse
    // immediately with no network round-trip.
    if let Ok(ip) = name.parse::<IpAddr>() {
        let hostent = build_hostent(&name, ip);
        return Ok(NativeOutcome::Return(ok_tuple(hostent)));
    }

    // Resolve fresh on every call. OTP deliberately does not cache hostnames
    // in this path (inet.erl:2416-2422: caching breaks plug-and-play / DHCP
    // scenarios where a NIC is inserted/removed). A positive cache here would
    // be a BEAM-visible divergence -- a stale answer after the resolver state
    // changes -- so DREAM matches OTP and does not memoise.
    // Split the OS resolve from the hostent BUILD (#53): carry the raw
    // `Vec<IpAddr>` across the trap boundary and cons the `hostent` (its name
    // charlist + address list) in-slot at resume, so those cons spines are
    // GC-reclaimable rather than off-slot immortal. Bounded (address count),
    // folded into the uniform split. `name` is cloned into the build closure
    // since the I/O future consumes it for the lookup.
    let name_for_build = name.clone();
    #[cfg(feature = "term-heap-kernel-migration")]
    let name_for_resume = name.clone();
    trap_io_build(
        async move {
            // Port 0: lookup_host needs a port but we discard it.
            match tokio::net::lookup_host((name.as_str(), 0)).await {
                Ok(it) => Some(
                    it.map(|sa| sa.ip())
                        .filter(|ip| if want_v6 { ip.is_ipv6() } else { ip.is_ipv4() })
                        .collect::<Vec<IpAddr>>(),
                ),
                Err(_) => None,
            }
        },
        move |addrs| match addrs {
            Some(addrs) if !addrs.is_empty() => {
                ok_tuple(build_hostent_multi(&name_for_build, &addrs, want_v6))
            }
            _ => error_tuple(Term::atom(atom_nxdomain())),
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        move |addrs, builder| build_hostent_result(addrs, name_for_resume, want_v6, builder),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_hostent_result(
    addrs: Option<Vec<IpAddr>>,
    name: String,
    want_v6: bool,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let Some(addrs) = addrs.filter(|addrs| !addrs.is_empty()) else {
        return crate::selected_build::error_result(builder, atom_nxdomain());
    };
    let tag = crate::selected_build::atom(builder, "hostent")?;
    let mut name_list = builder.nil()?;
    for character in name.chars().rev() {
        let head = builder.small(i64::from(u32::from(character)))?;
        name_list = builder.cons(head, name_list)?;
    }
    let aliases = builder.nil()?;
    let family = crate::selected_build::atom(builder, if want_v6 { "inet6" } else { "inet" })?;
    let length = builder.small(if want_v6 { 16 } else { 4 })?;
    let mut addresses = Vec::new();
    addresses
        .try_reserve_exact(addrs.len())
        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
    for address in addrs {
        addresses.push(crate::selected_build::ip(builder, address)?);
    }
    let addresses = crate::selected_build::list(builder, &addresses)?;
    let hostent = crate::selected_build::tuple(
        builder,
        &[tag, name_list, aliases, family, length, addresses],
    )?;
    let result = crate::selected_build::ok_value(builder, hostent)?;
    builder.select_result(result)
}

/// Build an OTP `hostent` record term for a single address.
///
/// OTP `hostent` shape (from `lib/kernel/include/inet.hrl`):
/// `{hostent, Name, Aliases, AddrType, AddrLen, AddrList}`
/// - `Name`: the original hostname as a `string()` (char list), matching
///   OTP's `inet:make_hostent/4`.
/// - `Aliases`: empty list at this level (OS `getaddrinfo` does not return aliases).
/// - `AddrType`: `inet` or `inet6`.
/// - `AddrLen`: 4 for IPv4, 16 for IPv6.
/// - `AddrList`: list of IP-address tuples.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_hostent(name: &str, ip: IpAddr) -> Term {
    build_hostent_multi(name, &[ip], ip.is_ipv6())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_hostent_multi(name: &str, addrs: &[IpAddr], is_v6: bool) -> Term {
    let hostent_atom: erly_symbols::Atom = "hostent".parse().expect("static atom");
    let inet_atom: erly_symbols::Atom = if is_v6 {
        "inet6".parse().expect("static atom")
    } else {
        "inet".parse().expect("static atom")
    };
    let addr_len: i64 = if is_v6 { 16 } else { 4 };

    // OTP stores the caller-visible hostname in `#hostent.h_name` as a
    // `hostname()` value. The live resolver path (`gethostbyname_string/2`
    // -> `make_hostent/4`) always hands a `string()` (char list) through
    // unchanged; even atom-form input is `atom_to_list`'d first. So h_name
    // is always a char list here, never an atom -- and never the atom
    // `unknown`, which would silently lose the original name.
    //
    // OTP: lib/kernel/src/inet.erl:3855-3881.
    let name_term: Term = name.chars().rev().fold(Term::nil(), |tail, ch| {
        Term::cons(Term::from(ch as i64), tail)
    });

    // AddrList: list of IP tuples.
    let addr_list: Term = addrs.iter().rev().fold(Term::nil(), |tail, ip| {
        let ip_tuple = ip_addr_to_tuple(*ip);
        Term::cons(ip_tuple, tail)
    });

    Term::tuple(vec![
        Term::atom(hostent_atom),
        name_term,
        Term::nil(), // Aliases = []
        Term::atom(inet_atom),
        Term::from(addr_len),
        addr_list,
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ip_addr_to_tuple(ip: IpAddr) -> Term {
    match ip {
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
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Shared helpers for the SCTP host
// ---------------------------------------------------------------------------
//
// `gen_sctp` sockets live in this registry (see `crate::sctp`), so the SCTP
// module needs the same lookup, address parsing, and error rendering the UDP
// bodies use. These thin re-exports keep the parsers themselves single-sourced.

/// Registry lookup, for `crate::sctp::lookup_sctp`.
pub(crate) fn lookup_udp_pub(rref: &dreamvm_term::ResourceRef) -> Option<Resource<UdpSocketState>> {
    lookup_udp(rref)
}

/// Parse an IP-literal option value (`{ip, _}`, a connect destination).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn parse_ip_addr_pub(term: &Term) -> Result<IpAddr, Exception> {
    parse_ip_addr(term)
}

/// Parse a `0..=65535` port term.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn parse_port_pub(term: &Term) -> Result<u16, Exception> {
    parse_port(term)
}

/// Parse an open-time `{active, _}` value.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn parse_active_value_pub(term: &Term) -> Option<ActiveMode> {
    parse_active_value(term)
}

/// The current scheduler's tokio handle, or the `no_runtime` exception.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn tokio_handle_pub() -> Result<tokio::runtime::Handle, Exception> {
    tokio_handle()
}

/// The driver's encoded peer prefix (family byte, port, address bytes).
pub(crate) fn encode_port_peer_pub(peer: &Endpoint) -> Vec<u8> {
    encode_udp_port_peer(peer)
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use std::sync::OnceLock;

    use dreamvm_error::NativeOutcome;
    use dreamvm_term::ReprView;

    use super::*;

    /// Keep the identity-bearing direct-BIF fixtures aligned with production:
    /// one VM identity domain backs both active delivery and inet monitors.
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
        let runtime =
            RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
        install_test_identity_registries();
        runtime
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

    fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    /// `{active, false}` -- force a passive socket so a `recv` is legal.
    fn bin_false_active() -> Term {
        tuple(vec![atom_term("active"), atom_term("false")])
    }

    fn term_of(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("test got NativeOutcome::Except: {exc:?}"),
            NativeOutcome::Trap(_) => panic!("test got NativeOutcome::Trap on off-slot path"),
            NativeOutcome::Yielding(_) => panic!("unexpected Yielding CPU continuation"),
            NativeOutcome::ApplyFunCall { .. } => panic!("unexpected ApplyFunCall"),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            NativeOutcome::AwaitMailbox(_) => panic!("unexpected AwaitMailbox"),
        }
    }

    fn rref_of(t: &Term) -> Term {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected 2-tuple, got {t:?}"),
        }
    }

    fn is_ok(t: &Term) -> bool {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str() == "ok",
            ReprView::Tuple(elems) if !elems.is_empty() => {
                matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")
            }
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    async fn reconnect_test_inner(bind: SocketAddr) -> UdpInner {
        let socket = UdpSocket::bind(bind)
            .await
            .expect("bind reconnect test socket");
        UdpSocketState::with_mode(
            DatagramSocket::Inet(socket),
            None,
            true,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .clone_inner()
    }

    #[cfg(target_os = "linux")]
    fn reconnect_test_publication(
        inner: &UdpInner,
    ) -> (Option<Endpoint>, Option<Endpoint>, bool, bool) {
        let state = inner
            .reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned");
        (
            state.peer.clone(),
            state.local.clone(),
            state.transitioning,
            state.reader_receiving,
        )
    }

    #[cfg(target_os = "linux")]
    fn reconnect_test_endpoints_equal(left: &Option<Endpoint>, right: &Option<Endpoint>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(Endpoint::Inet(left)), Some(Endpoint::Inet(right))) => left == right,
            (Some(Endpoint::Unix(left)), Some(Endpoint::Unix(right))) => left == right,
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    fn reconnect_test_assert_endpoint(
        actual: &Option<Endpoint>,
        expected: &Option<Endpoint>,
        message: &str,
    ) {
        assert!(
            reconnect_test_endpoints_equal(actual, expected),
            "{message}: actual={actual:?}, expected={expected:?}"
        );
    }

    #[cfg(target_os = "linux")]
    async fn reconnect_test_connect_and_publish(inner: &UdpInner, peer: Endpoint) {
        let _serial = inner.reconnect.serial.lock().await;
        let mut transition = inner.begin_reconnect();
        inner.wait_active_reader_quiescent().await;
        let io_guard = inner.reconnect.io_gate.write().await;
        let socket_guard = inner.socket.lock().await;
        socket_guard
            .as_ref()
            .expect("live reconnect test socket")
            .connect(&peer)
            .await
            .expect("connect reconnect test socket");
        transition.publish(Some(peer));
        drop(socket_guard);
        drop(io_guard);
        transition.rearm();
    }

    #[cfg(target_os = "linux")]
    async fn reconnect_test_wait_for_reader(inner: &UdpInner) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if reconnect_test_publication(inner).3 {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("active UDP reader must enter recv");
    }

    #[cfg(target_os = "linux")]
    async fn reconnect_test_wait_for_transition(inner: &UdpInner) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if reconnect_test_publication(inner).2 {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("UDP reconnect must enter its transition");
    }

    #[cfg(target_os = "linux")]
    async fn reconnect_test_next_message(
        receiver: &std::sync::mpsc::Receiver<socket_delivery::SocketMessage>,
    ) -> socket_delivery::SocketMessage {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                match receiver.try_recv() {
                    Ok(message) => return message,
                    Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        panic!("active UDP reader delivery channel disconnected")
                    }
                }
            }
        })
        .await
        .expect("active UDP reader must deliver after reconnect")
    }

    // -----------------------------------------------------------------------
    // open / close
    // -----------------------------------------------------------------------

    #[test]
    fn udp_open_port_zero_returns_socket() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_udp_open_1_inner(int(0)).expect("open must not raise");
        assert!(
            is_ok(&result),
            "open port 0 must return {{ok, Socket}}: {result:?}"
        );
        let socket = rref_of(&result);
        let close = bif_udp_close_1_inner(socket).expect("close must not raise");
        assert!(is_ok(&close));
    }

    #[test]
    fn udp_open_with_opts() {
        let rt = rt();
        let _g = rt.enter();
        let opts = list(vec![tuple(vec![atom_term("active"), atom_term("false")])]);
        let result = bif_udp_open_2_inner(int(0), opts).expect("open/2 must not raise");
        assert!(is_ok(&result), "{result:?}");
        let socket = rref_of(&result);
        let _ = bif_udp_close_1_inner(socket);
    }

    #[test]
    fn udp_open_invalid_port_raises_badarg() {
        let rt = rt();
        let _g = rt.enter();
        assert!(
            bif_udp_open_1_inner(int(70000)).is_err(),
            "port 70000 must badarg"
        );
    }

    /// `gen_udp:open(-1, _)` is OTP's internal "randomized bind port" sentinel,
    /// used by `inet_res:udp_connect_fam/4` for every resolver query socket.
    /// DREAM must accept it (mapping to an ephemeral bind), not raise `badarg`.
    /// Before the `parse_bind_port` fix this crashed every `inet_res:resolve`.
    /// OTP source: `inet_res:resolve/1`.
    #[test]
    fn udp_open_bind_sentinel_minus_one_returns_socket() {
        let rt = rt();
        let _g = rt.enter();

        let r1 = bif_udp_open_1_inner(int(-1)).expect("open(-1) must not raise");
        assert!(is_ok(&r1), "open(-1) must return {{ok, Socket}}: {r1:?}");
        let _ = bif_udp_close_1_inner(rref_of(&r1));

        // The arity-2 path inet_res actually uses: [{active,false}, binary, inet].
        let opts = list(vec![
            tuple(vec![atom_term("active"), atom_term("false")]),
            atom_term("binary"),
            atom_term("inet"),
        ]);
        let r2 = bif_udp_open_2_inner(int(-1), opts).expect("open(-1, _) must not raise");
        assert!(
            is_ok(&r2),
            "open(-1, Opts) must return {{ok, Socket}}: {r2:?}"
        );
        let _ = bif_udp_close_1_inner(rref_of(&r2));
    }

    /// `parse_bind_port` accepts `-1` (-> ephemeral 0) only for the open path;
    /// any other negative or out-of-range value still rejects, and the strict
    /// `parse_port` used by send/connect never accepts `-1`.
    #[test]
    fn parse_bind_port_only_relaxes_minus_one() {
        assert_eq!(parse_bind_port(&int(-1)).expect("-1 maps to 0"), 0);
        assert_eq!(parse_bind_port(&int(0)).expect("0 stays 0"), 0);
        assert_eq!(parse_bind_port(&int(53)).expect("53 stays 53"), 53);
        assert!(parse_bind_port(&int(-2)).is_err(), "-2 still badarg");
        assert!(parse_bind_port(&int(70000)).is_err(), "70000 still badarg");
        // The strict send/connect parser never accepts the sentinel.
        assert!(parse_port(&int(-1)).is_err(), "parse_port rejects -1");
    }

    /// OTP's option encoder (`prim_inet:enc_opt_val`) throws `einval` for a
    /// type-mismatched `{active, Val}`; the public `gen_udp:open/2` path
    /// surfaces that as `badarg`. DREAM previously silently dropped the bad
    /// value and created a passive socket the caller never asked for.
    ///
    /// OTP: erts/preloaded/src/prim_inet.erl:2401-2427.
    #[test]
    fn udp_open_invalid_active_value_raises_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let opts = list(vec![tuple(vec![atom_term("active"), atom_term("foo")])]);
        assert!(
            bif_udp_open_2_inner(int(0), opts).is_err(),
            "{{active, foo}} must badarg, matching OTP einval -> badarg"
        );
    }

    #[test]
    fn udp_open_rejects_tcp_packet_size_option() {
        let rt = rt();
        let _g = rt.enter();
        let opts = list(vec![tuple(vec![atom_term("packet_size"), int(3)])]);
        assert!(
            bif_udp_open_2_inner(int(0), opts).is_err(),
            "packet_size is not a UDP open option"
        );
    }

    // -----------------------------------------------------------------------
    // send / recv round-trip
    // -----------------------------------------------------------------------

    #[test]
    fn udp_send_recv_round_trip() {
        let rt = rt();
        let _g = rt.enter();

        // Open two sockets on port 0. The receiver is opened in binary mode so
        // the recv payload is a binary (the OTP `gen_udp` default mode is list;
        // a separate test covers the charlist shape).
        let a_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let b_term = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open b"),
        );

        // Get port of b so we can send to it.
        let b_port: u16 = {
            let rref = match b_term.view() {
                ReprView::Resource(r) => r.clone(),
                _ => panic!("b_term not a resource"),
            };
            let res = lookup_udp(&rref).expect("b must be in table");
            res.with_value(|us| us.clone_inner().local_addr.expect("local_addr set").port())
                .expect("resource open")
        };

        // Send "hello" from a to b (127.0.0.1:b_port).
        let dest = tuple(vec![
            tuple(vec![int(127), int(0), int(0), int(1)]),
            int(b_port as i64),
        ]);
        let send_result = term_of(
            bif_udp_send_3_inner(a_term.clone(), dest, binary(b"hello"))
                .expect("send must not raise"),
        );
        assert!(is_ok(&send_result), "send must return ok: {send_result:?}");

        // Recv on b.
        let recv_result =
            term_of(bif_udp_recv_2_inner(b_term.clone(), int(0)).expect("recv must not raise"));
        // {ok, {{127,0,0,1}, Port, <<"hello">>}}
        match recv_result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "recv must return ok tuple: {recv_result:?}"
                );
                match outer[1].view() {
                    ReprView::Tuple(inner) if inner.len() == 3 => {
                        // inner[2] = Data
                        match inner[2].view() {
                            ReprView::Binary(data) => {
                                assert_eq!(data, b"hello", "recv data must be hello")
                            }
                            _ => panic!("inner[2] must be a binary, got {:?}", inner[2]),
                        }
                    }
                    _ => panic!("expected {{Addr, Port, Data}} inner tuple: {recv_result:?}"),
                }
            }
            _ => panic!("expected {{ok, _}}: {recv_result:?}"),
        }

        let _ = bif_udp_close_1_inner(a_term);
        let _ = bif_udp_close_1_inner(b_term);
    }

    // -----------------------------------------------------------------------
    // send/4 (IP, Port as separate args)
    // -----------------------------------------------------------------------

    #[test]
    fn udp_send4_round_trip() {
        let rt = rt();
        let _g = rt.enter();

        let a_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let b_term = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open b"),
        );

        let b_port: u16 = {
            let rref = match b_term.view() {
                ReprView::Resource(r) => r.clone(),
                _ => panic!(),
            };
            lookup_udp(&rref)
                .unwrap()
                .with_value(|us| us.clone_inner().local_addr.unwrap().port())
                .unwrap()
        };

        let ip = tuple(vec![int(127), int(0), int(0), int(1)]);
        let send_result = term_of(
            bif_udp_send_4_inner(a_term.clone(), ip, int(b_port as i64), binary(b"world"))
                .expect("send4 must not raise"),
        );
        assert!(is_ok(&send_result), "{send_result:?}");

        let recv_result = term_of(bif_udp_recv_2_inner(b_term.clone(), int(0)).expect("recv"));
        if let ReprView::Tuple(outer) = recv_result.view()
            && let ReprView::Tuple(inner) = outer[1].view()
        {
            match inner[2].view() {
                ReprView::Binary(data) => assert_eq!(data, b"world"),
                _ => panic!("expected binary data, got {:?}", inner[2]),
            }
        }

        let _ = bif_udp_close_1_inner(a_term);
        let _ = bif_udp_close_1_inner(b_term);
    }

    /// OTP's `gen_udp:send/4` resolves a hostname destination via
    /// `Mod:getaddr/1` before the driver call, so sending to `"localhost"`
    /// works. DREAM previously raised `badarg` on any non-literal host.
    ///
    /// OTP: lib/kernel/src/gen_udp.erl:497-510.
    #[test]
    fn udp_send4_resolves_hostname_destination() {
        let rt = rt();
        let _g = rt.enter();

        let a_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let b_term = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open b"),
        );

        let b_port: u16 = {
            let rref = match b_term.view() {
                ReprView::Resource(r) => r.clone(),
                _ => panic!(),
            };
            lookup_udp(&rref)
                .unwrap()
                .with_value(|us| us.clone_inner().local_addr.unwrap().port())
                .unwrap()
        };

        // Host is the DNS name "localhost", not a literal -- OTP resolves it.
        let host = binary(b"localhost");
        let send_result = term_of(
            bif_udp_send_4_inner(a_term.clone(), host, int(b_port as i64), binary(b"vianame"))
                .expect("send4 to hostname must not raise"),
        );
        assert!(
            is_ok(&send_result),
            "send4 to \"localhost\" must succeed: {send_result:?}"
        );

        let recv_result = term_of(bif_udp_recv_2_inner(b_term.clone(), int(0)).expect("recv"));
        if let ReprView::Tuple(outer) = recv_result.view()
            && let ReprView::Tuple(inner) = outer[1].view()
        {
            match inner[2].view() {
                ReprView::Binary(data) => assert_eq!(data, b"vianame"),
                _ => panic!("expected binary data, got {:?}", inner[2]),
            }
        }

        let _ = bif_udp_close_1_inner(a_term);
        let _ = bif_udp_close_1_inner(b_term);
    }

    /// OTP's `gen_udp:send/4` resolves a service-name port atom via
    /// `Mod:getserv/1`. DREAM previously raised `badarg` on a non-integer
    /// port. We assert only that the call does not raise on a known service
    /// name (the datagram itself goes to the well-known port and is dropped).
    ///
    /// OTP: lib/kernel/src/gen_udp.erl:497-510.
    #[test]
    fn udp_send4_resolves_service_name_port() {
        let rt = rt();
        let _g = rt.enter();

        let a_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let ip = tuple(vec![int(127), int(0), int(0), int(1)]);
        // "domain" is the DNS service (port 53) in /etc/services.
        let result = bif_udp_send_4_inner(a_term.clone(), ip, atom_term("domain"), binary(b"x"))
            .expect("send4 with service-name port must not raise");
        // A datagram send to a closed/unreachable UDP port still returns ok
        // (UDP is connectionless); the point is the service name resolved.
        assert!(is_ok(&term_of(result)), "service-name port must resolve");

        let _ = bif_udp_close_1_inner(a_term);
    }

    // -----------------------------------------------------------------------
    // recv with timeout
    // -----------------------------------------------------------------------

    #[test]
    fn udp_recv_timeout_returns_error_timeout() {
        let rt = rt();
        let _g = rt.enter();

        let socket_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));
        let result = term_of(
            bif_udp_recv_3_inner(socket_term.clone(), int(0), int(1))
                .expect("recv3 must not raise"),
        );
        // With 1ms timeout and no sender, should get {error, timeout}.
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "expected error tuple: {result:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "timeout"),
                    "expected timeout reason: {result:?}"
                );
            }
            _ => panic!("expected {{error, timeout}}: {result:?}"),
        }

        let _ = bif_udp_close_1_inner(socket_term);
    }

    // -----------------------------------------------------------------------
    // controlling_process/2
    // -----------------------------------------------------------------------

    #[test]
    fn udp_controlling_process_records_owner() {
        let rt = rt();
        let _g = rt.enter();

        let socket_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));

        let node: erly_symbols::Atom = "nonode@nohost".parse().expect("atom");
        let pid_inner = erly_symbols::Pid::new(node, 42, 0, 0);
        let pid_term = Term::pid(dreamvm_term::Pid::external(pid_inner));

        let result = bif_udp_controlling_process_2_inner(socket_term.clone(), pid_term)
            .expect("must not raise");
        assert!(is_ok(&result), "{result:?}");

        let _ = bif_udp_close_1_inner(socket_term);
    }

    fn pid_at(n: u32) -> Pid {
        crate::monitor::current_or_standalone_monitor_registry()
            .identity_domain()
            .mint_pid(n, 0)
            .expect("valid local test pid")
    }

    /// OTP's `udp_controlling_process/2` rejects a transfer by a process that
    /// is not the current owner with `{error, not_owner}`, mirroring the TCP
    /// path.
    ///
    /// OTP: lib/kernel/src/inet.erl:4623-4640 (`udp_controlling_process/2`).
    #[test]
    fn udp_controlling_process_by_non_owner_returns_not_owner() {
        let rt = rt();
        let _g = rt.enter();

        let socket_term = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));

        // Record pid A as the current owner.
        let owner_a = pid_at(5001);
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!(),
        };
        lookup_udp(&rref)
            .unwrap()
            .with_value(|us| us.set_owner(owner_a.clone()))
            .unwrap();

        // pid B (a non-owner) attempts the transfer -> {error, not_owner}.
        async_bif::set_current_pid(pid_at(5002));
        let result =
            bif_udp_controlling_process_2_inner(socket_term.clone(), Term::pid(pid_at(5003)));
        async_bif::clear_current_pid();

        let term = result.expect("must not raise");
        match term.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(r)) => {
                        assert_eq!(e.atom().as_str(), "error");
                        assert_eq!(r.atom().as_str(), "not_owner");
                    }
                    _ => panic!("expected {{error, not_owner}}: {term:?}"),
                }
            }
            _ => panic!("expected {{error, not_owner}}: {term:?}"),
        }

        let _ = bif_udp_close_1_inner(socket_term);
    }

    // -----------------------------------------------------------------------
    // gethostbyname
    // -----------------------------------------------------------------------

    #[test]
    fn gethostbyname_localhost_returns_hostent() {
        let rt = rt();
        let _g = rt.enter();

        let result = term_of(
            bif_gethostbyname_1_inner(Term::binary(b"localhost".to_vec())).expect("must not raise"),
        );
        match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                // May succeed or return nxdomain depending on /etc/hosts.
                // Either is valid -- we just verify it does not raise.
                let tag = match outer[0].view() {
                    ReprView::Atom(a) => a.atom().as_str().to_string(),
                    _ => panic!("expected ok or error atom"),
                };
                assert!(
                    tag == "ok" || tag == "error",
                    "tag must be ok or error: {result:?}"
                );
            }
            _ => panic!("expected 2-tuple: {result:?}"),
        }
    }

    #[test]
    fn gethostbyname_nxdomain_returns_error() {
        let rt = rt();
        let _g = rt.enter();

        let result = term_of(
            bif_gethostbyname_1_inner(Term::binary(b"no-such-host.invalid".to_vec()))
                .expect("must not raise"),
        );
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "nxdomain must return error: {result:?}"
                );
            }
            _ => panic!("expected {{error, nxdomain}}: {result:?}"),
        }
    }

    /// OTP stores the original hostname in `#hostent.h_name` as a
    /// `hostname()` (`atom() | string()`); the live resolver path always
    /// hands a `string()` (list of chars) through `make_hostent/4`. DREAM
    /// must preserve the caller-visible name as a char list, not collapse it
    /// to an atom (and never to the atom `unknown`).
    ///
    /// OTP: `lib/kernel/src/inet.erl:3876-3881` (`make_hostent/4`) and
    /// `:3860-3870` (`gethostbyname_string/2` passes the list through).
    #[test]
    fn gethostbyname_hname_is_a_string_for_ip_literal() {
        let rt = rt();
        let _g = rt.enter();

        // An IP literal resolves locally with no DNS, so h_name is
        // deterministic: the literal string as supplied.
        let result = term_of(
            bif_gethostbyname_1_inner(Term::binary(b"127.0.0.1".to_vec())).expect("must not raise"),
        );
        let hostent = match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => outer[1].clone(),
            _ => panic!("expected {{ok, Hostent}}: {result:?}"),
        };
        let h_name = match hostent.view() {
            ReprView::Tuple(elems) if elems.len() == 6 => elems[1].clone(),
            _ => panic!("expected 6-field hostent: {hostent:?}"),
        };
        // OTP: h_name is "127.0.0.1" (a char list), not the atom '127.0.0.1'.
        let chars = list_to_string(&h_name)
            .unwrap_or_else(|| panic!("h_name must be a char list, got {h_name:?}"));
        assert_eq!(
            chars, "127.0.0.1",
            "h_name must be the original name string"
        );
    }

    /// `inet:gethostbyname/2` with a family that is neither `inet` nor
    /// `inet6` must answer `{error,einval}`, never raise. OTP's
    /// `gethostbyname/2` is a shim over `gethostbyname_tm/3`, so the bad
    /// family falls through `gethostbyname_string/2` to `{error,einval}`.
    ///
    /// Probed against OTP 29.0.5:
    /// ```text
    /// inet:gethostbyname("127.0.0.1", any)        => {error,einval}
    /// inet:gethostbyname("127.0.0.1", frobnicate) => {error,einval}
    /// inet:gethostbyname("127.0.0.1", 123)        => {error,einval}
    /// inet:gethostbyname("127.0.0.1", {a,b})      => {error,einval}
    /// ```
    #[test]
    fn gethostbyname_2_bad_family_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let assert_einval = |result: Term, label: &str| match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Atom(e), ReprView::Atom(r)) => {
                        assert_eq!(e.atom().as_str(), "error", "{label}: {result:?}");
                        assert_eq!(r.atom().as_str(), "einval", "{label}: {result:?}");
                    }
                    _ => panic!("{label}: expected {{error, einval}}: {result:?}"),
                }
            }
            _ => panic!("{label}: expected {{error, einval}} 2-tuple: {result:?}"),
        };

        let host = || binary(b"127.0.0.1");

        // Bad atom family.
        let r = term_of(
            bif_gethostbyname_2_inner(host(), atom_term("any")).expect("any: must not raise"),
        );
        assert_einval(r, "family any");

        let r = term_of(
            bif_gethostbyname_2_inner(host(), atom_term("frobnicate"))
                .expect("frobnicate: must not raise"),
        );
        assert_einval(r, "family frobnicate");

        // Non-atom family (integer).
        let r =
            term_of(bif_gethostbyname_2_inner(host(), int(123)).expect("integer: must not raise"));
        assert_einval(r, "family integer");

        // Non-atom family (tuple).
        let r = term_of(
            bif_gethostbyname_2_inner(host(), tuple(vec![int(1), int(2)]))
                .expect("tuple: must not raise"),
        );
        assert_einval(r, "family tuple");
    }

    /// `inet:gethostbyname/2` with a valid family still resolves an IP
    /// literal to a hostent. OTP 29.0.5:
    /// `inet:gethostbyname("127.0.0.1", inet) => {ok,{hostent,...,inet,...}}`.
    #[test]
    fn gethostbyname_2_valid_family_resolves_literal() {
        let rt = rt();
        let _g = rt.enter();

        let result = term_of(
            bif_gethostbyname_2_inner(binary(b"127.0.0.1"), atom_term("inet"))
                .expect("must not raise"),
        );
        match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "inet on a v4 literal must succeed: {result:?}"
                );
            }
            _ => panic!("expected {{ok, Hostent}}: {result:?}"),
        }
    }

    /// Helper: decode an Erlang char list (list of small ints) back to a
    /// Rust string, or `None` if the term is not a proper char list.
    fn list_to_string(t: &Term) -> Option<String> {
        let mut out = Vec::new();
        let mut cur = t;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    match cell_h.view() {
                        ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                            out.push(char::from_u32(n as u32)?);
                        }
                        _ => return None,
                    }
                    cur = cell_t;
                }
                _ => return None,
            }
        }
        Some(out.into_iter().collect())
    }

    // -----------------------------------------------------------------------
    // #if-1: inet:port/1, inet:sockname/1, inet:getopts/2 for UDP sockets
    // -----------------------------------------------------------------------

    #[test]
    fn udp_inet_port_returns_bound_port() {
        let rt = rt();
        let _g = rt.enter();

        let open_result = bif_udp_open_1_inner(int(0)).expect("open must not raise");
        assert!(is_ok(&open_result));
        let socket_term = rref_of(&open_result);

        // inet:port/1 dispatches via tcp.rs; get the rref and call directly.
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected resource"),
        };

        let local_addr = try_udp_local_addr(&rref).expect("local_addr must be set");
        let Endpoint::Inet(local_addr) = local_addr else {
            panic!("an IP open must report an inet endpoint");
        };
        assert!(local_addr.port() > 0, "OS-assigned port must be nonzero");

        let _ = bif_udp_close_1_inner(socket_term);
    }

    #[test]
    fn udp_try_udp_local_addr_returns_none_for_unknown_rref() {
        // A freshly-allocated ResourceRef not in the UDP table should return None.
        let dummy_res: Resource<UdpSocketState> = {
            // We need a live socket to allocate the resource. Immediately close it.
            let rt = rt();
            let _g = rt.enter();
            let std_sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind");
            std_sock.set_nonblocking(true).unwrap();
            let tok_sock = tokio::net::UdpSocket::from_std(std_sock).unwrap();
            Resource::new_unregistered(UdpSocketState::with_mode(
                DatagramSocket::Inet(tok_sock),
                None,
                false,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            ))
        };
        let rref = dummy_res.as_resource_ref();
        // Not registered in the table, so lookup should return None.
        assert!(
            try_udp_local_addr(&rref).is_none(),
            "unregistered rref must return None"
        );
    }

    #[test]
    fn udp_try_udp_active_mode_returns_none_without_delivery() {
        let rt = rt();
        let _g = rt.enter();

        let open_result = bif_udp_open_1_inner(int(0)).expect("open");
        let socket_term = rref_of(&open_result);
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected resource"),
        };

        // Without arming active mode, delivery_id is None -> active_mode returns None.
        assert!(
            try_udp_active_mode(&rref).is_none(),
            "no delivery registered yet: must be None"
        );

        let _ = bif_udp_close_1_inner(socket_term);
    }

    // -----------------------------------------------------------------------
    // Classic multicast descriptor behavior
    // -----------------------------------------------------------------------

    #[test]
    fn ipv6_membership_uses_an_interface_index() {
        let group = tuple(vec![
            int(0xff02),
            int(0),
            int(0),
            int(0),
            int(0),
            int(0),
            int(0),
            int(0x114),
        ]);

        assert_eq!(
            parse_membership(&tuple(vec![group.clone(), int(7)])).expect("IPv6 membership"),
            UdpMembership::V6 {
                group: "ff02::114".parse().expect("IPv6 group"),
                interface: 7,
            }
        );
        assert!(
            parse_membership(&tuple(vec![group.clone(), atom_term("any")])).is_err(),
            "IPv6 membership does not accept the IPv4 `any` interface form"
        );
        assert!(
            parse_membership(&tuple(vec![
                group,
                tuple(vec![
                    int(0),
                    int(0),
                    int(0),
                    int(0),
                    int(0),
                    int(0),
                    int(0),
                    int(1)
                ]),
            ]))
            .is_err(),
            "IPv6 membership identifies the interface by index, not address"
        );
        assert!(
            parse_membership(&tuple(vec![binary(b"ff02::114"), int(7)])).is_err(),
            "prim_inet membership accepts an IPv6 tuple, not a text literal"
        );
    }

    #[cfg(all(target_os = "linux", target_endian = "little"))]
    #[test]
    fn ipv6_multicast_writes_match_the_classic_descriptor_contract() {
        let rt = rt();
        let _g = rt.enter();
        let index: i64 = std::fs::read_to_string("/sys/class/net/lo/ifindex")
            .expect("read loopback interface index")
            .trim()
            .parse()
            .expect("numeric loopback interface index");
        let group = tuple(vec![
            int(0xff02),
            int(0),
            int(0),
            int(0),
            int(0),
            int(0),
            int(0),
            int(0x114),
        ]);
        let open_result =
            bif_udp_open_2_inner(int(0), list(vec![atom_term("inet6"), bin_false_active()]))
                .expect("open IPv6 UDP socket");
        let socket_term = rref_of(&open_result);
        let resource = match socket_term.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("expected UDP resource"),
        };

        for name in ["add_membership", "drop_membership"] {
            let options = list(vec![tuple(vec![
                atom_term(name),
                tuple(vec![group.clone(), int(index)]),
            ])]);
            assert!(
                is_ok(
                    &try_udp_setopts(&socket_term, &options)
                        .expect("multicast BIF result")
                        .expect("UDP option result")
                ),
                "{name} must use the live IPv6 descriptor"
            );
        }

        let set_interface = list(vec![tuple(vec![atom_term("multicast_if"), int(index)])]);
        assert!(is_ok(
            &try_udp_setopts(&socket_term, &set_interface)
                .expect("interface BIF result")
                .expect("UDP option result")
        ));
        assert_eq!(
            try_raw_getsockopt(&resource, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF, 4,),
            Some(vec![0, 0, 0, 0]),
            "pinned inet_drv byte-swaps the classic interface index and suppresses the host error"
        );

        let _ = bif_udp_close_1_inner(socket_term);
    }

    #[test]
    fn multicast_if_loopback_succeeds_or_returns_error() {
        // Setting multicast_if to 127.0.0.1 on the loopback is valid on most
        // Linux kernels. The test just verifies we do not raise an exception and
        // the return value is either ok (success) or {error, _} (kernel rejects
        // it on this interface) -- both are valid, not a panic.
        let rt = rt();
        let _g = rt.enter();

        let open_result = bif_udp_open_1_inner(int(0)).expect("open");
        assert!(is_ok(&open_result));
        let socket_term = rref_of(&open_result);

        let opts = list(vec![tuple(vec![
            atom_term("multicast_if"),
            tuple(vec![int(127), int(0), int(0), int(1)]),
        ])]);
        let result = crate::udp::try_udp_setopts(&socket_term, &opts)
            .expect("try_udp_setopts must not raise")
            .expect("must return Some (UDP socket)");

        // Accept both ok and {error, _} -- kernel-specific behaviour.
        match result.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok", "unexpected atom: {result:?}"),
            ReprView::Tuple(elems) if elems.len() == 2 => {
                // {error, _} is fine -- kernel may reject setting multicast_if on loopback
            }
            _ => panic!("expected ok or {{error, _}}: {result:?}"),
        }

        let _ = bif_udp_close_1_inner(socket_term);
    }

    #[test]
    fn multicast_if_ipv6_addr_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let open_result = bif_udp_open_1_inner(int(0)).expect("open");
        let socket_term = rref_of(&open_result);

        // IPv6 address is rejected (no interface index available).
        let opts = list(vec![tuple(vec![
            atom_term("multicast_if"),
            // ::1 as an 8-tuple of zeros except last segment = 1
            tuple(vec![
                int(0),
                int(0),
                int(0),
                int(0),
                int(0),
                int(0),
                int(0),
                int(1),
            ]),
        ])]);
        let result = crate::udp::try_udp_setopts(&socket_term, &opts)
            .expect("try_udp_setopts must not raise")
            .expect("must return Some");

        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "IPv6 multicast_if must return error: {result:?}"
                );
            }
            _ => panic!("expected {{error, einval}}: {result:?}"),
        }

        let _ = bif_udp_close_1_inner(socket_term);
    }

    // -----------------------------------------------------------------------
    // UDP owner-EOL sweep
    // -----------------------------------------------------------------------

    #[test]
    fn close_owned_udp_removes_socket_from_table() {
        let rt = rt();
        let _g = rt.enter();

        // Create a fake owner pid.
        let node: erly_symbols::Atom = "nonode@nohost".parse().expect("atom");
        let pid_inner = erly_symbols::Pid::new(node, 99, 0, 0);
        let owner_pid = dreamvm_term::Pid::external(pid_inner);

        // Open a socket and transfer ownership to the fake pid.
        let open_result = bif_udp_open_1_inner(int(0)).expect("open");
        assert!(is_ok(&open_result));
        let socket_term = rref_of(&open_result);
        let pid_term = Term::pid(owner_pid.clone());

        bif_udp_controlling_process_2_inner(socket_term.clone(), pid_term)
            .expect("controlling_process must not raise");

        // Verify the socket is in the table.
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected resource"),
        };
        assert!(
            lookup_udp(&rref).is_some(),
            "socket must be in table before sweep"
        );

        // Trigger the owner-EOL sweep.
        let handle = rt.handle().clone();
        let registry = current_or_standalone_udp_registry();
        assert!(
            registry.has_resources_owned_by(&owner_pid),
            "the socket must make its owner cohort nonempty"
        );
        let closed = close_owned_udp_for_owner(&registry, &owner_pid, &handle);
        assert_eq!(closed, 1, "sweep must close exactly 1 socket");
        assert!(
            !registry.has_resources_owned_by(&owner_pid),
            "the owner cohort must be empty after exact retirement"
        );

        // After the sweep the socket must no longer be in the table.
        assert!(
            lookup_udp(&rref).is_none(),
            "socket must be removed from table after owner-EOL sweep"
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_udp_owner_close_queues_compound_monitor_reason() {
        let rt = rt();
        let _g = rt.enter();
        let monitor_registry = crate::monitor::current_or_standalone_monitor_registry();
        let owner = monitor_registry
            .identity_domain()
            .mint_pid(65_001, 0)
            .expect("local owner");
        let observer = monitor_registry
            .identity_domain()
            .mint_pid(65_002, 0)
            .expect("local observer");
        let socket = rref_of(&bif_udp_open_1_inner(int(0)).expect("open selected UDP"));
        bif_udp_controlling_process_2_inner(socket.clone(), Term::pid(owner.clone()))
            .expect("install selected owner");
        let ReprView::Resource(resource) = socket.view() else {
            panic!("UDP socket is a resource")
        };
        let key = resource.as_ptr() as usize;
        let mref = Term::reference(
            monitor_registry
                .identity_domain()
                .mint_ref([65_003, 0, 0])
                .expect("local monitor reference"),
        );
        assert!(monitor_registry.register(
            key,
            &socket,
            &mref,
            observer.clone(),
            Arc::new(dreamvm_resources::NativeMessageInbox::new()),
            socket_delivery::waker(),
        ));
        let (reason, domain) = crate::owned_reason_test_support::compound_reason();
        let registry = current_or_standalone_udp_registry();

        assert_eq!(
            close_owned_udp_for_owner_with_owned_reason(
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
        assert_eq!(down.socket.as_ptr(), resource.as_ptr());
        crate::owned_reason_test_support::assert_compound_reason(&domain, down.reason);
    }

    #[test]
    fn close_owned_udp_does_not_close_other_owners() {
        let rt = rt();
        let _g = rt.enter();

        // Two sockets owned by different pids.
        let mk_pid = |n: u32| {
            let node: erly_symbols::Atom = "nonode@nohost".parse().expect("atom");
            let inner = erly_symbols::Pid::new(node, n, 0, 0);
            dreamvm_term::Pid::external(inner)
        };
        let owner_a = mk_pid(200);
        let owner_b = mk_pid(201);

        let open_a = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let open_b = rref_of(&bif_udp_open_1_inner(int(0)).expect("open b"));

        bif_udp_controlling_process_2_inner(open_a.clone(), Term::pid(owner_a.clone())).unwrap();
        bif_udp_controlling_process_2_inner(open_b.clone(), Term::pid(owner_b.clone())).unwrap();

        let handle = rt.handle().clone();
        let registry = current_or_standalone_udp_registry();
        let closed = close_owned_udp_for_owner(&registry, &owner_a, &handle);
        assert_eq!(closed, 1, "only owner_a's socket must be closed");

        let rref_b = match open_b.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!(),
        };
        assert!(
            lookup_udp(&rref_b).is_some(),
            "owner_b's socket must still be live"
        );

        // Clean up.
        let _ = bif_udp_close_1_inner(open_b);
    }

    #[test]
    fn two_vm_udp_registries_isolate_same_nonode_pid_and_recreation() {
        let rt = rt();
        let _runtime = rt.enter();
        let vm_a = Arc::new(UdpRegistry::new());
        let vm_b = Arc::new(UdpRegistry::new());
        let node: erly_symbols::Atom = "nonode@nohost".parse().expect("atom");
        let owner = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0));

        set_current_udp_registry(Arc::clone(&vm_a));
        let socket_a = rref_of(&bif_udp_open_1_inner(int(0)).expect("VM A open"));
        bif_udp_controlling_process_2_inner(socket_a.clone(), Term::pid(owner.clone()))
            .expect("VM A owner");
        let ref_a = match socket_a.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("VM A must return a resource"),
        };

        set_current_udp_registry(Arc::clone(&vm_b));
        assert!(
            lookup_udp(&ref_a).is_none(),
            "VM B must not resolve VM A's socket"
        );
        let socket_b = rref_of(&bif_udp_open_1_inner(int(0)).expect("VM B open"));
        bif_udp_controlling_process_2_inner(socket_b.clone(), Term::pid(owner.clone()))
            .expect("VM B owner");
        let ref_b = match socket_b.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("VM B must return a resource"),
        };

        set_current_udp_registry(Arc::clone(&vm_a));
        assert!(lookup_udp(&ref_a).is_some());
        assert!(lookup_udp(&ref_b).is_none());
        assert_eq!(close_owned_udp_for_owner(&vm_a, &owner, rt.handle()), 1);

        set_current_udp_registry(Arc::clone(&vm_b));
        assert!(lookup_udp(&ref_a).is_none());
        assert!(lookup_udp(&ref_b).is_some());

        clear_current_udp_registry();
        drop(vm_a);
        let recreated_a = Arc::new(UdpRegistry::new());
        set_current_udp_registry(recreated_a);
        assert!(lookup_udp(&ref_a).is_none());
        assert!(lookup_udp(&ref_b).is_none());

        assert_eq!(close_owned_udp_for_owner(&vm_b, &owner, rt.handle()), 1);
        clear_current_udp_registry();
    }

    #[test]
    fn worker_peer_update_uses_the_captured_udp_resource() {
        let rt = rt();
        let _runtime = rt.enter();
        let registry = Arc::new(UdpRegistry::new());
        set_current_udp_registry(Arc::clone(&registry));
        let socket = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));
        let resource_ref = match socket.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("open must return a resource"),
        };
        let resource = lookup_udp(&resource_ref).expect("resource registered in owning VM");
        let peer = Endpoint::Inet(SocketAddr::from(([127, 0, 0, 1], 4242)));

        clear_current_udp_registry();
        rt.block_on(async move {
            tokio::spawn(async move { set_connected_peer(&resource, Some(peer)) })
                .await
                .expect("worker task");
        });

        set_current_udp_registry(registry);
        let connected = lookup_udp(&resource_ref)
            .expect("resource remains in owning VM")
            .with_value(UdpSocketState::connected_peer)
            .expect("typed UDP resource");
        assert!(
            matches!(connected, Some(Endpoint::Inet(addr)) if addr == SocketAddr::from(([127, 0, 0, 1], 4242))),
            "the worker task updated the captured resource, got {connected:?}"
        );
        let _ = bif_udp_close_1_inner(socket);
        clear_current_udp_registry();
    }

    // -----------------------------------------------------------------------
    // Closed-socket strictness: setopts/getopts on a closed UDP socket
    //
    // OTP 29.0.5 probe:
    //   {ok,U}=gen_udp:open(0,[]), gen_udp:close(U),
    //   inet:setopts(U,[{active,true}]) -> {error,einval}
    //   inet:getopts(U,[active])       -> {error,einval}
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

    /// `inet:setopts/2` on a closed UDP socket returns `{error, einval}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,U}=gen_udp:open(0,[]), gen_udp:close(U),
    ///   inet:setopts(U,[{active,true}]) -> {error,einval}
    #[test]
    fn setopts_on_closed_udp_socket_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let open_result = bif_udp_open_1_inner(int(0)).expect("open must succeed");
        let socket_term = rref_of(&open_result);

        // Close the UDP socket.
        let _ = bif_udp_close_1_inner(socket_term.clone()).expect("close must not raise");

        // setopts on the now-closed UDP socket must return {error, einval}.
        let opts = list(vec![tuple(vec![atom_term("active"), atom_term("true")])]);
        let r = crate::tcp::bif_setopts_2_inner(socket_term.clone(), opts)
            .expect("setopts must not raise");
        assert_is_einval(&r, "setopts on closed UDP socket");
    }

    /// `inet:getopts/2` on a closed UDP socket returns `{error, einval}`.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,U}=gen_udp:open(0,[]), gen_udp:close(U),
    ///   inet:getopts(U,[active]) -> {error,einval}
    #[test]
    fn getopts_on_closed_udp_socket_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let open_result = bif_udp_open_1_inner(int(0)).expect("open must succeed");
        let socket_term = rref_of(&open_result);

        // Close the UDP socket.
        let _ = bif_udp_close_1_inner(socket_term.clone()).expect("close must not raise");

        // getopts on the now-closed UDP socket must return {error, einval}.
        let names = list(vec![atom_term("active")]);
        let r =
            crate::tcp::bif_getopts_2_inner(socket_term, names).expect("getopts must not raise");
        assert_is_einval(&r, "getopts on closed UDP socket");
    }

    /// Assert `t` is `{error, Reason}` and return the reason atom name.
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

    /// Bind an ephemeral loopback UDP socket and wrap it in a resource state,
    /// for the tests that drive [`udp_recv`] / [`udp_socket_close`] directly
    /// rather than through the BIF and registry layers.
    fn loopback_udp_state() -> UdpSocketState {
        let socket = rt()
            .block_on(async {
                UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await
            })
            .expect("bind ephemeral udp socket");
        UdpSocketState::with_mode(
            DatagramSocket::Inet(socket),
            None,
            true,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
    }

    /// Closing a UDP socket must end EVERY `gen_udp:recv/2` already parked on
    /// it, with `{error, closed}` (oracle: `{error,closed}`).
    ///
    /// The close-then-recv order is the easy half, and the registry walk in
    /// `bif_udp_recv_2` already covered it. The half that matters is
    /// recv-then-close, because `udp_recv` clones the socket `Arc` out of the
    /// resource before awaiting: the clone keeps the descriptor alive, so
    /// without an explicit wakeup the receive parks forever on an fd no BEAM
    /// process can reach any more, and `gen_udp:close/1` from another process
    /// never ends it.
    ///
    /// TWO parked receives, not one, because that is what pins the wakeup as a
    /// broadcast. `udp_socket_close` used `notify_one`, which was adequate only
    /// while the active-mode reader was the sole waiter; with the passive path
    /// waiting too, a single-waiter wakeup leaves the other receive hung.
    #[test]
    fn closing_a_udp_socket_ends_every_recv_already_parked_on_it() {
        let rt = rt();
        let state = loopback_udp_state();
        let inner = state.clone_inner();

        let parked: Vec<_> = (0..2)
            .map(|_| {
                let inner = inner.clone();
                rt.spawn(async move { udp_recv(&inner, None).await.map(|_| ()) })
            })
            .collect();
        // Let both receives reach their park before the close lands.
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        udp_socket_close(&inner);

        for (index, task) in parked.into_iter().enumerate() {
            let outcome = rt
                .block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(5), task).await
                })
                .unwrap_or_else(|_| {
                    panic!("parked recv {index} must not survive its socket's close")
                })
                .expect("the recv task must not panic");
            let error = outcome.expect_err("a closed socket cannot yield a datagram");
            assert_eq!(
                error_reason_atom(&udp_recv_io_to_term(Err(error), true)),
                "closed",
                "recv {index}, ended by its socket's close, reports `closed` as OTP's does"
            );
        }
    }

    /// A receive that arms *after* the close notification has already fired
    /// must still report `closed` rather than park.
    ///
    /// `notify_waiters` reaches only waiters already registered and stores no
    /// permit for later ones, so the broadcast alone is not enough: the closed
    /// state has to be durable and read after arming. This is the arm-order
    /// half of that pair, exercised below the registry so the registry's own
    /// "the handle is gone" answer cannot stand in for it.
    #[test]
    fn a_recv_arriving_after_the_close_reports_closed_rather_than_parking() {
        let rt = rt();
        let state = loopback_udp_state();
        let inner = state.clone_inner();

        udp_socket_close(&inner);

        let outcome = rt
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), udp_recv(&inner, None))
                    .await
            })
            .expect("a recv on an already-closed socket must not park");
        let error = outcome.expect_err("a closed socket cannot yield a datagram");
        assert_eq!(
            error_reason_atom(&udp_recv_io_to_term(Err(error), true)),
            "closed"
        );
    }

    #[test]
    fn unsupported_socket_operations_map_to_einval() {
        let error = std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "ancillary I/O is unavailable",
        );
        assert!(
            matches!(io_error_term(&error).view(), ReprView::Atom(atom) if atom.atom().as_str() == "einval")
        );
    }

    /// A closed UDP socket reports its inspection BIFs as `{error, einval}` and
    /// its data-path BIFs as `{error, closed}` -- never a raised `badarg`. OTP
    /// keeps the closed term valid (`is_port/1`-true) and the wrappers surface an
    /// error value. OTP 29.0.5 differential.
    ///
    /// OTP probe:
    ///   {ok,U}=gen_udp:open(0,[]), gen_udp:close(U),
    ///   inet:sockname(U)  -> {error,einval}
    ///   inet:peername(U)  -> {error,einval}
    ///   inet:port(U)      -> {error,einval}
    ///   gen_udp:recv(U,0) -> {error,closed}
    ///   gen_udp:send(U,{127,0,0,1},1,<<>>) -> {error,closed}
    #[test]
    fn closed_udp_socket_queries_return_error_values_not_badarg() {
        let rt = rt();
        let _g = rt.enter();
        let open_result = bif_udp_open_1_inner(int(0)).expect("open must succeed");
        let sock = rref_of(&open_result);

        let _ = bif_udp_close_1_inner(sock.clone()).expect("close must not raise");

        // Inspection BIFs (routed through inet.rs) -> {error, einval}.
        assert_is_einval(
            &crate::tcp::bif_sockname_1_inner(sock.clone()).expect("sockname must not raise"),
            "sockname on closed UDP socket",
        );
        assert_is_einval(
            &crate::tcp::bif_peername_1_inner(sock.clone()).expect("peername must not raise"),
            "peername on closed UDP socket",
        );
        assert_is_einval(
            &crate::tcp::bif_port_1_inner(sock.clone()).expect("port must not raise"),
            "port on closed UDP socket",
        );

        // Data-path BIFs -> {error, closed}.
        let rcv = term_of(bif_udp_recv_2_inner(sock.clone(), int(0)).expect("recv must not raise"));
        assert_eq!(error_reason_atom(&rcv), "closed");
        let ip = tuple(vec![int(127), int(0), int(0), int(1)]);
        let snd = term_of(
            bif_udp_send_4_inner(sock.clone(), ip, int(1), binary(b""))
                .expect("send must not raise"),
        );
        assert_eq!(error_reason_atom(&snd), "closed");
    }

    /// A *live* (unconnected) UDP socket has no peer: `inet:peername` is
    /// `{error, enotconn}`, not a raised `badarg`. `gen_udp:open` never connects
    /// the socket, so this is the always-applicable case. OTP 29.0.5 differential.
    #[test]
    fn live_udp_socket_peername_returns_enotconn() {
        let rt = rt();
        let _g = rt.enter();
        let open_result = bif_udp_open_1_inner(int(0)).expect("open must succeed");
        let sock = rref_of(&open_result);

        let pn = crate::tcp::bif_peername_1_inner(sock.clone()).expect("peername must not raise");
        assert_eq!(error_reason_atom(&pn), "enotconn");

        // sockname on a live UDP socket still returns {ok, {Addr, Port}}.
        let sn = crate::tcp::bif_sockname_1_inner(sock.clone()).expect("sockname must not raise");
        assert!(is_ok(&sn), "live UDP sockname must be ok, got {sn:?}");

        let _ = bif_udp_close_1_inner(sock);
    }

    /// `inet:gethostbyname/3` is the *exported* arity-3 form (`inet.erl:2582`)
    /// that `net_adm:names/0` -> `erl_epmd:getepmdbyname/2` reaches. Its *local*
    /// call to `gethostbyname_tm/3` does NOT hit the BIF intercept (only a
    /// cross-module `call_ext` does), so before this BIF was registered the
    /// `names/0` path crashed `{could_not_start_server,inet_gethost_native}`.
    /// It behaves identically to `gethostbyname_tm/3`: a literal IP resolves,
    /// a bad family is `{error,einval}` (a VALUE, not a raised `badarg`). OTP
    /// 29.0.5: `inet:gethostbyname("127.0.0.1", inet, infinity)` =>
    /// `{ok,{hostent,"127.0.0.1",[],inet,4,[{127,0,0,1}]}}`;
    /// `inet:gethostbyname("127.0.0.1", any, infinity)` => `{error,einval}`.
    #[test]
    fn gethostbyname_3_resolves_literal_ip_and_einvals_bad_family() {
        let rt = rt();
        let _g = rt.enter();
        let inf = Term::atom(erly_symbols::Atom::from_utf8(b"infinity").unwrap());

        let ok = term_of(
            bif_gethostbyname_3_inner(
                Term::binary(b"127.0.0.1".to_vec()),
                Term::atom(erly_symbols::Atom::from_utf8(b"inet").unwrap()),
                inf.clone(),
            )
            .expect("must not raise"),
        );
        let hostent = match ok.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert!(
                    matches!(outer[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "expected ok, got {ok:?}"
                );
                outer[1].clone()
            }
            _ => panic!("expected {{ok, Hostent}}: {ok:?}"),
        };
        let h_name = match hostent.view() {
            ReprView::Tuple(elems) if elems.len() == 6 => elems[1].clone(),
            _ => panic!("expected 6-field hostent: {hostent:?}"),
        };
        assert_eq!(
            list_to_string(&h_name).expect("h_name char list"),
            "127.0.0.1"
        );

        // Bad family -> {error, einval} (value, not raised), mirroring _tm/3.
        for fam in ["any", "frobnicate"] {
            let bad = term_of(
                bif_gethostbyname_3_inner(
                    Term::binary(b"127.0.0.1".to_vec()),
                    Term::atom(erly_symbols::Atom::from_utf8(fam.as_bytes()).unwrap()),
                    inf.clone(),
                )
                .expect("must not raise"),
            );
            match bad.view() {
                ReprView::Tuple(elems) if elems.len() == 2 => {
                    assert!(
                        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                        "bad family {fam} must be error: {bad:?}"
                    );
                    assert!(
                        matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "einval"),
                        "bad family {fam} must be einval: {bad:?}"
                    );
                }
                _ => panic!("expected {{error, einval}} for family {fam}: {bad:?}"),
            }
        }
    }

    // -----------------------------------------------------------------------
    // gen_udp sweep (2026-06): mode / connect / send-2 / send-5 / active recv
    // -----------------------------------------------------------------------

    /// Decode a proper charlist term to bytes, or `None` if it is not one.
    fn charlist_bytes(t: &Term) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return Some(out),
                ReprView::Cons(h, tl) => {
                    match h.view() {
                        ReprView::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
                        _ => return None,
                    }
                    cur = tl.clone();
                }
                _ => return None,
            }
        }
    }

    /// Open a passive UDP socket in `{mode, list}` and recv -- the `Data`
    /// element must be a charlist, not a binary. OTP 29.0.5 differential:
    /// `gen_udp:recv(S, 0)` on a `[list, {active,false}]` socket returns
    /// `{ok, {{127,0,0,1}, P, "hello"}}`.
    #[test]
    fn udp_recv_list_mode_returns_charlist() {
        let rt = rt();
        let _g = rt.enter();

        let recv_sock = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("list"), bin_false_active()]))
                .expect("open list-mode receiver"),
        );
        let sender = rref_of(&bif_udp_open_1_inner(int(0)).expect("open sender"));

        let recv_port: u16 = {
            let rref = match recv_sock.view() {
                ReprView::Resource(r) => r.clone(),
                _ => panic!(),
            };
            lookup_udp(&rref)
                .unwrap()
                .with_value(|us| us.clone_inner().local_addr.unwrap().port())
                .unwrap()
        };

        let dest = tuple(vec![
            tuple(vec![int(127), int(0), int(0), int(1)]),
            int(recv_port as i64),
        ]);
        let send_result =
            term_of(bif_udp_send_3_inner(sender.clone(), dest, binary(b"hello")).expect("send"));
        assert!(is_ok(&send_result), "{send_result:?}");

        let recv_result = term_of(bif_udp_recv_2_inner(recv_sock.clone(), int(0)).expect("recv"));
        match recv_result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => match outer[1].view() {
                ReprView::Tuple(inner) if inner.len() == 3 => {
                    let data = charlist_bytes(&inner[2]).unwrap_or_else(|| {
                        panic!("list mode must yield a charlist: {recv_result:?}")
                    });
                    assert_eq!(
                        data, b"hello",
                        "list-mode recv data is the charlist \"hello\""
                    );
                }
                _ => panic!("expected 3-tuple inner: {recv_result:?}"),
            },
            _ => panic!("expected {{ok, _}}: {recv_result:?}"),
        }

        let _ = bif_udp_close_1_inner(recv_sock);
        let _ = bif_udp_close_1_inner(sender);
    }

    /// `inet:setopts({mode, binary|list})` switches the live mode and
    /// `getopts([mode])` reports it. OTP 29.0.5: a `[list]` socket reports
    /// `{mode, list}`; after `setopts([{mode, binary}])` it reports
    /// `{mode, binary}`.
    #[test]
    fn udp_getopts_mode_round_trips_through_setopts() {
        let rt = rt();
        let _g = rt.enter();

        let sock = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("list"), bin_false_active()]))
                .expect("open"),
        );

        let mode_of = |sock: &Term| -> String {
            let got = crate::tcp::bif_getopts_2_inner(sock.clone(), list(vec![atom_term("mode")]))
                .expect("getopts");
            // {ok, [{mode, V}]}
            match got.view() {
                ReprView::Tuple(outer) if outer.len() == 2 => match outer[1].view() {
                    ReprView::Cons(h, _) => match h.view() {
                        ReprView::Tuple(pair) if pair.len() == 2 => match pair[1].view() {
                            ReprView::Atom(a) => a.atom().as_str().to_string(),
                            _ => panic!("mode value not an atom: {got:?}"),
                        },
                        _ => panic!("expected {{mode, _}}: {got:?}"),
                    },
                    _ => panic!("expected non-empty opt list: {got:?}"),
                },
                _ => panic!("expected {{ok, _}}: {got:?}"),
            }
        };

        assert_eq!(mode_of(&sock), "list", "opened in list mode");

        let set = crate::tcp::bif_setopts_2_inner(
            sock.clone(),
            list(vec![tuple(vec![atom_term("mode"), atom_term("binary")])]),
        )
        .expect("setopts");
        assert!(is_ok(&set), "setopts mode must be ok: {set:?}");
        assert_eq!(mode_of(&sock), "binary", "after setopts({{mode, binary}})");

        let _ = bif_udp_close_1_inner(sock);
    }

    /// `gen_udp:connect/3` fixes a default peer, then `gen_udp:send/2` targets
    /// it. OTP 29.0.5: connect ok, send/2 ok, the connected peer receives.
    #[test]
    fn udp_connect_then_send2_round_trip() {
        let rt = rt();
        let _g = rt.enter();

        let a = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let b = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open b"),
        );

        let b_port: u16 = {
            let rref = match b.view() {
                ReprView::Resource(r) => r.clone(),
                _ => panic!(),
            };
            lookup_udp(&rref)
                .unwrap()
                .with_value(|us| us.clone_inner().local_addr.unwrap().port())
                .unwrap()
        };

        let ip = tuple(vec![int(127), int(0), int(0), int(1)]);
        let conn = term_of(
            bif_udp_connect_3_inner(a.clone(), ip, int(b_port as i64))
                .expect("connect must not raise"),
        );
        assert!(is_ok(&conn), "connect/3 must be ok: {conn:?}");

        let snd = term_of(bif_udp_send_2_inner(a.clone(), binary(b"linked")).expect("send/2"));
        assert!(
            is_ok(&snd),
            "send/2 on a connected socket must be ok: {snd:?}"
        );

        let recv = term_of(bif_udp_recv_2_inner(b.clone(), int(0)).expect("recv"));
        if let ReprView::Tuple(outer) = recv.view()
            && let ReprView::Tuple(inner) = outer[1].view()
        {
            match inner[2].view() {
                ReprView::Binary(d) => assert_eq!(d, b"linked"),
                _ => panic!("expected binary, got {:?}", inner[2]),
            }
        } else {
            panic!("expected {{ok, {{IP, Port, Data}}}}: {recv:?}");
        }

        let _ = bif_udp_close_1_inner(a);
        let _ = bif_udp_close_1_inner(b);
    }

    /// A connected UDP socket receives the host's asynchronous refusal instead
    /// of waiting until the BEAM receive deadline. `inet_res` relies on this to
    /// return `{error, econnrefused}` for a dead local nameserver.
    #[test]
    fn udp_connected_receive_preserves_connection_refused() {
        let rt = rt();
        let _g = rt.enter();

        let closed = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("reserve a local UDP port");
        let closed_port = closed.local_addr().expect("reserved address").port();
        drop(closed);

        let socket = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open passive UDP socket"),
        );
        let loopback = tuple(vec![int(127), int(0), int(0), int(1)]);
        let connected = term_of(
            bif_udp_connect_3_inner(socket.clone(), loopback, int(i64::from(closed_port)))
                .expect("connect is a value"),
        );
        assert!(is_ok(&connected), "UDP connect must succeed: {connected:?}");
        let sent = term_of(
            bif_udp_send_2_inner(socket.clone(), binary(b"query")).expect("send is a value"),
        );
        assert!(is_ok(&sent), "UDP send must succeed: {sent:?}");

        let received = term_of(
            bif_udp_recv_3_inner(socket.clone(), int(0), int(500)).expect("recv is a value"),
        );
        assert_eq!(
            error_reason_atom(&received),
            "econnrefused",
            "host refusal must win over the receive deadline: {received:?}"
        );

        let _ = bif_udp_close_1_inner(socket);
    }

    /// `gen_udp:send/2` on an unconnected socket is `{error, einval}`. OTP's
    /// driver rejects an addressless send on an unconnected UDP socket.
    #[test]
    fn udp_send2_unconnected_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        let a = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));
        let snd = term_of(bif_udp_send_2_inner(a.clone(), binary(b"x")).expect("send/2"));
        assert_eq!(
            error_reason_atom(&snd),
            "einval",
            "send/2 on an unconnected socket is einval: {snd:?}"
        );

        let _ = bif_udp_close_1_inner(a);
    }

    /// `inet:sockname/1` reads `getsockname(2)`, so a wildcard-bound socket
    /// exposes the source address selected by a later connect rather than the
    /// bind-time wildcard cached by the resource.
    #[test]
    fn udp_sockname_reads_route_selected_live_address() {
        let rt = rt();
        let _g = rt.enter();

        let socket = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open passive UDP socket"),
        );
        let rref = match socket.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("UDP open did not return a resource"),
        };
        let Endpoint::Inet(before) = try_udp_local_addr(&rref).expect("initial sockname") else {
            panic!("expected an inet endpoint");
        };
        assert!(before.ip().is_unspecified(), "initial bind is wildcard");

        let connected = term_of(
            bif_udp_connect_3_inner(
                socket.clone(),
                tuple(vec![int(127), int(0), int(0), int(1)]),
                int(53),
            )
            .expect("connect is a value"),
        );
        assert!(
            is_ok(&connected),
            "loopback connect must succeed: {connected:?}"
        );

        let Endpoint::Inet(after) = try_udp_local_addr(&rref).expect("connected sockname") else {
            panic!("expected an inet endpoint");
        };
        assert_eq!(after.ip(), std::net::Ipv4Addr::LOCALHOST);
        assert_eq!(
            after.port(),
            before.port(),
            "connect must retain the bound port"
        );

        let _ = bif_udp_close_1_inner(socket);
    }

    /// OTP saves a failed reconnect's errno, disassociates the descriptor, and
    /// clears its logical peer. Broadcast without `SO_BROADCAST` is a stable
    /// Linux connect failure that exercises all three observations.
    #[cfg(target_os = "linux")]
    #[test]
    fn udp_failed_reconnect_clears_peer_and_connected_send_state() {
        let rt = rt();
        let _g = rt.enter();

        // Reopen an OS-selected port explicitly. Linux may assign a new
        // ephemeral port after AF_UNSPEC disassociation when the socket was
        // originally bound with port zero; OTP's own reconnect regression
        // fixes the port the same way before checking route changes.
        let probe = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
            .expect("select a fixed UDP port");
        let fixed_port = probe.local_addr().expect("probe address").port();
        drop(probe);
        let socket = rref_of(
            &bif_udp_open_2_inner(
                int(i64::from(fixed_port)),
                list(vec![atom_term("binary"), bin_false_active()]),
            )
            .expect("open passive UDP socket"),
        );
        let rref = match socket.view() {
            ReprView::Resource(resource) => resource.clone(),
            _ => panic!("UDP open did not return a resource"),
        };
        let Endpoint::Inet(initial) = try_udp_local_addr(&rref).expect("initial sockname") else {
            panic!("expected an inet endpoint");
        };
        let local = tuple(vec![int(127), int(0), int(0), int(1)]);
        let connected = term_of(
            bif_udp_connect_3_inner(socket.clone(), local, int(53)).expect("connect is a value"),
        );
        assert!(
            is_ok(&connected),
            "initial connect must succeed: {connected:?}"
        );

        let broadcast = tuple(vec![int(255), int(255), int(255), int(255)]);
        let failed = term_of(
            bif_udp_connect_3_inner(socket.clone(), broadcast, int(53))
                .expect("failed connect is a value"),
        );
        assert_eq!(error_reason_atom(&failed), "eacces", "saved connect errno");
        assert!(
            try_udp_peer_addr(&rref).is_none(),
            "failed connect clears peer"
        );
        let Endpoint::Inet(after) = try_udp_local_addr(&rref).expect("failed sockname") else {
            panic!("expected an inet endpoint");
        };
        assert!(after.ip().is_unspecified(), "failed connect disassociates");
        assert_eq!(after.port(), initial.port(), "explicit bind remains stable");

        let sent = term_of(
            bif_udp_send_2_inner(socket.clone(), binary(b"unconnected"))
                .expect("send/2 is a value"),
        );
        assert_eq!(error_reason_atom(&sent), "einval");

        let _ = bif_udp_close_1_inner(socket);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_reconnect_endpoint_snapshot_stays_old_until_one_publication() {
        rt().block_on(async {
            let inner = reconnect_test_inner(SocketAddr::from(([0, 0, 0, 0], 0))).await;
            let old_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind old reconnect peer");
            let new_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind new reconnect peer");
            let old_peer = Endpoint::Inet(old_receiver.local_addr().expect("old peer address"));
            let new_peer = Endpoint::Inet(new_receiver.local_addr().expect("new peer address"));

            reconnect_test_connect_and_publish(&inner, old_peer.clone()).await;
            let old_publication = reconnect_test_publication(&inner);
            let Endpoint::Inet(old_local) = old_publication.1.clone().expect("published old local")
            else {
                panic!("old publication must be inet");
            };
            reconnect_test_assert_endpoint(
                &old_publication.0,
                &Some(old_peer.clone()),
                "initial peer publication",
            );
            assert_eq!(old_local.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

            let _serial = inner.reconnect.serial.lock().await;
            let mut transition = inner.begin_reconnect();
            inner.wait_active_reader_quiescent().await;
            let io_guard = inner.reconnect.io_gate.write().await;
            let socket_guard = inner.socket.lock().await;
            let socket = socket_guard.as_ref().expect("live reconnect socket");
            crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref())
                .expect("disconnect old UDP peer");

            let Endpoint::Inet(transient_local) =
                socket.local_endpoint().expect("transient kernel sockname")
            else {
                panic!("transient local endpoint must be inet");
            };
            assert!(
                transient_local.ip().is_unspecified(),
                "AF_UNSPEC exposes a transient wildcard at the kernel"
            );
            reconnect_test_assert_endpoint(
                &reconnect_test_publication(&inner).0,
                &Some(old_peer.clone()),
                "peername must retain the old publication",
            );
            reconnect_test_assert_endpoint(
                &inner.observed_local_endpoint(),
                &Some(Endpoint::Inet(old_local)),
                "sockname must not expose the transient wildcard",
            );

            socket
                .connect(&new_peer)
                .await
                .expect("connect new UDP peer");
            reconnect_test_assert_endpoint(
                &reconnect_test_publication(&inner).0,
                &Some(old_peer),
                "kernel success must remain unpublished until the pair commit",
            );
            transition.publish(Some(new_peer.clone()));
            let published = reconnect_test_publication(&inner);
            reconnect_test_assert_endpoint(
                &published.0,
                &Some(new_peer.clone()),
                "new peer publication",
            );
            reconnect_test_assert_endpoint(
                &published.1,
                &inner.sock_handle.local_endpoint(),
                "new local publication",
            );
            assert!(published.2, "reader remains paused through publication");

            drop(socket_guard);
            drop(io_guard);
            transition.rearm();
            let rearmed = reconnect_test_publication(&inner);
            reconnect_test_assert_endpoint(&rearmed.0, &Some(new_peer), "rearmed peer publication");
            reconnect_test_assert_endpoint(&rearmed.1, &published.1, "rearmed local publication");
            assert!(!rearmed.2);
            udp_socket_close(&inner);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_connected_send_orders_before_old_and_after_new_peer() {
        rt().block_on(async {
            let inner = reconnect_test_inner(SocketAddr::from(([127, 0, 0, 1], 0))).await;
            let old_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind old send peer");
            let new_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind new send peer");
            let old_peer = Endpoint::Inet(old_receiver.local_addr().expect("old send peer"));
            let new_peer = Endpoint::Inet(new_receiver.local_addr().expect("new send peer"));

            reconnect_test_connect_and_publish(&inner, old_peer).await;
            udp_send_connected(&inner, b"before".to_vec())
                .await
                .expect("send before reconnect");
            let mut before = [0u8; 16];
            let (before_len, _) = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                old_receiver.recv_from(&mut before),
            )
            .await
            .expect("old peer receive deadline")
            .expect("old peer receive");
            assert_eq!(&before[..before_len], b"before");
            let mut unexpected = [0u8; 16];
            assert!(
                new_receiver.try_recv_from(&mut unexpected).is_err(),
                "the pre-transition send cannot reach the new peer"
            );

            let _serial = inner.reconnect.serial.lock().await;
            let mut transition = inner.begin_reconnect();
            inner.wait_active_reader_quiescent().await;
            let io_guard = inner.reconnect.io_gate.write().await;
            let socket_guard = inner.socket.lock().await;
            let socket = socket_guard.as_ref().expect("live send reconnect socket");
            crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref())
                .expect("disconnect old send peer");
            socket
                .connect(&new_peer)
                .await
                .expect("connect new send peer");
            transition.publish(Some(new_peer.clone()));
            drop(socket_guard);
            drop(io_guard);
            transition.rearm();

            udp_send_connected(&inner, b"after".to_vec())
                .await
                .expect("send after reconnect");
            let mut after = [0u8; 16];
            let (after_len, _) = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                new_receiver.recv_from(&mut after),
            )
            .await
            .expect("new peer receive deadline")
            .expect("new peer receive");
            assert_eq!(&after[..after_len], b"after");
            assert!(
                old_receiver.try_recv_from(&mut unexpected).is_err(),
                "the post-transition send cannot reach the stale peer"
            );
            reconnect_test_assert_endpoint(
                &inner.connected_peer(),
                &Some(new_peer),
                "connected send publication",
            );
            udp_socket_close(&inner);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_active_reader_is_quiescent_through_af_unspec_transition() {
        let probe = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("select fixed active-reader port");
        let fixed_port = probe.local_addr().expect("active-reader port").port();
        drop(probe);

        rt().block_on(async {
            let inner =
                reconnect_test_inner(SocketAddr::from((Ipv4Addr::LOCALHOST, fixed_port))).await;
            let receiver = match inner
                .sock_handle
                .local_endpoint()
                .expect("receiver address")
            {
                Endpoint::Inet(address) => address,
                Endpoint::Unix(_) => panic!("active reconnect receiver must be inet"),
            };
            let old_sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind old active peer");
            let new_sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind new active peer");
            let third_sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind third active peer");
            let old_peer = Endpoint::Inet(old_sender.local_addr().expect("old active peer"));
            let new_address = new_sender.local_addr().expect("new active peer");
            let new_peer = Endpoint::Inet(new_address);

            reconnect_test_connect_and_publish(&inner, old_peer).await;
            let (tx, rx) = std::sync::mpsc::channel();
            inner.arm_budget(ActiveMode::True);
            let handle = tokio::runtime::Handle::current();
            spawn_udp_reader(inner.clone(), tx, socket_delivery::waker(), &handle);
            reconnect_test_wait_for_reader(&inner).await;

            let _serial = inner.reconnect.serial.lock().await;
            let mut transition = inner.begin_reconnect();
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                inner.wait_active_reader_quiescent(),
            )
            .await
            .expect("active reader pause acknowledgement");
            assert!(!reconnect_test_publication(&inner).3);
            let io_guard = inner.reconnect.io_gate.write().await;
            let socket_guard = inner.socket.lock().await;
            let socket = socket_guard.as_ref().expect("live active reconnect socket");
            crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref())
                .expect("disconnect active reader peer");

            third_sender
                .send_to(b"third", receiver)
                .await
                .expect("queue third-peer datagram during transition");
            assert!(
                matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
                "the paused active reader must consume and deliver nothing"
            );

            socket
                .connect(&new_peer)
                .await
                .expect("connect new active peer");
            transition.publish(Some(new_peer));
            drop(socket_guard);
            drop(io_guard);
            transition.rearm();
            new_sender
                .send_to(b"new", receiver)
                .await
                .expect("send post-reconnect datagram");

            match reconnect_test_next_message(&rx).await {
                socket_delivery::SocketMessage::Datagram {
                    from: DatagramFrom::Inet(from),
                    data,
                    ..
                } => {
                    assert_eq!(from, new_address);
                    assert_eq!(data, b"new");
                }
                other => panic!("unexpected active UDP delivery: {other:?}"),
            }
            assert!(
                matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
                "the third-peer transition datagram must not surface after rearm"
            );
            udp_socket_close(&inner);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_failed_reconnect_publishes_terminal_pair_only_at_commit() {
        let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .expect("select fixed failure-test port");
        let fixed_port = probe.local_addr().expect("failure-test port").port();
        drop(probe);

        rt().block_on(async {
            let inner =
                reconnect_test_inner(SocketAddr::from((Ipv4Addr::UNSPECIFIED, fixed_port))).await;
            let old_peer = Endpoint::Inet(SocketAddr::from((Ipv4Addr::LOCALHOST, 53)));
            reconnect_test_connect_and_publish(&inner, old_peer.clone()).await;
            let old_publication = reconnect_test_publication(&inner);
            let Endpoint::Inet(old_local) = old_publication.1.clone().expect("old failure local")
            else {
                panic!("old failure local must be inet");
            };
            reconnect_test_assert_endpoint(
                &old_publication.0,
                &Some(old_peer.clone()),
                "initial failure peer publication",
            );

            let _serial = inner.reconnect.serial.lock().await;
            let mut transition = inner.begin_reconnect();
            inner.wait_active_reader_quiescent().await;
            let io_guard = inner.reconnect.io_gate.write().await;
            let socket_guard = inner.socket.lock().await;
            let socket = socket_guard
                .as_ref()
                .expect("live failure reconnect socket");
            crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref())
                .expect("disconnect before failed reconnect");
            let broadcast = Endpoint::Inet(SocketAddr::from(([255, 255, 255, 255], 53)));
            let error = socket
                .connect(&broadcast)
                .await
                .expect_err("broadcast reconnect without SO_BROADCAST must fail");
            assert_eq!(error.raw_os_error(), Some(libc::EACCES));
            let _ = crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref());

            let Endpoint::Inet(live_terminal) =
                socket.local_endpoint().expect("terminal kernel sockname")
            else {
                panic!("terminal local must be inet");
            };
            assert!(live_terminal.ip().is_unspecified());
            assert_eq!(live_terminal.port(), fixed_port);
            reconnect_test_assert_endpoint(
                &reconnect_test_publication(&inner).0,
                &Some(old_peer),
                "failed syscall must not clear peer before commit",
            );
            reconnect_test_assert_endpoint(
                &inner.observed_local_endpoint(),
                &Some(Endpoint::Inet(old_local)),
                "failed syscall must not expose terminal wildcard before commit",
            );

            transition.publish(None);
            let published = reconnect_test_publication(&inner);
            assert!(published.0.is_none());
            reconnect_test_assert_endpoint(
                &published.1,
                &Some(Endpoint::Inet(live_terminal)),
                "terminal local publication",
            );
            assert!(published.2);
            drop(socket_guard);
            drop(io_guard);
            transition.rearm();
            let terminal = reconnect_test_publication(&inner);
            assert!(terminal.0.is_none());
            reconnect_test_assert_endpoint(
                &terminal.1,
                &published.1,
                "rearmed terminal local publication",
            );
            assert!(!terminal.2);
            udp_socket_close(&inner);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_close_wins_stalled_reconnect_without_terminal_publication() {
        rt().block_on(async {
            let inner = reconnect_test_inner(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await;
            let old_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind old close-race peer");
            let new_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind new close-race peer");
            let old_peer = Endpoint::Inet(old_receiver.local_addr().expect("old peer address"));
            let new_peer = Endpoint::Inet(new_receiver.local_addr().expect("new peer address"));
            reconnect_test_connect_and_publish(&inner, old_peer).await;
            let old_publication = reconnect_test_publication(&inner);

            let stall = inner.reconnect.io_gate.write().await;
            let reconnect = udp_reconnect_resolved(&inner, vec![new_peer]);
            let close = async {
                reconnect_test_wait_for_transition(&inner).await;
                let rearmed = inner.reconnect.changed.notified();
                tokio::pin!(rearmed);
                rearmed.as_mut().enable();
                udp_socket_close(&inner);
                drop(stall);
                tokio::time::timeout(std::time::Duration::from_secs(2), rearmed)
                    .await
                    .expect("canceled reconnect must rearm its reader");
            };
            let (reply, ()) = tokio::join!(reconnect, close);

            assert_eq!(error_reason_atom(&udp_trap_reply_to_term(reply)), "closed");
            let terminal = reconnect_test_publication(&inner);
            reconnect_test_assert_endpoint(
                &terminal.0,
                &old_publication.0,
                "close must retain the last peer publication",
            );
            reconnect_test_assert_endpoint(
                &terminal.1,
                &old_publication.1,
                "close must retain the last local publication",
            );
            assert!(!terminal.2, "close must not strand the transition");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_reconnect_transition_drop_after_af_unspec_recovers_terminal_snapshot() {
        let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .expect("select fixed transition-drop port");
        let fixed_port = probe.local_addr().expect("transition-drop port").port();
        drop(probe);

        rt().block_on(async {
            let inner =
                reconnect_test_inner(SocketAddr::from((Ipv4Addr::UNSPECIFIED, fixed_port))).await;
            let old_peer = Endpoint::Inet(SocketAddr::from((Ipv4Addr::LOCALHOST, 53)));
            reconnect_test_connect_and_publish(&inner, old_peer.clone()).await;

            let _serial = inner.reconnect.serial.lock().await;
            let transition = inner.begin_reconnect();
            inner.wait_active_reader_quiescent().await;
            let io_guard = inner.reconnect.io_gate.write().await;
            let socket_guard = inner.socket.lock().await;
            let socket = socket_guard.as_ref().expect("live transition-drop socket");
            crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref())
                .expect("disconnect transition-drop peer");
            reconnect_test_assert_endpoint(
                &reconnect_test_publication(&inner).0,
                &Some(old_peer),
                "AF_UNSPEC remains unpublished before transition drop",
            );

            let rearmed = inner.reconnect.changed.notified();
            tokio::pin!(rearmed);
            rearmed.as_mut().enable();
            drop(socket_guard);
            drop(io_guard);
            drop(transition);
            tokio::time::timeout(std::time::Duration::from_secs(2), rearmed)
                .await
                .expect("transition drop after AF_UNSPEC must rearm the reader");

            let terminal = reconnect_test_publication(&inner);
            assert!(terminal.0.is_none(), "AF_UNSPEC drop clears the peer");
            let Endpoint::Inet(local) = terminal.1.expect("terminal local publication") else {
                panic!("terminal local publication must be inet");
            };
            assert!(local.ip().is_unspecified());
            assert_eq!(local.port(), fixed_port);
            assert!(!terminal.2);
            udp_socket_close(&inner);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn udp_reconnect_transition_drop_after_kernel_success_recovers_new_snapshot() {
        rt().block_on(async {
            let inner = reconnect_test_inner(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await;
            let old_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind old transition-drop peer");
            let new_receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("bind new transition-drop peer");
            let old_peer = Endpoint::Inet(old_receiver.local_addr().expect("old peer address"));
            let new_peer = Endpoint::Inet(new_receiver.local_addr().expect("new peer address"));
            reconnect_test_connect_and_publish(&inner, old_peer.clone()).await;

            let _serial = inner.reconnect.serial.lock().await;
            let transition = inner.begin_reconnect();
            inner.wait_active_reader_quiescent().await;
            let io_guard = inner.reconnect.io_gate.write().await;
            let socket_guard = inner.socket.lock().await;
            let socket = socket_guard
                .as_ref()
                .expect("live successful transition-drop socket");
            crate::raw_sockopt::disconnect_datagram_peer(socket.as_ref())
                .expect("disconnect successful transition-drop peer");
            socket
                .connect(&new_peer)
                .await
                .expect("connect successful transition-drop peer");
            reconnect_test_assert_endpoint(
                &reconnect_test_publication(&inner).0,
                &Some(old_peer),
                "kernel success remains unpublished before transition drop",
            );

            let rearmed = inner.reconnect.changed.notified();
            tokio::pin!(rearmed);
            rearmed.as_mut().enable();
            drop(socket_guard);
            drop(io_guard);
            drop(transition);
            tokio::time::timeout(std::time::Duration::from_secs(2), rearmed)
                .await
                .expect("transition drop after success must rearm the reader");

            let terminal = reconnect_test_publication(&inner);
            reconnect_test_assert_endpoint(
                &terminal.0,
                &Some(new_peer),
                "transition drop recovers the kernel peer",
            );
            reconnect_test_assert_endpoint(
                &terminal.1,
                &inner.sock_handle.local_endpoint(),
                "transition drop recovers the kernel local endpoint",
            );
            assert!(!terminal.2);
            udp_socket_close(&inner);
        });
    }

    /// `gen_udp:send/5` with an empty `AncData` list equals `send/4`. OTP
    /// equates `send(S, Host, Port, [], Packet)` with `send/4`.
    #[test]
    fn udp_send5_empty_ancdata_equals_send4() {
        let rt = rt();
        let _g = rt.enter();

        let a = rref_of(&bif_udp_open_1_inner(int(0)).expect("open a"));
        let b = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open b"),
        );
        let b_port: u16 = {
            let rref = match b.view() {
                ReprView::Resource(r) => r.clone(),
                _ => panic!(),
            };
            lookup_udp(&rref)
                .unwrap()
                .with_value(|us| us.clone_inner().local_addr.unwrap().port())
                .unwrap()
        };

        let ip = tuple(vec![int(127), int(0), int(0), int(1)]);
        let snd = term_of(
            bif_udp_send_5_inner(a.clone(), ip, int(b_port as i64), nil(), binary(b"anc0"))
                .expect("send/5 empty anc"),
        );
        assert!(is_ok(&snd), "send/5 with [] AncData must be ok: {snd:?}");

        let recv = term_of(bif_udp_recv_2_inner(b.clone(), int(0)).expect("recv"));
        if let ReprView::Tuple(outer) = recv.view()
            && let ReprView::Tuple(inner) = outer[1].view()
        {
            match inner[2].view() {
                ReprView::Binary(d) => assert_eq!(d, b"anc0"),
                _ => panic!("expected binary, got {:?}", inner[2]),
            }
        }

        let _ = bif_udp_close_1_inner(a);
        let _ = bif_udp_close_1_inner(b);
    }

    /// `gen_udp:send/5` applies per-datagram TOS and TTL, and a receiver with
    /// `recvtos`/`recvttl` gets OTP's four-element passive receive tuple. A
    /// malformed item is `{error,einval}`; a non-list `AncData` is the public
    /// function-clause `badarg`.
    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn udp_send5_and_passive_recv_round_trip_ancillary_data() {
        let rt = rt();
        let _g = rt.enter();

        let a = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));
        let b = rref_of(
            &bif_udp_open_2_inner(
                int(0),
                list(vec![
                    atom_term("binary"),
                    bin_false_active(),
                    tuple(vec![atom_term("recvtos"), atom_term("true")]),
                    tuple(vec![atom_term("recvttl"), atom_term("true")]),
                ]),
            )
            .expect("open ancillary receiver"),
        );
        let b_port = match b.view() {
            ReprView::Resource(reference) => lookup_udp(reference)
                .expect("registered receiver")
                .with_value(|socket| socket.clone_inner().local_addr.unwrap().port())
                .unwrap(),
            _ => panic!("receiver is not a resource"),
        };
        let ip = || tuple(vec![int(127), int(0), int(0), int(1)]);
        let anc = list(vec![
            tuple(vec![atom_term("tos"), int(8)]),
            tuple(vec![atom_term("ttl"), int(42)]),
        ]);
        let snd = term_of(
            bif_udp_send_5_inner(a.clone(), ip(), int(b_port as i64), anc, binary(b"x"))
                .expect("send/5 with anc must not raise"),
        );
        assert!(is_ok(&snd), "ancillary send succeeds: {snd:?}");

        let recv = term_of(bif_udp_recv_2_inner(b.clone(), int(0)).expect("ancillary recv"));
        let ReprView::Tuple(outer) = recv.view() else {
            panic!("receive result is not a tuple: {recv:?}");
        };
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("receive payload is not a tuple: {:?}", outer[1]);
        };
        assert_eq!(
            inner.len(),
            4,
            "ancillary recv has IP, port, controls, data"
        );
        let mut controls = Vec::new();
        let mut current = inner[2].clone();
        loop {
            match current.view() {
                ReprView::Nil => break,
                ReprView::Cons(head, tail) => {
                    let ReprView::Tuple(pair) = head.view() else {
                        panic!("ancillary item is not a pair: {head:?}");
                    };
                    let ReprView::Atom(name) = pair[0].view() else {
                        panic!("ancillary name is not an atom");
                    };
                    let ReprView::Int(value) = pair[1].view() else {
                        panic!("ancillary value is not an integer");
                    };
                    controls.push((name.atom().as_str().to_owned(), value));
                    current = tail.clone();
                }
                _ => panic!("ancillary list is improper"),
            }
        }
        assert_eq!(controls, [("ttl".to_owned(), 42), ("tos".to_owned(), 8)]);
        assert!(matches!(inner[3].view(), ReprView::Binary(data) if data == b"x"));

        let invalid = list(vec![tuple(vec![atom_term("tos"), int(256)])]);
        let invalid_result = term_of(
            bif_udp_send_5_inner(a.clone(), ip(), int(b_port as i64), invalid, binary(b"x"))
                .expect("invalid ancillary item returns a value"),
        );
        assert_eq!(error_reason_atom(&invalid_result), "einval");

        // Non-list AncData fails OTP's is_list guard -> raised badarg.
        assert!(
            bif_udp_send_5_inner(
                a.clone(),
                ip(),
                int(1),
                atom_term("not_a_list"),
                binary(b"x")
            )
            .is_err(),
            "non-list AncData must raise badarg"
        );

        let _ = bif_udp_close_1_inner(a);
        let _ = bif_udp_close_1_inner(b);
    }

    #[test]
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn unsupported_target_rejects_ancillary_configuration_and_send() {
        let rt = rt();
        let _g = rt.enter();

        let enabled_open = bif_udp_open_2_inner(
            int(0),
            list(vec![
                bin_false_active(),
                tuple(vec![atom_term("recvtos"), atom_term("true")]),
            ]),
        )
        .expect("unsupported receive option returns a value");
        assert_eq!(error_reason_atom(&enabled_open), "einval");

        let socket = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![bin_false_active()]))
                .expect("ordinary UDP remains available"),
        );
        let enabled_setopts = crate::tcp::bif_setopts_2_inner(
            socket.clone(),
            list(vec![tuple(vec![atom_term("recvttl"), atom_term("true")])]),
        )
        .expect("unsupported live receive option returns a value");
        assert_eq!(error_reason_atom(&enabled_setopts), "einval");

        let disabled_setopts = crate::tcp::bif_setopts_2_inner(
            socket.clone(),
            list(vec![tuple(vec![atom_term("recvttl"), atom_term("false")])]),
        )
        .expect("disabling unavailable collection remains harmless");
        assert!(is_ok(&disabled_setopts));

        let send = term_of(
            bif_udp_send_5_inner(
                socket.clone(),
                tuple(vec![int(127), int(0), int(0), int(1)]),
                int(1),
                list(vec![tuple(vec![atom_term("ttl"), int(42)])]),
                binary(b"x"),
            )
            .expect("unsupported ancillary send returns a value"),
        );
        assert_eq!(error_reason_atom(&send), "einval");

        let _ = bif_udp_close_1_inner(socket);
    }

    /// A passive `recv` on a socket armed in an active mode is `{error, einval}`
    /// in OTP -- the driver refuses. DREAM previously trapped and blocked. We
    /// arm active mode with a recorded owner (via `set_current_pid` on open) so
    /// the delivery registry reflects an active socket.
    #[test]
    fn udp_recv_on_active_socket_returns_einval() {
        let rt = rt();
        let _g = rt.enter();

        // Open with an attributed owner so the default `{active, true}` arms.
        async_bif::set_current_pid(pid_at(7001));
        let sock = rref_of(&bif_udp_open_1_inner(int(0)).expect("open active"));
        async_bif::clear_current_pid();

        // The socket is active -> a passive recv must be {error, einval}.
        let r2 =
            term_of(bif_udp_recv_2_inner(sock.clone(), int(0)).expect("recv/2 must not raise"));
        assert_eq!(
            error_reason_atom(&r2),
            "einval",
            "recv/2 on an active socket is einval: {r2:?}"
        );
        let r3 = term_of(
            bif_udp_recv_3_inner(sock.clone(), int(0), int(10)).expect("recv/3 must not raise"),
        );
        assert_eq!(
            error_reason_atom(&r3),
            "einval",
            "recv/3 on an active socket is einval: {r3:?}"
        );

        let _ = bif_udp_close_1_inner(sock);
    }

    /// `recv/2` has an integer guard in `gen_udp`, while `recv/3` leaves
    /// Length and Timeout validation to `prim_inet`. Out-of-range driver
    /// fields are `{error, einval}`; only the public `recv/2` type guard raises
    /// `function_clause`.
    #[test]
    fn udp_recv_argument_errors_match_public_and_driver_boundaries() {
        let rt = rt();
        let _g = rt.enter();
        let sock = rref_of(
            &bif_udp_open_2_inner(int(0), list(vec![atom_term("binary"), bin_false_active()]))
                .expect("open passive socket"),
        );

        for length in [int(-1), int(i64::from(u32::MAX) + 1)] {
            let result = term_of(
                bif_udp_recv_2_inner(sock.clone(), length).expect("invalid integer is a value"),
            );
            assert_eq!(error_reason_atom(&result), "einval");
        }

        let exception = bif_udp_recv_2_inner(sock.clone(), atom_term("nope"))
            .expect_err("non-integer recv/2 length must function-clause");
        assert!(
            matches!(exception.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "function_clause")
        );

        for (length, timeout) in [
            (int(-1), int(0)),
            (atom_term("nope"), int(0)),
            (int(i64::from(u32::MAX) + 1), int(0)),
            (int(0), int(-1)),
            (int(0), atom_term("nope")),
            (int(0), int(i64::from(u32::MAX))),
        ] {
            let result = term_of(
                bif_udp_recv_3_inner(sock.clone(), length, timeout)
                    .expect("invalid recv/3 fields are values"),
            );
            assert_eq!(error_reason_atom(&result), "einval");
        }

        let _ = bif_udp_close_1_inner(sock);
    }

    /// `gen_udp:open` with no `{active, _}` defaults to `{active, true}` (OTP
    /// `udp_opts` default `[{active, true}]`). With a recorded owner the socket
    /// is armed active, so `getopts([active])` reports `true`.
    #[test]
    fn udp_open_defaults_to_active_true() {
        let rt = rt();
        let _g = rt.enter();

        async_bif::set_current_pid(pid_at(7100));
        let sock = rref_of(&bif_udp_open_1_inner(int(0)).expect("open"));
        async_bif::clear_current_pid();

        let got = crate::tcp::bif_getopts_2_inner(sock.clone(), list(vec![atom_term("active")]))
            .expect("getopts");
        // {ok, [{active, true}]}
        let active_val: String = match got.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => match outer[1].view() {
                ReprView::Cons(h, _) => match h.view() {
                    ReprView::Tuple(pair) if pair.len() == 2 => match pair[1].view() {
                        ReprView::Atom(a) => a.atom().as_str().to_string(),
                        _ => panic!("active value not an atom: {got:?}"),
                    },
                    _ => panic!("expected {{active, _}}: {got:?}"),
                },
                _ => panic!("expected non-empty list: {got:?}"),
            },
            _ => panic!("expected {{ok, _}}: {got:?}"),
        };
        assert_eq!(
            active_val, "true",
            "default open must arm active true, getopts active = {active_val}"
        );

        let _ = bif_udp_close_1_inner(sock);
    }

    // -----------------------------------------------------------------------
    // Item 3: UDP open-time recbuf / sndbuf applied to fd
    //
    // OTP 29.0.5 probe:
    //   {ok,U}=gen_udp:open(0,[{recbuf,131072},{sndbuf,65536}]),
    //   inet:getopts(U,[recbuf,sndbuf]) ->
    //     {ok,[{recbuf,262144},{sndbuf,131072}]}
    //   (Linux doubles the requested values -- this is kernel behaviour).
    //
    // Before the fix DREAM accepted and silently ignored recbuf/sndbuf at
    // open time, so getopts reported the OS-default values (~212992 /
    // ~212992) instead of the requested (doubled) values.
    // -----------------------------------------------------------------------

    /// Opening a UDP socket with `{recbuf, N}` applies `SO_RCVBUF` to the fd.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,U}=gen_udp:open(0,[{recbuf,131072}]),
    ///   inet:getopts(U,[recbuf]) -> {ok,[{recbuf,262144}]}
    ///   (Linux doubles; the value must differ from the unset default.)
    #[test]
    fn udp_open_recbuf_opt_is_applied_to_fd() {
        let rt = rt();
        let _g = rt.enter();

        let opts = list(vec![tuple(vec![atom_term("recbuf"), int(131072)])]);
        let open_result = bif_udp_open_2_inner(int(0), opts).expect("open must succeed");
        let socket_term = rref_of(&open_result);

        // Read recbuf back from the live fd via getopts.
        let names = list(vec![atom_term("recbuf")]);
        let got = crate::tcp::bif_getopts_2_inner(socket_term.clone(), names)
            .expect("getopts must not raise");

        let recbuf_val = match got.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                // {ok, [{recbuf, N}]}
                let list = outer[1].clone();
                match list.view() {
                    ReprView::Cons(head, _) => match head.view() {
                        ReprView::Tuple(pair) if pair.len() == 2 => match pair[1].view() {
                            ReprView::Int(n) => n,
                            _ => panic!("expected int recbuf, got {got:?}"),
                        },
                        _ => panic!("expected {{recbuf, N}}: {got:?}"),
                    },
                    _ => panic!("expected a list: {got:?}"),
                }
            }
            _ => panic!("expected {{ok, Opts}}: {got:?}"),
        };

        // Linux doubles SO_RCVBUF, so 131072 becomes at least 131072.
        // We only assert the value is at least 131072 (our requested value);
        // the exact kernel-doubled value is kernel-specific.
        assert!(
            recbuf_val >= 131072,
            "recbuf after SO_RCVBUF apply must be >= 131072, got {recbuf_val}"
        );

        let _ = bif_udp_close_1_inner(socket_term);
    }

    /// Opening a UDP socket with `{sndbuf, N}` applies `SO_SNDBUF` to the fd.
    ///
    /// OTP 29.0.5 probe:
    ///   {ok,U}=gen_udp:open(0,[{sndbuf,65536}]),
    ///   inet:getopts(U,[sndbuf]) -> {ok,[{sndbuf,131072}]}
    #[test]
    fn udp_open_sndbuf_opt_is_applied_to_fd() {
        let rt = rt();
        let _g = rt.enter();

        let opts = list(vec![tuple(vec![atom_term("sndbuf"), int(65536)])]);
        let open_result = bif_udp_open_2_inner(int(0), opts).expect("open must succeed");
        let socket_term = rref_of(&open_result);

        let names = list(vec![atom_term("sndbuf")]);
        let got = crate::tcp::bif_getopts_2_inner(socket_term.clone(), names)
            .expect("getopts must not raise");

        let sndbuf_val = match got.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                let list = outer[1].clone();
                match list.view() {
                    ReprView::Cons(head, _) => match head.view() {
                        ReprView::Tuple(pair) if pair.len() == 2 => match pair[1].view() {
                            ReprView::Int(n) => n,
                            _ => panic!("expected int sndbuf, got {got:?}"),
                        },
                        _ => panic!("expected {{sndbuf, N}}: {got:?}"),
                    },
                    _ => panic!("expected a list: {got:?}"),
                }
            }
            _ => panic!("expected {{ok, Opts}}: {got:?}"),
        };

        assert!(
            sndbuf_val >= 65536,
            "sndbuf after SO_SNDBUF apply must be >= 65536, got {sndbuf_val}"
        );

        let _ = bif_udp_close_1_inner(socket_term);
    }

    // -----------------------------------------------------------------------
    // Item 1: UDP is_udp_sync_input_message predicate shapes
    //
    // OTP inet.erl:4666 (udp_sync_input/2) forwards to the new owner:
    //   {udp, S, IP, Port, Data}
    //   {udp_closed, S}
    //   {sctp, S, Address, Port, Payload}
    //   {S, {data, _}}
    //   {inet_async, S, Ref, Status}
    //   {inet_reply, S, Status}
    //
    // These are the exact shapes the predicate must match.
    // -----------------------------------------------------------------------

    /// `is_udp_sync_input_message` correctly identifies the six UDP/SCTP message
    /// shapes that `gen_udp:controlling_process/2`'s flush leg forwards to the
    /// new owner.
    ///
    /// OTP: lib/kernel/src/inet.erl:4666-4680 (`udp_sync_input/2`).
    #[test]
    fn is_udp_sync_input_message_matches_expected_shapes() {
        use crate::udp::is_udp_sync_input_message;
        use erly_symbols::Atom;

        let mk_atom = |s: &str| Term::atom(s.parse::<Atom>().expect("valid atom"));

        let socket = mk_atom("socket_s");
        let other = mk_atom("socket_other");

        // Matching shapes.
        let udp_msg = Term::tuple(vec![
            mk_atom("udp"),
            socket.clone(),
            mk_atom("127_0_0_1"),
            Term::from(1234_i64),
            Term::binary(b"hi".to_vec()),
        ]);
        assert!(
            is_udp_sync_input_message(&udp_msg, &socket),
            "{{udp, S, IP, Port, Data}} must match"
        );

        let sctp_msg = Term::tuple(vec![
            mk_atom("sctp"),
            socket.clone(),
            mk_atom("127_0_0_1"),
            Term::from(1234_i64),
            Term::binary(b"payload".to_vec()),
        ]);
        assert!(
            is_udp_sync_input_message(&sctp_msg, &socket),
            "{{sctp, S, Address, Port, Payload}} must match"
        );

        let udp_closed = Term::tuple(vec![mk_atom("udp_closed"), socket.clone()]);
        assert!(
            is_udp_sync_input_message(&udp_closed, &socket),
            "{{udp_closed, S}} must match"
        );

        let data_tuple = Term::tuple(vec![mk_atom("data"), Term::binary(b"x".to_vec())]);
        let raw_data = Term::tuple(vec![socket.clone(), data_tuple]);
        assert!(
            is_udp_sync_input_message(&raw_data, &socket),
            "{{S, {{data, _}}}} must match"
        );

        let inet_async = Term::tuple(vec![
            mk_atom("inet_async"),
            socket.clone(),
            Term::from(0_i64),
            mk_atom("ok"),
        ]);
        assert!(
            is_udp_sync_input_message(&inet_async, &socket),
            "{{inet_async, S, Ref, Status}} must match"
        );

        let inet_reply = Term::tuple(vec![mk_atom("inet_reply"), socket.clone(), mk_atom("ok")]);
        assert!(
            is_udp_sync_input_message(&inet_reply, &socket),
            "{{inet_reply, S, Status}} must match"
        );

        // Non-matching: wrong socket.
        let udp_other = Term::tuple(vec![
            mk_atom("udp"),
            other.clone(),
            mk_atom("127_0_0_1"),
            Term::from(1234_i64),
            Term::binary(b"hi".to_vec()),
        ]);
        assert!(
            !is_udp_sync_input_message(&udp_other, &socket),
            "{{udp, Other, ...}} must NOT match socket S"
        );

        // Non-matching: unrelated message.
        let note = Term::tuple(vec![mk_atom("note"), mk_atom("ignore_me")]);
        assert!(
            !is_udp_sync_input_message(&note, &socket),
            "unrelated message must not match"
        );
    }
}
