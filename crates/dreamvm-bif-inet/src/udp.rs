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

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeCallInstallRejection,
    RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit, TermRefWalkEvent,
};

use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::{self, ActiveMode, SocketKind};
use dreamvm_resources::socket_delivery::{DatagramAncillary, DatagramFrom};
use dreamvm_term::Pid;

use dreamvm_term::RegionSetTermBuildRejection;

#[cfg(any(target_os = "linux", target_os = "android"))]
use tokio::io::Interest;
use tokio::sync::Mutex as TokioMutex;

use crate::atoms::{
    atom_closed, atom_eafnosupport, atom_einval, atom_no_runtime, atom_nxdomain, atom_ok,
    atom_timeout,
};
use crate::classic_error::classic_error_atom;
use crate::resource::{DatagramSocket, Endpoint};
use crate::trap::trap_io;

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
    pub(crate) passive_receive: crate::passive_receive::PassiveReceiveSlot,
    /// Serializes the decide-register-arm sequence of `{active, _}` setopts,
    /// which any process holding the socket may run from any scheduler.
    pub(crate) active_transition: Arc<std::sync::Mutex<()>>,
    /// Original socket-admission account for the active reader's whole life.
    allocation_context: Option<dreamvm_alloc::AccountingContext>,
    classic_activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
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
    /// Present in `UdpInner` rather than only on `UdpSocketState` so the
    /// active-mode reader task can access it without going through the
    /// resource table.
    pub(crate) local_addr: Option<Endpoint>,
    /// Live `{mode, binary | list}` flag, shared with the active-mode reader
    /// task so a `setopts({mode, _})` mid-stream is honoured on the next
    /// datagram. `true` = binary, `false` = list (OTP `gen_udp` default).
    pub(crate) binary_mode: Arc<std::sync::atomic::AtomicI32>,
    /// Live classic `{deliver, term | port}` selector for active datagrams.
    pub(crate) deliver_term: Arc<std::sync::atomic::AtomicI32>,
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
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
        vec![0u8; RECV_BUFFER_BYTES]
    })
}

fn copy_datagram_bytes(bytes: &[u8]) -> Vec<u8> {
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
        bytes.to_vec()
    })
}

const RECV_CONTROL_TOS: u8 = 1 << 0;
const RECV_CONTROL_TTL: u8 = 1 << 1;
const RECV_CONTROL_TCLASS: u8 = 1 << 2;

/// The error a closed socket reports to a receive, in flight or not.
///
/// `UnexpectedEof` is what [`crate::classic_error::classic_error_name`] maps to the atom `closed`, which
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

    /// Observe the descriptor's local endpoint without crossing an in-flight
    /// reconnect. The short synchronous lock linearizes an idle `getsockname`
    /// before reconnect begins, or returns the last publication while it runs.
    pub(crate) fn observed_local_endpoint(&self) -> Option<Endpoint> {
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
        if state.transitioning
            || self
                .active_budget
                .load(std::sync::atomic::Ordering::Acquire)
                == 0
        {
            return false;
        }
        debug_assert!(!state.reader_receiving, "one active UDP reader per socket");
        state.reader_receiving = true;
        true
    }

    /// Release active-reader ownership and acknowledge a reconnect pause.
    fn end_active_receive(&self) {
        {
            let mut state = self
                .reconnect
                .state
                .lock()
                .expect("udp reconnect state poisoned");
            state.reader_receiving = false;
        }
        // Passive receive handoff and reconnect share this original reader receipt.
        self.reconnect.reader_quiesced.notify_waiters();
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
    pub(crate) fn replace_original_descriptor(
        &self,
        descriptor: crate::inet_driver_selected::FdopenDescriptor,
    ) -> Result<(), &'static str> {
        let DatagramSocket::External(socket) = self.sock_handle.as_ref() else {
            return Err("einval");
        };
        let wake = {
            let _active = self
                .active_transition
                .lock()
                .expect("udp active transition poisoned");
            let mut state = self
                .reconnect
                .state
                .lock()
                .expect("udp reconnect state poisoned");
            if self.is_closed() || state.transitioning {
                return Err("einval");
            }
            socket
                .replace(descriptor.fd, (descriptor.family, descriptor.kind))
                .map_err(|error| crate::classic_error::classic_error_name(&error))?;
            // packet_inet_ctl leaves the driver OPEN even if the donor has a
            // kernel peer. This is the original reconnect publication owner.
            state.peer = None;
            state.local = self.sock_handle.local_endpoint();
            if self
                .active_budget
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
            {
                socket.set_read_interest(true, false)
            } else {
                None
            }
        };
        if let Some(wake) = wake {
            wake.wake();
        }
        Ok(())
    }

    pub(crate) fn arm_budget(&self, mode: ActiveMode) {
        self.active_budget.store(
            crate::resource::active_budget_for(mode),
            std::sync::atomic::Ordering::SeqCst,
        );
        if let DatagramSocket::External(socket) = self.sock_handle.as_ref() {
            let wake = socket.set_read_interest(mode.is_active(), false);
            if let Some(wake) = wake {
                wake.wake();
            }
            self.reconnect.changed.notify_waiters();
        }
        self.arm_changed.notify_one();
    }

    /// Hand a datagram the reader took off the descriptor to the passive path.
    fn park_datagram(&self, datagram: ReceivedDatagram) {
        self.parked
            .lock()
            .expect("udp parked-datagram mutex poisoned")
            .push_back(datagram);
    }

    /// Observe retained FIFO custody without withdrawing its oldest source.
    fn has_parked(&self) -> bool {
        !self
            .parked
            .lock()
            .expect("udp parked-datagram mutex poisoned")
            .is_empty()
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
        // Read the live `{mode, _}` flag so a `setopts({mode, _})` mid-stream
        // is honoured on the next datagram.
        let list_mode = self.binary_mode.load(std::sync::atomic::Ordering::Relaxed) == 0;
        if self.deliver_term.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            let from = match peer {
                Endpoint::Inet(addr) => DatagramFrom::Inet(addr),
                Endpoint::Unix(path) => DatagramFrom::Unix(path),
            };
            socket_delivery::SocketMessage::Datagram {
                from,
                data,
                ancillary,
                list: list_mode,
            }
        } else {
            let mut raw = encode_udp_port_peer(&peer);
            dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
                raw.extend_from_slice(&data)
            });
            // inet_drv packet_reply_binary_data uses byte output only for
            // active deliver=port, including this peer prefix. Passive replies
            // use inet_async_binary_data and do not contribute input bytes.
            if !self.closed.load(std::sync::atomic::Ordering::Acquire)
                && let Some(source) = self.classic_activity.as_ref()
            {
                source.record_driver_input(raw.len());
            }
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
    pub(crate) fn classic_backend_module(&self) -> Option<&'static str> {
        if matches!(self.inner.sock_handle.as_ref(), DatagramSocket::Sctp(_)) {
            return None;
        }
        match self.inner.local_addr.as_ref() {
            Some(Endpoint::Inet(SocketAddr::V4(_))) => Some("inet_udp"),
            Some(Endpoint::Inet(SocketAddr::V6(_))) => Some("inet6_udp"),
            Some(Endpoint::Unix(_)) => Some("local_udp"),
            None => None,
        }
    }

    /// Install the original canonical port activity before exposing this state.
    pub(crate) fn with_classic_activity(
        mut self,
        source: dreamvm_resources::port_profile::PortActivitySource,
    ) -> Self {
        self.inner.classic_activity = Some(source);
        self
    }

    /// Borrow the same source used by actual callback and reader work.
    pub(crate) fn classic_activity(
        &self,
    ) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.inner.classic_activity.as_ref()
    }

    pub fn with_mode(
        socket: DatagramSocket,
        owner: Option<Pid>,
        binary_mode: bool,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let allocation_context = dreamvm_alloc::capture_context()
            .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Other));
        let _scope = allocation_context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        let local_addr = socket.local_endpoint();
        let peer = socket.peer_endpoint();
        let soft_opts = crate::resource::SoftOpts {
            binary_mode: i32::from(binary_mode),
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
                peer,
                local: local_addr.clone(),
            }),
            serial: TokioMutex::new(()),
            io_gate: tokio::sync::RwLock::new(()),
            changed: tokio::sync::Notify::new(),
            reader_quiesced: tokio::sync::Notify::new(),
        });
        Self {
            inner: UdpInner {
                passive_receive: Default::default(),
                active_transition: Arc::default(),
                allocation_context,
                classic_activity: None,
                socket: Arc::new(TokioMutex::new(Some(Arc::clone(&socket_arc)))),
                sock_handle: socket_arc,
                reconnect,
                shutdown: Arc::new(tokio::sync::Notify::new()),
                closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                local_addr,
                binary_mode: Arc::new(std::sync::atomic::AtomicI32::new(i32::from(binary_mode))),
                deliver_term: Arc::new(std::sync::atomic::AtomicI32::new(1)),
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

    /// Snapshot the existing driver-local option store for a selected query.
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

    /// Borrow the handles for synchronous observations inside the resource loan.
    pub(crate) fn inner(&self) -> &UdpInner {
        &self.inner
    }

    pub(crate) fn clone_inner(&self) -> UdpInner {
        self.inner.clone()
    }

    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("owner mutex poisoned").clone()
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
            != 0
    }

    pub(crate) fn set_binary_mode(&self, binary: bool) {
        self.inner
            .binary_mode
            .store(i32::from(binary), std::sync::atomic::Ordering::Relaxed);
        self.update_soft_opts(|so| so.binary_mode = i32::from(binary));
    }

    pub(crate) fn connected_peer(&self) -> Option<Endpoint> {
        self.inner.connected_peer()
    }
}

// ---------------------------------------------------------------------------
// Per-VM resource table
// ---------------------------------------------------------------------------

/// Live UDP resources owned by one VM.
pub struct UdpRegistry {
    classic_membership: std::sync::OnceLock<(
        dreamvm_term::VmIdentityDomain,
        Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    )>,
    classic_ports: StdMutex<
        HashMap<
            dreamvm_term::Port,
            (
                dreamvm_term::VmIdentityDomain,
                Option<crate::ClassicPortLocator>,
            ),
        >,
    >,
    sockets: StdMutex<HashMap<usize, Resource<UdpSocketState>>>,
}

impl UdpRegistry {
    /// Install the original canonical live observer once during VM assembly.
    ///
    /// # Panics
    /// Panics if the provider is rebound to another membership authority.
    #[doc(hidden)]
    pub fn bind_classic_membership(
        &self,
        domain: dreamvm_term::VmIdentityDomain,
        membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    ) {
        assert!(
            self.classic_membership.set((domain, membership)).is_ok(),
            "one provider binds one original canonical membership index"
        );
    }

    /// Classify an exact current-domain port using the original committed index.
    /// A live weak miss belongs to another port backend, not a closed socket.
    #[doc(hidden)]
    #[must_use]
    pub fn classic_port_is_live(&self, port: &dreamvm_term::Port) -> Option<bool> {
        let (domain, membership) = self.classic_membership.get()?;
        let id = port.local_parts(domain)?;
        Some(membership.is_live(id))
    }

    /// Reserve only derived lookup capacity for the canonical pending seat.
    /// The original seat owns rollback; this row is not port membership.
    ///
    /// # Errors
    /// Returns allocation, foreign identity or duplicate-seat refusal before effects.
    #[doc(hidden)]
    pub fn prepare_classic_locator(
        &self,
        port: dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<(), crate::classic_birth::ClassicLocatorAdmissionFailure> {
        use crate::classic_birth::ClassicLocatorAdmissionFailure as Failure;
        if port.local_parts(domain).is_none() {
            return Err(Failure::ForeignIdentity);
        }
        let mut rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        if rows.contains_key(&port) {
            return Err(Failure::Occupied);
        }
        rows.try_reserve(1).map_err(|_| Failure::Allocation)?;
        rows.insert(port, (domain.clone(), None));
        Ok(())
    }

    /// Lend only the original admitted empty derived slot. Qualification and
    /// registry lock acquisition happen before the callback's lifecycle loan.
    ///
    /// # Errors
    /// Returns foreign identity or unavailable/occupied original row refusal.
    ///
    /// # Panics
    /// Panics on framework registry poisoning or a callback panic.
    #[doc(hidden)]
    pub fn with_prepared_classic_locator_publication<R>(
        &self,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
        publish: impl FnOnce(crate::PreparedClassicLocatorPublication<'_>) -> R,
    ) -> Result<R, crate::ClassicLocatorAdmissionFailure> {
        use crate::ClassicLocatorAdmissionFailure as Failure;
        if port.local_parts(domain).is_none() {
            return Err(Failure::ForeignIdentity);
        }
        let mut rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        let Some((original_domain, slot)) = rows.get_mut(port) else {
            return Err(Failure::Occupied);
        };
        if !original_domain.same_vm(domain) {
            return Err(Failure::ForeignIdentity);
        }
        if slot.is_some() {
            return Err(Failure::Occupied);
        }
        let credit = crate::classic_birth::PreparedClassicLocatorPublication::new(slot);
        Ok(publish(credit))
    }

    /// Resolve a derived locator only after exact current-VM qualification.
    #[doc(hidden)]
    #[must_use]
    pub fn classic_resource(&self, port: &dreamvm_term::Port) -> Option<dreamvm_term::ResourceRef> {
        let rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        let (domain, locator) = rows.get(port)?;
        port.local_parts(domain)?;
        locator.as_ref()?.resolve(port)
    }

    /// Withdraw the derived row during original rollback or canonical close.
    /// The original seat or captured close retains `admitted_domain` from
    /// preeffect admission. This cleanup qualification remains valid after
    /// sealing; it does not admit lookup, publication or a new host operation.
    /// The returned weak source retires after the caller releases its loans.
    #[doc(hidden)]
    #[must_use]
    pub fn remove_classic_locator(
        &self,
        port: &dreamvm_term::Port,
        admitted_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Option<crate::ClassicPortLocator> {
        let mut rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        let (domain, _) = rows.get(port)?;
        if !domain.same_vm(admitted_domain) {
            return None;
        }
        rows.remove(port).and_then(|(_, locator)| locator)
    }
    /// Create an empty registry for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            classic_membership: std::sync::OnceLock::new(),
            classic_ports: StdMutex::new(HashMap::new()),
            sockets: StdMutex::new(HashMap::new()),
        }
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

/// Snapshot the installed registry before a nested scheduler entry.
#[doc(hidden)]
pub fn snapshot_current_udp_registry() -> Option<Arc<UdpRegistry>> {
    CURRENT_UDP_REGISTRY.with(|current| current.borrow().clone())
}

/// Resolve the scheduler-installed registry.
///
/// The per-thread standalone registry supports direct BIF unit tests that do
/// not construct a scheduler. Production async work must capture a typed
/// resource or registry before leaving the scheduler thread; worker threads do
/// not recover VM ownership from this fallback.
pub(crate) fn current_or_standalone_udp_registry() -> Arc<UdpRegistry> {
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
pub(crate) fn publish_selected_sctp_resource(resource: Resource<UdpSocketState>) {
    let _ = register_udp(resource);
}

pub(crate) fn lookup_udp(rref: &dreamvm_term::ResourceRef) -> Option<Resource<UdpSocketState>> {
    if !rref.is_closed() {
        let resource = Resource::<UdpSocketState>::from_resource_ref(rref).ok();
        if let Some(resource) = resource {
            let port = resource
                .with_value(|state| state.classic_activity().map(|source| source.port().clone()))
                .ok()
                .flatten();
            if let Some(port) = port
                && crate::classic_port::current_classic_resource(&port)
                    .is_some_and(|current| current.ptr_eq(rref))
            {
                return Some(resource);
            }
        }
    }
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

// ---------------------------------------------------------------------------
// Helpers (shared with tcp.rs via private module visibility)
// ---------------------------------------------------------------------------

/// Reason for a failed UDP option set.
///
/// `inet_drv.c` answers any failed `INET_REQ_SETOPTS` with `einval`; hosts
/// without the option report `ENOPROTOOPT`, which is the same refusal.
fn setopt_error_atom(e: &std::io::Error) -> erly_symbols::Atom {
    if matches!(
        e.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOPROTOOPT)
    ) {
        return atom_einval();
    }
    classic_error_atom(e)
}

enum UdpTrapReply {
    Atom(erly_symbols::Atom),
    Error(erly_symbols::Atom),
    Ip(IpAddr),
}

struct SelectedUdpReplyResume(UdpTrapReply);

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

fn selected_udp_reply_resume(reply: UdpTrapReply) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedUdpReplyResume(reply))
}

struct SelectedUdpRecvResume {
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
}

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

fn selected_udp_recv_resume(
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedUdpRecvResume { io, binary_mode })
}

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
async fn reserve_udp_reader_activity(
    inner: &UdpInner,
) -> Result<Option<Arc<dreamvm_resources::port_profile::PortActivityToken>>, ()> {
    let Some(source) = inner.classic_activity.as_ref() else {
        return Ok(None);
    };
    let closed = inner.shutdown.notified();
    tokio::pin!(closed);
    closed.as_mut().enable();
    if inner.is_closed() {
        return Err(());
    }
    tokio::select! {
        biased;
        () = &mut closed => Err(()),
        token = source.reserve_reader() => token.map(Some).ok_or(()),
    }
}

// Poll and retire the original active reader under its socket admission
// account, including cancellation on a Tokio worker with no VM TLS installed.
struct AccountedUdpReader<F> {
    future: Option<std::pin::Pin<Box<F>>>,
    context: Option<dreamvm_alloc::AccountingContext>,
}

impl<F: std::future::Future> std::future::Future for AccountedUdpReader<F> {
    type Output = F::Output;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        this.future
            .as_mut()
            .expect("original UDP reader remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedUdpReader<F> {
    fn drop(&mut self) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        drop(self.future.take());
    }
}

fn spawn_udp_reader(
    inner: UdpInner,
    tx: std::sync::mpsc::Sender<socket_delivery::SocketMessage>,
    waker: socket_delivery::SocketDeliveryWaker,
    handle: &tokio::runtime::Handle,
) {
    let shutdown = Arc::clone(&inner.shutdown);
    let context = inner.allocation_context.clone();
    let _scope = context
        .as_ref()
        .map(dreamvm_alloc::AccountingContext::enter);

    let future = async move {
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
                if !inner.has_parked() {
                    break;
                }
                // Keep bytes in the canonical FIFO while profile capacity waits.
                // A passive receive may legitimately consume them during this wait.
                let activity = match reserve_udp_reader_activity(&inner).await {
                    Ok(token) => token,
                    Err(()) => break 'reader,
                };
                let (datagram, read_wake) = {
                    let _active = inner
                        .active_transition
                        .lock()
                        .expect("udp active transition poisoned");
                    let budget = inner.active_budget.load(Ordering::SeqCst);
                    if budget == 0 {
                        continue 'reader;
                    }
                    let Some(datagram) = inner.take_parked() else {
                        continue;
                    };
                    if budget > 0 {
                        inner.active_budget.store(budget - 1, Ordering::SeqCst);
                    }
                    let read_wake = if budget == 1 {
                        match inner.sock_handle.as_ref() {
                            DatagramSocket::External(socket) => {
                                socket.set_read_interest(false, false)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    (datagram, read_wake)
                };
                if let Some(wake) = read_wake {
                    wake.wake();
                }
                if let Some(token) = &activity {
                    let _ = token.activate();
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
                    () = inner.arm_changed.notified() => continue,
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
                result = async {
                    match socket_arc.as_ref() {
                        DatagramSocket::External(socket) => {
                            udp_recv_canonical_datagram(&inner, socket, false, &mut scratch).await
                        }
                        socket => udp_recv_datagram(
                            socket, published_peer.as_ref(), receive_control, &mut scratch,
                        ).await,
                    }
                } => {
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
                    if inner.classic_activity.is_some() {
                        // Publish custody before yielding profile admission. The
                        // same FIFO serves legitimate passive receives and the
                        // next active callback, without a hidden reader source.
                        inner.park_datagram(datagram);
                        continue 'reader;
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
    };
    handle.spawn(AccountedUdpReader {
        context: context.clone(),
        future: Some(Box::pin(future)),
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
pub(crate) fn encode_udp_port_peer(peer: &Endpoint) -> Vec<u8> {
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || match peer {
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
    })
}

// ---------------------------------------------------------------------------
// gen_udp:open/1
// ---------------------------------------------------------------------------

/// Prepared selected UDP open. The delivery registration remains passive until
/// the destination has installed `{ok, Socket}`. Dropping the preparation
/// retracts that private registration and releases the descriptor.
struct PreparedSelectedUdpOpen {
    identity: socket_delivery::SocketIdentity,
    deliveries: Arc<socket_delivery::SocketDeliveryRegistry>,
    resource: Option<Resource<UdpSocketState>>,
    socket: dreamvm_term::ResourceRef,
    delivery: Option<u64>,
    owner: Option<Pid>,
    active: Option<ActiveMode>,
    notify_passive: bool,
    handle: tokio::runtime::Handle,
}

impl PreparedSelectedUdpOpen {
    fn commit(self) {
        let resource = self
            .resource
            .as_ref()
            .expect("one selected UDP publication");
        current_or_standalone_udp_registry()
            .insert(self.socket.as_ptr() as usize, resource.clone());
        self.activate();
    }

    fn activate(mut self) {
        let resource = self
            .resource
            .take()
            .expect("one selected UDP open publishes its resource once");
        if let (Some(delivery), Some(owner), Some(mode)) =
            (self.delivery.take(), self.owner.clone(), self.active)
        {
            let inner = resource
                .with_value(|state| state.clone_inner())
                .expect("fresh selected UDP resource is open");
            let (tx, rx) = std::sync::mpsc::channel();
            assert!(
                self.deliveries.arm(delivery, mode, owner, Some(rx)),
                "a private selected UDP delivery remains registered through publication"
            );
            inner.arm_budget(mode);
            spawn_udp_reader(
                inner,
                tx,
                self.deliveries.waker_for_registration(delivery),
                &self.handle,
            );
            resource
                .with_value(|state| state.set_delivery_id(delivery))
                .expect("fresh selected UDP resource is open");
        }
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            self.deliveries
                .notify_passive(owner, self.identity.clone(), SocketKind::Udp);
        }
    }
}

impl Drop for PreparedSelectedUdpOpen {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            self.deliveries.deregister(delivery);
        }
    }
}

enum SelectedUdpOpenResult {
    Ready(PreparedSelectedUdpOpen),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

enum SelectedUdpOpenBindFailure {
    Reply(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

fn prepare_selected_udp_open(port: u16, options: OpenOpts) -> SelectedUdpOpenResult {
    prepare_classic_udp_open(
        port,
        options,
        async_bif::owning_pid_attribution(),
        dreamvm_resources::io_accounting::current_or_standalone(),
        socket_delivery::current_or_fallback(),
        None,
        None,
    )
}

fn prepare_classic_udp_open(
    port: u16,
    options: OpenOpts,
    owner: Option<Pid>,
    accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    deliveries: Arc<socket_delivery::SocketDeliveryRegistry>,
    identity: Option<socket_delivery::SocketIdentity>,
    activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
) -> SelectedUdpOpenResult {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return SelectedUdpOpenResult::Raise(ExceptionSpec::NoRuntime),
    };
    let socket = match bind_selected_udp_socket(port, &options, identity.is_some()) {
        Ok(socket) => socket,
        Err(SelectedUdpOpenBindFailure::Reply(reason)) => {
            return SelectedUdpOpenResult::Error(reason);
        }
        Err(SelectedUdpOpenBindFailure::Raise(exception)) => {
            return SelectedUdpOpenResult::Raise(exception);
        }
    };
    let state = UdpSocketState::with_mode(socket, owner.clone(), options.binary_mode, accounting);
    let state = match activity {
        Some(source) => state.with_classic_activity(source),
        None => state,
    };
    state.update_soft_opts(|soft| {
        soft.deliver_term = i32::from(options.deliver_term);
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
    let identity = identity.unwrap_or_else(|| socket.clone().into());
    let delivery = if let (Some(owner), Some(mode)) = (owner.clone(), options.active)
        && mode.is_active()
    {
        match deliveries.register(owner, identity.clone(), SocketKind::Udp) {
            Some(delivery) => Some(delivery),
            None => return SelectedUdpOpenResult::Raise(ExceptionSpec::Badarg),
        }
    } else {
        None
    };
    SelectedUdpOpenResult::Ready(PreparedSelectedUdpOpen {
        identity,
        deliveries,
        resource: Some(resource),
        socket,
        delivery,
        owner,
        active: options.active,
        notify_passive: options.active_notify_passive,
        handle,
    })
}

fn bind_selected_udp_socket(
    port: u16,
    options: &OpenOpts,
    canonical_port: bool,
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
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)))?;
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
        .map_err(|error| SelectedUdpOpenBindFailure::Reply(setopt_error_atom(&error)))?;
        socket
            .set_nonblocking(true)
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)))?;
        if canonical_port {
            return crate::socket_descriptor::ClassicSocket::owned(socket.into())
                .map(DatagramSocket::External)
                .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)));
        }
        return tokio::net::UnixDatagram::from_std(socket)
            .map(DatagramSocket::Unix)
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)));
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
    .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)))?;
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
    .map_err(|error| SelectedUdpOpenBindFailure::Reply(setopt_error_atom(&error)))?;
    socket
        .set_nonblocking(true)
        .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)))?;
    if canonical_port {
        return crate::socket_descriptor::ClassicSocket::owned(socket.into())
            .map(DatagramSocket::External)
            .map_err(|error| SelectedUdpOpenBindFailure::Reply(classic_error_atom(&error)));
    }
    tokio::net::UdpSocket::from_std(socket)
        .map(DatagramSocket::Inet)
        .map_err(|error| {
            SelectedUdpOpenBindFailure::Raise(ExceptionSpec::ErrorName(
                crate::classic_error::classic_error_name(&error),
            ))
        })
}

fn apply_selected_udp_common_open_opts(
    socket: &impl std::os::fd::AsFd,
    options: &OpenOpts,
) -> Result<(), erly_symbols::Atom> {
    let socket_ref = socket2::SockRef::from(socket);
    if options.broadcast {
        socket_ref
            .set_broadcast(true)
            .map_err(|error| setopt_error_atom(&error))?;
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

fn selected_udp_bind_port(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<u16, SelectedUdpOpenParseFailure> {
    match value.as_small() {
        Some(-1) => Ok(0),
        Some(port @ 0..=65535) => Ok(port as u16),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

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

#[derive(Clone, Copy)]
enum SelectedUdpOpenParseFailure {
    Badarg,
    SystemLimit,
    Corrupt,
}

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
        dreamvm_bif_traits::RegionSetListVisit::Proper { .. } => Ok(bytes),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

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
        dreamvm_bif_traits::RegionSetListVisit::Proper { .. } => Ok(options),
        _ => Err(SelectedUdpOpenParseFailure::Badarg),
    }
}

// ---------------------------------------------------------------------------
// gen_udp:open/2
// ---------------------------------------------------------------------------

/// Selected `gen_udp:open/2` folds the complete option list while the
/// arguments remain rooted, then admits one prepared host descriptor.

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

#[dreamvm_bif_macro::bif(module = "inet_udp", name = "close", arity = 1, cost = 5)]
pub fn bif_inet_udp_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if matches!(
        args.with_term_ref(0, |value| value.as_port()),
        Ok(Ok(Some(_)))
    ) {
        return dreamvm_bif_traits::NativeOutcome::NotHandled;
    }
    let resource = args.with_term_ref(0, |socket| socket.retain_resource());
    let resource = match resource {
        Ok(Ok(resource)) => resource,
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_udp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(monitors) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_udp_close_raise(call, ExceptionSpec::RustPanic);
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
        close_selected_udp_resource(&resource, &monitors);
    }
    outcome
}

// ---------------------------------------------------------------------------
// gen_udp:close/1
// ---------------------------------------------------------------------------

/// Selected `gen_udp:close/1` keeps the exact resource allocation live until
/// its descriptor, active delivery, and monitor terminal are retired.

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "close", arity = 1, cost = 5)]
pub fn bif_udp_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if matches!(
        args.with_term_ref(0, |value| value.as_port()),
        Ok(Ok(Some(_)))
    ) {
        return dreamvm_bif_traits::NativeOutcome::NotHandled;
    }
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

    let Some(monitors) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_udp_close_raise(call, ExceptionSpec::RustPanic);
    };
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => {
            return selected_udp_close_raise(call, selected_udp_install_exception(failure));
        }
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        close_selected_udp_resource(&resource, &monitors);
    }
    outcome
}

fn selected_udp_close_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected inet BIF installs at most one terminal")
}

pub(crate) fn close_selected_udp_resource(
    resource: &dreamvm_term::ResourceRef,
    monitors: &crate::monitor::InetMonitorRegistry,
) {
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
        crate::tcp::notify_socket_down_atom(monitors, key, "normal");
    }
}

/// End everything parked on this socket. Idempotent.
///
/// Publishes the closed state *before* the notification so a receive that arms
/// its `Notified` after `notify_waiters` has already run still observes the
/// close from the flag rather than parking on a descriptor no BEAM process can
/// reach. See [`UdpInner::shutdown`] for why the wakeup is a broadcast.
pub(crate) fn udp_socket_close(inner: &UdpInner) {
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

// ---------------------------------------------------------------------------
// Owner-EOL sweep
// ---------------------------------------------------------------------------

/// Close and deregister all UDP sockets owned by `owner`, retaining its
/// immutable exit reason for socket monitors and returning the count closed.
/// Native backing closes synchronously without an entered Tokio runtime.
///
/// Called from the scheduler's process-exit path alongside
/// [`crate::close_owned_sockets_for_owner_with_owned_reason`] for TCP.
///
/// # Panics
///
/// Panics if `registry`'s socket mutex is poisoned.
pub fn close_owned_udp_for_owner_with_owned_reason(
    registry: &UdpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    reason: &dreamvm_term::OwnedTerm,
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

/// Parse the `{Host, Port}` destination shared by selected UDP send requests.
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

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 3, cost = 15)]
pub fn bif_udp_send_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 4, cost = 15)]
pub fn bif_udp_send_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            // gen_udp's two-field destination clause checks redundant PortZero
            // before inet_db lookup. Other host forms delegate to send/5 with
            // an empty ancillary list, whose lookup precedes address parsing.
            let pair = match args.with_term_ref(1, |value| value.tuple_arity()) {
                Ok(Ok(arity)) => arity == Some(2),
                _ => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
            };
            if pair {
                match args.with_term_ref(2, |value| value.integer_sign_magnitude()) {
                    Ok(Ok(dreamvm_bif_traits::RegionSetIntegerSignMagnitude::Nonnegative(0))) => {}
                    Ok(Ok(
                        dreamvm_bif_traits::RegionSetIntegerSignMagnitude::Nonnegative(_)
                        | dreamvm_bif_traits::RegionSetIntegerSignMagnitude::Negative(_)
                        | dreamvm_bif_traits::RegionSetIntegerSignMagnitude::PositiveOverflow
                        | dreamvm_bif_traits::RegionSetIntegerSignMagnitude::NegativeOverflow,
                    )) => return selected_udp_error_terminal(call, args, atom_einval()),
                    Ok(Ok(_)) => match args.with_term_ref(2, |value| value.class()) {
                        Ok(Ok(
                            dreamvm_term::LexicalTermClass::Nil
                            | dreamvm_term::LexicalTermClass::ListCell,
                        )) => {}
                        Ok(Ok(_)) => {
                            return selected_udp_close_raise(
                                call,
                                ExceptionSpec::ErrorName("if_clause"),
                            );
                        }
                        _ => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
                    },
                    _ => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
                }
            }
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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
        return Ok((
            expected_peer.clone(),
            Vec::new(),
            copy_datagram_bytes(&scratch[..bytes]),
        ));
    }
    loop {
        let (bytes, actual_peer) = socket.recv_from(scratch).await?;
        if same_endpoint(&actual_peer, expected_peer) {
            return Ok((
                actual_peer,
                Vec::new(),
                copy_datagram_bytes(&scratch[..bytes]),
            ));
        }
    }
}

// Lend the same selected event to the current descriptor callback. Reconnect
// state precedes descriptor selection; neither synchronous guard crosses await.
async fn udp_recv_canonical_datagram(
    inner: &UdpInner,
    socket: &Arc<crate::socket_descriptor::ClassicSocket>,
    passive: bool,
    scratch: &mut [u8],
) -> std::io::Result<ReceivedDatagram> {
    std::future::poll_fn(|cx| {
        let _active = inner
            .active_transition
            .lock()
            .expect("udp active transition poisoned");
        if (inner
            .active_budget
            .load(std::sync::atomic::Ordering::Acquire)
            == 0)
            != passive
        {
            return std::task::Poll::Pending;
        }
        let state = inner
            .reconnect
            .state
            .lock()
            .expect("udp reconnect state poisoned");
        socket.poll_datagram_input(cx, passive, |descriptor| {
            if passive {
                inner.passive_receive.attempted();
            }
            if let Some(peer) = &state.peer {
                if matches!(peer, Endpoint::Unix(_)) {
                    let bytes = nix::sys::socket::recv(
                        descriptor.as_raw_fd(),
                        scratch,
                        nix::sys::socket::MsgFlags::empty(),
                    )
                    .map_err(std::io::Error::from)?;
                    return Ok((
                        peer.clone(),
                        Vec::new(),
                        copy_datagram_bytes(&scratch[..bytes]),
                    ));
                }
                loop {
                    let (bytes, actual) =
                        crate::resource::recv_datagram_ordinal(descriptor.as_raw_fd(), scratch)?;
                    if same_endpoint(&actual, peer) {
                        return Ok((actual, Vec::new(), copy_datagram_bytes(&scratch[..bytes])));
                    }
                }
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if inner.receives_control() && descriptor.address(false)?.as_socket().is_some() {
                return udp_recv_control_datagram(descriptor.as_raw_fd(), scratch);
            }
            let (bytes, peer) =
                crate::resource::recv_datagram_ordinal(descriptor.as_raw_fd(), scratch)?;
            Ok((peer, Vec::new(), copy_datagram_bytes(&scratch[..bytes])))
        })
    })
    .await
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
    if !socket.is_inet() || !receive_control {
        let (bytes, peer) = socket.recv_from(scratch).await?;
        return Ok((peer, Vec::new(), copy_datagram_bytes(&scratch[..bytes])));
    }
    socket
        .async_io(Interest::READABLE, |descriptor| {
            udp_recv_control_datagram(descriptor, scratch)
        })
        .await
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn udp_recv_control_datagram(
    fd: std::os::fd::RawFd,
    scratch: &mut [u8],
) -> std::io::Result<ReceivedDatagram> {
    use nix::sys::socket::{ControlMessageOwned, MsgFlags, SockaddrStorage, recvmsg};

    let mut cmsg_buffer = nix::cmsg_space!(libc::c_int, u8, libc::c_int);
    let (peer, ancillary, bytes) = {
        let mut iov = [IoSliceMut::new(&mut scratch[..])];
        let message =
            recvmsg::<SockaddrStorage>(fd, &mut iov, Some(&mut cmsg_buffer), MsgFlags::empty())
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
    Ok((peer, ancillary, copy_datagram_bytes(&scratch[..bytes])))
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
    Ok((peer, Vec::new(), copy_datagram_bytes(&scratch[..bytes])))
}

/// Send one datagram with per-message IPv4 or IPv6 control values.
#[cfg(any(target_os = "linux", target_os = "android"))]
async fn udp_send_ancillary(
    socket: &DatagramSocket,
    destination: SocketAddr,
    data: &[u8],
    ancillary: SendAncillary,
) -> std::io::Result<usize> {
    {
        use nix::sys::socket::{ControlMessage, MsgFlags, SockaddrIn, SockaddrIn6, sendmsg};

        let iov = [IoSlice::new(data)];
        match destination {
            SocketAddr::V4(address) => {
                let dummy = 0_i32;
                let ttl = ancillary.ttl.map(i32::from);
                let mut controls =
                    std::array::from_fn::<_, 2, _>(|_| ControlMessage::Ipv4Ttl(&dummy));
                let mut count = 0;
                if let Some(value) = ttl.as_ref() {
                    controls[count] = ControlMessage::Ipv4Ttl(value);
                    count += 1;
                }
                if let Some(value) = ancillary.tos.as_ref() {
                    controls[count] = ControlMessage::Ipv4Tos(value);
                    count += 1;
                }
                sendmsg(
                    socket.as_raw_fd(),
                    &iov,
                    &controls[..count],
                    MsgFlags::empty(),
                    Some(&SockaddrIn::from(address)),
                )
                .map_err(nix_io_error)
            }
            SocketAddr::V6(address) => {
                let dummy = 0_i32;
                let tclass = ancillary.tclass.map(i32::from);
                let mut controls =
                    std::array::from_fn::<_, 1, _>(|_| ControlMessage::Ipv6TClass(&dummy));
                let mut count = 0;
                if let Some(value) = tclass.as_ref() {
                    controls[count] = ControlMessage::Ipv6TClass(value);
                    count += 1;
                }
                sendmsg(
                    socket.as_raw_fd(),
                    &iov,
                    &controls[..count],
                    MsgFlags::empty(),
                    Some(&SockaddrIn6::from(address)),
                )
                .map_err(nix_io_error)
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
async fn udp_send_ancillary(
    _socket: &DatagramSocket,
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
        match udp_send(inner, dest, &data).await {
            Ok(()) => return UdpTrapReply::Atom(atom_ok()),
            Err(e) => last_err = Some(e),
        }
    }
    UdpTrapReply::Error(classic_error_atom(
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
    if !socket.is_inet() {
        return UdpTrapReply::Error(atom_einval());
    }
    let inet_socket = socket.as_ref();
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
    UdpTrapReply::Error(classic_error_atom(
        &last_err.expect("non-empty destination list had an error"),
    ))
}

async fn udp_send(inner: &UdpInner, dest: &Endpoint, data: &[u8]) -> Result<(), std::io::Error> {
    let _io_guard = inner.lock_descriptor_io().await;
    let guard = inner.socket.lock().await;
    match &*guard {
        Some(sock) => {
            let n = sock.send_to(data, dest)?;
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

enum SelectedUdpRecvLength {
    Valid,
    Invalid,
    NotInteger,
}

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
/// the destination resumes. One accepted descriptor operation survives caller
/// death and discards its unclaimed result; another receive gets `ealready`.
/// Close, timeout, reconnect and active-reader handoff use the original socket.

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "recv", arity = 2, cost = 20)]
pub fn bif_udp_recv_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            match args.with_term_ref(1, selected_udp_recv_length) {
                Ok(Ok(SelectedUdpRecvLength::NotInteger)) => {
                    return selected_udp_close_raise(call, ExceptionSpec::FunctionClause);
                }
                Ok(Ok(_)) => {}
                Ok(Err(failure)) => return selected_udp_parse_raise(call, failure),
                Err(_) => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
            }
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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

/// Original UDP passive receive, retaining plain host data for raw receipts.
#[doc(hidden)]
pub struct PreparedClassicDatagramReceive {
    permit: crate::passive_receive::PassiveReceivePermit,
    inner: UdpInner,
    timeout: Option<u64>,
    binary_mode: bool,
    header: u32,
}

/// Raw inet driver result over the same descriptor receive implementation.
#[doc(hidden)]
pub struct ClassicDatagramRecvResult {
    io: Result<ReceivedDatagram, std::io::Error>,
    binary_mode: bool,
    header: u32,
}

impl PreparedClassicDatagramReceive {
    /// Complete the host operation independently of the waiting caller.
    pub async fn start(self) -> ClassicDatagramRecvResult {
        let Self {
            permit,
            inner,
            timeout,
            binary_mode,
            header,
        } = self;
        let io = classic_udp_receive_io(inner, timeout).await;
        drop(permit);
        ClassicDatagramRecvResult {
            io,
            binary_mode,
            header,
        }
    }
}

impl ClassicDatagramRecvResult {
    /// Build the original encoded peer prefix and payload without consuming it.
    ///
    /// # Errors
    /// Returns destination allocation or term preparation refusal.
    pub fn build_result<'build>(
        &self,
        builder: &mut dreamvm_term::TermBuilder<'build>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let (peer, ancillary, bytes) = match &self.io {
            Ok(result) => result,
            Err(error) => {
                return crate::selected_build::error(
                    builder,
                    if error.kind() == std::io::ErrorKind::TimedOut {
                        atom_timeout()
                    } else {
                        crate::classic_error::classic_error_atom(error)
                    },
                );
            }
        };
        let mut payload = if self.binary_mode {
            let mut copied = Vec::new();
            copied
                .try_reserve_exact(bytes.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            copied.extend_from_slice(bytes);
            crate::selected_build::binary_with_header(builder, copied, self.header)?
        } else {
            crate::selected_build::charlist(builder, bytes)?
        };
        for byte in encode_udp_port_peer(peer).into_iter().rev() {
            let byte = builder.small(i64::from(byte))?;
            payload = builder.cons(byte, payload)?;
        }
        if !ancillary.is_empty() {
            let mut tail = builder.nil()?;
            for item in ancillary.iter().rev() {
                let (name, value) = match item {
                    DatagramAncillary::Ttl(value) => ("ttl", value),
                    DatagramAncillary::Tos(value) => ("tos", value),
                    DatagramAncillary::TClass(value) => ("tclass", value),
                };
                let name = crate::selected_build::atom(builder, name)?;
                let value = builder.small(i64::from(*value))?;
                let item = builder.tuple(&[name, value])?;
                tail = builder.cons(item, tail)?;
            }
            payload = builder.tuple(&[payload, tail])?;
        }
        crate::selected_build::ok_value(builder, payload)
    }
}

pub(crate) fn prepare_classic_datagram_receive(
    socket: &Resource<UdpSocketState>,
    timeout: Option<u64>,
) -> Result<PreparedClassicDatagramReceive, erly_symbols::Atom> {
    if udp_is_active(socket) {
        return Err(atom_einval());
    }
    let (inner, binary_mode, header) = socket
        .with_value(|state| {
            (
                state.clone_inner(),
                state.binary_mode(),
                state.soft_opts().header,
            )
        })
        .map_err(|_| atom_closed())?;
    let permit = inner
        .passive_receive
        .acquire()
        .ok_or_else(|| erly_symbols::Atom::known("ealready"))?;
    Ok(PreparedClassicDatagramReceive {
        permit,
        inner,
        timeout,
        binary_mode,
        header,
    })
}

async fn classic_udp_receive_io(
    inner: UdpInner,
    timeout_ms: Option<u64>,
) -> Result<ReceivedDatagram, std::io::Error> {
    let closed = inner.shutdown.notified();
    tokio::pin!(closed);
    closed.as_mut().enable();
    if inner.is_closed() {
        return Err(socket_closed_error());
    }
    tokio::select! {
        biased;
        () = &mut closed => Err(socket_closed_error()),
        received = async {
            if matches!(inner.sock_handle.as_ref(), DatagramSocket::External(_)) {
                let receive = udp_recv(&inner, None);
                tokio::pin!(receive);
                let mut deadline = None;
                return std::future::poll_fn(|cx| {
                    use std::future::Future;
                    if let std::task::Poll::Ready(result) = receive.as_mut().poll(cx) {
                        return std::task::Poll::Ready(result);
                    }
                    if !inner.passive_receive.admission_pending()
                        && let Some(milliseconds) = timeout_ms
                    {
                        let timer = deadline.get_or_insert_with(|| Box::pin(tokio::time::sleep(
                            std::time::Duration::from_millis(milliseconds),
                        )));
                        if timer.as_mut().poll(cx).is_ready() {
                            return std::task::Poll::Ready(Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut, "timeout",
                            )));
                        }
                    }
                    std::task::Poll::Pending
                }).await;
            }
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
}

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
    let Some(permit) = inner.passive_receive.acquire() else {
        return selected_udp_error_terminal(call, args, erly_symbols::Atom::known("ealready"));
    };
    match crate::passive_receive::trap_receive(
        permit,
        classic_udp_receive_io(inner, timeout_ms),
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
            let payload = crate::selected_build::bytes(builder, data, binary_mode)?;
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
                classic_error_atom(&error)
            };
            crate::selected_build::error(builder, reason)?
        }
    };
    builder.select_result(result)
}

fn build_udp_recv_native_ip<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    address: IpAddr,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    crate::selected_build::ip(builder, address)
}

/// Off-slot completion uses the same output shape as the destination resume
/// recipe. It builds directly into the selected caller instead of creating an
/// owning `Term` or returning process storage from the worker.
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
                classic_error_atom(&error)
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

enum SelectedUdpRecvTimeout {
    Infinite,
    Finite(u64),
    Invalid,
}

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

/// Selected timed receive shares the descriptor-owned passive operation with
/// `recv/2`. Only its lexical length and deadline rules differ.

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "recv", arity = 3, cost = 20)]
pub fn bif_udp_recv_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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

// A passive future may retire after SETOPTS handed current input to active
// delivery. Its guard must not withdraw that current active selection.
struct UdpPassiveReadSelection<'a> {
    inner: &'a UdpInner,
    selection: Option<crate::socket_descriptor::ClassicReadSelection>,
}
impl Drop for UdpPassiveReadSelection<'_> {
    fn drop(&mut self) {
        let Some(selection) = self.selection.take() else {
            return;
        };
        let _active = self
            .inner
            .active_transition
            .lock()
            .expect("udp active transition poisoned");
        if self
            .inner
            .active_budget
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
        {
            selection.preserve_current();
        } else {
            drop(selection);
        }
    }
}

/// Receive one datagram for the passive path, ending early if the socket is
/// closed under the caller.
///
/// The close race covers the whole body, not just the receive: a passive caller
/// waiting for an active-reader handoff or descriptor reconnect is also parked;
/// the accepted operation must observe `gen_udp:close/1` at those boundaries.
async fn udp_recv(
    inner: &UdpInner,
    _max_len: Option<usize>,
) -> Result<ReceivedDatagram, std::io::Error> {
    let selection = if let DatagramSocket::External(socket) = inner.sock_handle.as_ref() {
        loop {
            let changed = inner.reconnect.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            inner.wait_active_reader_quiescent().await;
            let selection = {
                let _active = inner
                    .active_transition
                    .lock()
                    .expect("udp active transition poisoned");
                (inner
                    .active_budget
                    .load(std::sync::atomic::Ordering::Acquire)
                    == 0)
                    .then(|| socket.begin_receive())
            };
            if selection.is_some() {
                break selection;
            }
            changed.await;
        }
    } else {
        None
    };
    let _selection = UdpPassiveReadSelection { inner, selection };
    loop {
        if matches!(inner.sock_handle.as_ref(), DatagramSocket::External(_)) {
            let changed = inner.reconnect.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if inner
                .active_budget
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
            {
                changed.await;
                continue;
            }
        }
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
                    let (peer, ancillary, data) = match sock.as_ref() {
                        DatagramSocket::External(socket) => {
                            udp_recv_canonical_datagram(inner, socket, true, &mut scratch).await?
                        }
                        socket => {
                            udp_recv_datagram(
                                socket,
                                published_peer.as_ref(),
                                inner.receives_control(),
                                &mut scratch,
                            )
                            .await?
                        }
                    };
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

// ---------------------------------------------------------------------------
// gen_udp:controlling_process/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The raw driver already supplies a resolved endpoint. Retain this same
// reconnect body without a caller heap, result recipe or provider lookup.
pub(crate) fn linked_datagram_connect(
    inner: UdpInner,
    endpoint: Endpoint,
) -> Result<impl std::future::Future<Output = Result<(), erly_symbols::Atom>> + Send, ()> {
    let mut endpoints = Vec::new();
    endpoints.try_reserve_exact(1).map_err(|_| ())?;
    endpoints.push(endpoint);
    Ok(async move {
        match udp_reconnect_resolved(&inner, endpoints).await {
            UdpTrapReply::Atom(_) => Ok(()),
            UdpTrapReply::Error(reason) => Err(reason),
            UdpTrapReply::Ip(_) => unreachable!("reconnect returns its operation status"),
        }
    })
}

async fn udp_disconnect(inner: &UdpInner) -> UdpTrapReply {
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
    if !matches!(sock.as_ref(), DatagramSocket::Sctp(_)) {
        if inner.is_closed() {
            return UdpTrapReply::Error(atom_closed());
        }
        let _ = crate::raw_sockopt::disconnect_datagram_peer_ordinal(sock.as_raw_fd());
    }
    if !transition.publish(None) {
        return UdpTrapReply::Error(atom_closed());
    }
    drop(guard);
    drop(io_guard);
    transition.rearm();
    UdpTrapReply::Atom(atom_ok())
}

pub(crate) fn linked_datagram_disconnect(
    inner: UdpInner,
) -> Result<impl std::future::Future<Output = Result<(), erly_symbols::Atom>> + Send, ()> {
    Ok(async move {
        match udp_disconnect(&inner).await {
            UdpTrapReply::Atom(_) => Ok(()),
            UdpTrapReply::Error(reason) => Err(reason),
            UdpTrapReply::Ip(_) => unreachable!("disconnect returns its operation status"),
        }
    })
}

// gen_udp:connect/3
// ---------------------------------------------------------------------------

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

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "connect", arity = 3, cost = 15)]
pub fn bif_udp_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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
    if was_connected && sock.is_inet() {
        if inner.is_closed() {
            return UdpTrapReply::Error(atom_closed());
        }
        let _ = crate::raw_sockopt::disconnect_datagram_peer_ordinal(sock.as_raw_fd());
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
                    let _ = crate::raw_sockopt::disconnect_datagram_peer_ordinal(sock.as_raw_fd());
                }
                outcome = Some(Err(error));
            }
        }
    }
    let outcome = outcome.expect("non-empty destination list has an outcome");
    let reply = match &outcome {
        Ok(_) => UdpTrapReply::Atom(atom_ok()),
        Err(error) => UdpTrapReply::Error(classic_error_atom(error)),
    };
    if !transition.publish(outcome.ok()) {
        return UdpTrapReply::Error(atom_closed());
    }
    drop(guard);
    drop(io_guard);
    transition.rearm();
    reply
}

// ---------------------------------------------------------------------------
// gen_udp:send/2 -- connected send
// ---------------------------------------------------------------------------

/// Flatten full `iodata()` while the argument remains under its lexical root.
/// The selected walk uses an explicit owner stack, so nesting cannot consume
/// the native call stack. A binary is valid at the root or as an improper
/// list tail; integers are valid only as list heads.
fn selected_udp_send_iodata(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Vec<u8>, SelectedUdpOpenParseFailure> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let walk = selected_udp_projection(value.walk_selected(|event| match event {
        TermRefWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
        TermRefWalkEvent::Enter { edge, value } => {
            let step = match value.class() {
                Ok(dreamvm_term::LexicalTermClass::Nil) => Ok(RegionSetTermWalkControl::Skip),
                Ok(dreamvm_term::LexicalTermClass::ListCell) => {
                    Ok(RegionSetTermWalkControl::ListCell)
                }
                Ok(dreamvm_term::LexicalTermClass::Integer)
                    if matches!(edge, RegionSetTermWalkEdge::ListHead) =>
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
                                RegionSetTermWalkControl::Skip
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
                            .map(|()| RegionSetTermWalkControl::Skip)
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
                    RegionSetTermWalkControl::Stop
                }
            }
        }
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match walk {
        RegionSetTermWalkVisit::Complete { .. } => Ok(bytes),
        RegionSetTermWalkVisit::Cycle { .. } | RegionSetTermWalkVisit::Stopped { .. } => {
            Err(SelectedUdpOpenParseFailure::Badarg)
        }
    }
}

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

#[dreamvm_bif_macro::bif(module = "gen_udp", name = "send", arity = 2, cost = 15)]
pub fn bif_udp_send_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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
            Err(error) => UdpTrapReply::Error(classic_error_atom(&error)),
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
    if matches!(sock.as_ref(), DatagramSocket::Sctp(_)) {
        return Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP));
    }
    let sent = sock.send(&data)?;
    inner.stats.record_send(sent);
    Ok(())
}

// ---------------------------------------------------------------------------
// gen_udp:send/5 -- (Socket, Host, Port, AncData, Data)
// ---------------------------------------------------------------------------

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
        dreamvm_bif_traits::RegionSetListVisit::Proper { .. } => {
            Ok((!invalid).then_some(ancillary))
        }
        dreamvm_bif_traits::RegionSetListVisit::Improper { .. }
        | dreamvm_bif_traits::RegionSetListVisit::Stopped { .. }
        | dreamvm_bif_traits::RegionSetListVisit::Limit { .. }
        | dreamvm_bif_traits::RegionSetListVisit::Cycle { .. } => {
            Err(SelectedUdpOpenParseFailure::Badarg)
        }
    }
}

/// Selected ancillary send keeps address, iodata, and control parsing under
/// lexical roots. The worker receives only host values; the resumed caller
/// builds its `ok` or `{error, Reason}` terminal.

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
    let resource = match args.with_term_ref(0, crate::classic_port::selected_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            match args.with_term_ref(3, |value| value.class()) {
                Ok(Ok(
                    dreamvm_term::LexicalTermClass::Nil | dreamvm_term::LexicalTermClass::ListCell,
                )) => {}
                Ok(Ok(_)) => return selected_udp_close_raise(call, ExceptionSpec::FunctionClause),
                _ => return selected_udp_close_raise(call, ExceptionSpec::RustPanic),
            }
            return selected_udp_error_terminal(call, args, atom_closed());
        }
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

// ---------------------------------------------------------------------------
// inet:setopts/2 -- UDP socket multicast + active-mode extensions
// ---------------------------------------------------------------------------

/// Apply one already validated, detached classic inet option to this UDP
/// resource. The caller owns the reversed OTP option walk and stops on the
/// first reported driver error. This method never reads a process-local term.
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

pub(crate) enum SelectedUdpSetOpt {
    MulticastTtl(u32),
    MulticastLoop(bool),
    MulticastIf(u32),
    Membership {
        join: bool,
        membership: SelectedUdpMembership,
    },
}

pub(crate) fn apply_selected_udp_setopt(
    resource: &dreamvm_term::ResourceRef,
    option: &crate::tcp::SelectedInetSetOpt,
) -> Result<(), erly_symbols::Atom> {
    apply_selected_udp_setopt_with_passive(resource, option, None)
}

pub(crate) fn apply_selected_udp_setopt_with_passive(
    resource: &dreamvm_term::ResourceRef,
    option: &crate::tcp::SelectedInetSetOpt,
    passive: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
) -> Result<(), erly_symbols::Atom> {
    let socket = lookup_udp(resource).ok_or(atom_einval())?;
    if let crate::tcp::SelectedInetSetOpt::Sctp(option) = option {
        return crate::sctp::with_sctp_socket(resource, |descriptor| {
            crate::sctp_opts::apply_selected_open_option(descriptor, option)
        })
        .ok_or(atom_einval())?
        .map_err(|_| atom_einval());
    }
    if let crate::tcp::SelectedInetSetOpt::Action(crate::tcp::SetoptsEntry::Active(update)) = option
        && crate::sctp::is_live_sctp_socket(resource)
    {
        return crate::sctp::apply_selected_sctp_setopt_active(
            &socket,
            resource,
            *update,
            &socket_delivery::current_or_fallback(),
            passive,
        );
    }
    apply_original_udp_setopt_with_passive(
        &socket,
        resource,
        &socket_delivery::current_or_fallback(),
        option,
        passive,
    )
}

pub(crate) fn apply_original_udp_setopt_with_passive(
    socket: &Resource<UdpSocketState>,
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    option: &crate::tcp::SelectedInetSetOpt,
    mut passive: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
) -> Result<(), erly_symbols::Atom> {
    let inner = socket
        .with_value(|state| state.clone_inner())
        .map_err(|_| atom_einval())?;
    match option {
        crate::tcp::SelectedInetSetOpt::Udp(option) => {
            // inet_drv does not propagate kernel failures for these writes.
            // AF_UNIX has no IP multicast TTL/loop state to update.
            if inner.sock_handle.is_unix()
                && matches!(
                    option,
                    SelectedUdpSetOpt::MulticastTtl(_) | SelectedUdpSetOpt::MulticastLoop(_)
                )
            {
                return Ok(());
            }
            if !inner.sock_handle.is_inet() {
                return Err(atom_einval());
            }
            if let DatagramSocket::External(io) = inner.sock_handle.as_ref() {
                return io.with_descriptor(|descriptor| {
                    crate::classic_setopts::apply_multicast_external(descriptor, option)
                });
            }
            let original_fd = inner
                .sock_handle
                .owned_fd()
                .expect("owned datagram variant");
            let sock = socket2::SockRef::from(&original_fd);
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
                    let sock_ref = socket2::SockRef::from(&original_fd);
                    if sock.local_addr().is_ok_and(|address| {
                        address.as_socket().is_some_and(|address| address.is_ipv6())
                    }) {
                        let _ = sock_ref.set_multicast_if_v6(encoded.to_be());
                    } else {
                        let address = Ipv4Addr::from(encoded.to_be_bytes());
                        let _ = sock_ref.set_multicast_if_v4(&address);
                    }
                }
                SelectedUdpSetOpt::Membership { join, membership } => {
                    let is_v6 = sock.local_addr().is_ok_and(|address| {
                        address.as_socket().is_some_and(|address| address.is_ipv6())
                    });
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
                                    original_fd,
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
        crate::tcp::SelectedInetSetOpt::Sctp(_) => return Err(atom_einval()),
        crate::tcp::SelectedInetSetOpt::Kernel(kernel, soft) => {
            // These IP-level options propagate the kernel's rejection in
            // inet_drv. The shared best-effort setters cannot represent it.
            if inner.sock_handle.is_unix()
                && matches!(
                    kernel,
                    crate::tcp::ConnectKernelOpt::Tos(_)
                        | crate::tcp::ConnectKernelOpt::Ttl(_)
                        | crate::tcp::ConnectKernelOpt::RecvTos(_)
                        | crate::tcp::ConnectKernelOpt::RecvTtl(_)
                )
            {
                return Err(atom_einval());
            }
            let applied = inner.sock_handle.apply_option(kernel);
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
                        state.update_soft_opts(|opts| {
                            // inet_drv caps the implicit UDP buffer at its
                            // theoretical MTU, even if a previous hint grew it.
                            if let crate::tcp::SoftOptSet::RecbufHint(size) = soft
                                && !opts.buffer_explicit
                                && *size > (1 << 16)
                            {
                                opts.buffer = 1 << 16;
                            } else {
                                crate::tcp::apply_soft_opt(opts, soft);
                            }
                        })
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
                // Decide, register and arm as one step; see the TCP path.
                let serial = Arc::clone(&inner.active_transition);
                let _serial = serial
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (owner, delivery) = socket
                    .with_value(|state| (state.owner(), state.delivery_id()))
                    .map_err(|_| atom_einval())?;
                let current = delivery
                    .and_then(|id| deliveries.active_mode(id))
                    .unwrap_or(ActiveMode::Passive);
                let (mode, notify_passive) = crate::tcp::transition_active_mode(current, *update)
                    .map_err(|_| atom_einval())?;
                if let Some(owner) = owner {
                    if let Some(delivery) = delivery {
                        if !deliveries.arm(delivery, mode, owner.clone(), None) {
                            return Err(atom_einval());
                        }
                        inner.arm_budget(mode);
                    } else if mode.is_active() {
                        let handle =
                            tokio::runtime::Handle::try_current().map_err(|_| atom_no_runtime())?;
                        let delivery = deliveries
                            .register(
                                owner.clone(),
                                crate::classic_port::socket_identity(resource),
                                SocketKind::Udp,
                            )
                            .ok_or(atom_einval())?;
                        let (tx, rx) = std::sync::mpsc::channel();
                        if !deliveries.arm(delivery, mode, owner.clone(), Some(rx)) {
                            deliveries.deregister(delivery);
                            return Err(atom_einval());
                        }
                        inner.arm_budget(mode);
                        socket
                            .with_value(|state| state.set_delivery_id(delivery))
                            .map_err(|_| {
                                deliveries.deregister(delivery);
                                atom_einval()
                            })?;
                        spawn_udp_reader(
                            inner,
                            tx,
                            deliveries.waker_for_registration(delivery),
                            &handle,
                        );
                    }
                    if notify_passive {
                        if let Some(slot) = passive.as_mut() {
                            if let Some(notice) = slot.take() {
                                notice.commit();
                            }
                        } else {
                            deliveries.notify_passive(
                                owner,
                                crate::classic_port::socket_identity(resource),
                                SocketKind::Udp,
                            );
                        }
                    }
                }
            }
            crate::tcp::SetoptsEntry::Other => {}
        },
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// inet:gethostbyname/1,2
// ---------------------------------------------------------------------------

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
enum SelectedHostentReply {
    Found {
        name: String,
        want_v6: bool,
        addresses: Vec<IpAddr>,
    },
    Error(erly_symbols::Atom),
    SystemLimit,
}

struct SelectedHostentResume(SelectedHostentReply);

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

fn selected_hostent_resume(reply: SelectedHostentReply) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedHostentResume(reply))
}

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
                    let address = crate::selected_build::ip(builder, address)?;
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
        crate::address::parse_ipv6_strict(&name).map(IpAddr::V6)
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
enum SelectedInetIpArg {
    Direct(IpAddr),
    Name(String),
    Einval,
}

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

fn selected_inet_ip_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: UdpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        UdpTrapReply::Error(reason) => selected_udp_error_terminal(call, args, reason),
        UdpTrapReply::Ip(address) => call
            .return_built(args, &[], move |builder| {
                let address = crate::selected_build::ip(builder, address)?;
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

pub(crate) struct ClassicUdpBirthPlan {
    port: u16,
    options: OpenOpts,
    boot_probe: bool,
}
pub(crate) struct ClassicUdpBirthReady(PreparedSelectedUdpOpen);
impl ClassicUdpBirthReady {
    pub(crate) fn from_linked(
        io: DatagramSocket,
        context: crate::ClassicBirthContext,
        soft: crate::resource::SoftOpts,
        active: ActiveMode,
    ) -> Result<Self, crate::ClassicBirthFailure> {
        let state = UdpSocketState::with_mode(
            io,
            context.owner.clone(),
            soft.binary_mode != 0,
            context.accounting,
        );
        let state = match context.activity {
            Some(source) => state.with_classic_activity(source),
            None => state,
        };
        state.update_soft_opts(|stored| *stored = soft);
        let resource = Resource::new_unregistered(state);
        let socket = resource.as_resource_ref();
        let identity = context.identity.expect("original linked datagram Port");
        let delivery = if active.is_active() {
            match context.owner.clone() {
                Some(owner) => Some(
                    context
                        .deliveries
                        .register(owner, identity.clone(), SocketKind::Udp)
                        .ok_or(crate::ClassicBirthFailure::Raise(ExceptionSpec::Badarg))?,
                ),
                None => None,
            }
        } else {
            None
        };
        Ok(Self(PreparedSelectedUdpOpen {
            identity,
            deliveries: context.deliveries,
            resource: Some(resource),
            socket,
            delivery,
            owner: context.owner,
            active: Some(active),
            notify_passive: false,
            handle: context.handle,
        }))
    }

    pub(crate) fn resource(&self) -> &dreamvm_term::ResourceRef {
        &self.0.socket
    }
    pub(crate) fn activate(self) {
        self.0.activate();
    }
}
impl ClassicUdpBirthPlan {
    pub(crate) fn complete(
        self,
        context: crate::classic_birth::ClassicBirthContext,
    ) -> Result<ClassicUdpBirthReady, crate::classic_birth::ClassicBirthFailure> {
        match prepare_classic_udp_open(
            self.port,
            self.options,
            context.owner,
            context.accounting,
            context.deliveries,
            context.identity,
            context.activity,
        ) {
            SelectedUdpOpenResult::Ready(value) => Ok(ClassicUdpBirthReady(value)),
            SelectedUdpOpenResult::Error(value) => {
                Err(crate::classic_birth::ClassicBirthFailure::Error(value))
            }
            SelectedUdpOpenResult::Raise(value) if self.boot_probe => {
                let _ = value;
                Err(crate::classic_birth::ClassicBirthFailure::Error(
                    atom_eafnosupport(),
                ))
            }
            SelectedUdpOpenResult::Raise(value) => {
                Err(crate::classic_birth::ClassicBirthFailure::Raise(value))
            }
        }
    }
}
pub(crate) fn classic_udp_open_plan(
    args: BifArgs<'_>,
    arity: usize,
    boot_probe: bool,
) -> Result<ClassicUdpBirthPlan, ExceptionSpec> {
    let failure = |failure| match failure {
        SelectedUdpOpenParseFailure::Badarg => ExceptionSpec::Badarg,
        SelectedUdpOpenParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
        SelectedUdpOpenParseFailure::Corrupt => ExceptionSpec::RustPanic,
    };
    let port = args
        .with_term_ref(0, selected_udp_bind_port)
        .map_err(|_| ExceptionSpec::RustPanic)?
        .map_err(failure)?;
    let options = if arity == 1 {
        OpenOpts::default()
    } else {
        args.with_term_ref(1, selected_udp_open_options)
            .map_err(|_| ExceptionSpec::RustPanic)?
            .map_err(failure)?
    };
    Ok(ClassicUdpBirthPlan {
        port,
        options,
        boot_probe,
    })
}

/// Original UDP driver command bytes, dormant until canonical admission.
/// The upper owner retains the original caller tag through exact VM ETF
/// decode and admits a reply only when that tag is valid. Invalid ETF suppresses
/// the reply after the callback; truncated command framing fails the driver.
#[doc(hidden)]
pub struct PreparedClassicUdpCommand {
    inner: UdpInner,
    command: Vec<u8>,
    caller_tag_end: Option<usize>,
    payload: ClassicUdpPayloadState,
}

/// The accepted callback either replies to its original caller or fails its port.
#[doc(hidden)]
pub enum ClassicUdpCommandDisposition {
    /// Preserve the driver reply for its original admitted caller notice.
    Reply {
        /// The ordinary inet driver result.
        result: Result<(), erly_symbols::Atom>,
    },
    /// Truncated caller-tag framing requires canonical driver failure and port close.
    Fatal,
}

impl PreparedClassicUdpCommand {
    /// Borrow the exact flat input passed to the UDP driver callback.
    /// Caller-tag decoding and payload preparation do not replace this source.
    #[must_use]
    pub fn receive_command_bytes(&self) -> &[u8] {
        &self.command
    }

    /// Borrow the original caller tag without creating another owner.
    #[must_use]
    pub fn caller_tag_bytes(&self) -> Option<&[u8]> {
        self.caller_tag_end.and_then(|end| self.command.get(2..end))
    }

    /// Retire original byte custody on pre-effect refusal or cancellation.
    #[must_use]
    pub fn into_command(self) -> Vec<u8> {
        self.command
    }

    /// Return the original callback source for pre-effect activity admission.
    #[must_use]
    pub fn activity_source(&self) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.inner.classic_activity.as_ref()
    }
}

/// Resolve only the same backing already qualified by the canonical table.
/// This constructor performs no host effect, counter change, or worker poll.
///
/// # Errors
/// Returns the unchanged original command if the typed resource is unavailable.
#[doc(hidden)]
pub fn prepare_classic_udp_command(
    resource: &crate::ClassicPortResource,
    command: Vec<u8>,
) -> Result<PreparedClassicUdpCommand, Vec<u8>> {
    let crate::classic_port::ClassicResource::Datagram(socket) = resource.original_resource()
    else {
        return Err(command);
    };
    let Ok(inner) = socket.with_value(UdpSocketState::clone_inner) else {
        return Err(command);
    };
    if inner.classic_activity.is_none() {
        return Err(command);
    }
    let caller_tag_end = command.get(..2).and_then(|bytes| {
        let length = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        let end = length.checked_add(2)?;
        (end <= command.len()).then_some(end)
    });
    Ok(PreparedClassicUdpCommand {
        inner,
        command,
        caller_tag_end,
        payload: ClassicUdpPayloadState::Pending,
    })
}

#[derive(Clone, Copy)]
enum ClassicUdpControl {
    Tos(i32),
    Ttl(i32),
    TClass(i32),
}

struct ClassicUdpPayload {
    destination: Endpoint,
    controls: [Option<ClassicUdpControl>; 2],
    body_start: usize,
}

enum ClassicUdpPayloadState {
    Pending,
    Ready(ClassicUdpPayload),
    Rejected(erly_symbols::Atom),
}

impl PreparedClassicUdpCommand {
    /// Qualify the driver payload while preserving the original command on refusal.
    /// This allocates only an admitted Unix address, never an ancillary encoder.
    ///
    /// # Errors
    /// Returns unit on Unix address storage refusal; all source bytes survive.
    #[allow(
        clippy::result_unit_err,
        reason = "the original payload reports only retryable Unix address storage refusal"
    )]
    pub fn prepare_payload(&mut self) -> Result<(), ()> {
        if !matches!(self.payload, ClassicUdpPayloadState::Pending) {
            return Ok(());
        }
        let Some(caller_tag_end) = self.caller_tag_end else {
            return Ok(());
        };
        let parsed = parse_classic_udp_payload(&self.inner, &self.command, caller_tag_end)?;
        self.payload = match parsed {
            Ok(payload) => ClassicUdpPayloadState::Ready(payload),
            Err(reason) => ClassicUdpPayloadState::Rejected(reason),
        };
        Ok(())
    }

    /// Start only after original caller reply and activity storage are admitted.
    /// A malformed ETF tag suppresses its reply in the upper owner, but does
    /// not reject this callback. Only truncated command framing is fatal.
    ///
    /// # Errors
    /// Returns this same source if payload preparation has not completed.
    #[allow(
        clippy::result_large_err,
        reason = "pre-effect refusal returns the same command source without allocating"
    )]
    pub fn start_after_caller_admission(
        self,
    ) -> Result<
        impl std::future::Future<Output = ClassicUdpCommandDisposition> + Send + 'static,
        Self,
    > {
        if self.caller_tag_end.is_some() && matches!(self.payload, ClassicUdpPayloadState::Pending)
        {
            return Err(self);
        }
        Ok(async move {
            // io.c accounts the ORIGINAL accepted vector, even when the
            // driver subsequently fails caller decoding or rejects payload.
            if let Some(source) = self.inner.classic_activity.as_ref() {
                source.record_driver_output(self.command.len());
            }
            if self.caller_tag_end.is_none() {
                return ClassicUdpCommandDisposition::Fatal;
            }
            let result = match self.payload {
                ClassicUdpPayloadState::Rejected(reason) => Err(reason),
                ClassicUdpPayloadState::Ready(payload) => {
                    let command = &self.command[payload.body_start..];
                    run_classic_udp_payload(&self.inner, payload, command).await
                }
                ClassicUdpPayloadState::Pending => Err(atom_einval()),
            };
            ClassicUdpCommandDisposition::Reply { result }
        })
    }
}

fn parse_classic_udp_payload(
    inner: &UdpInner,
    command: &[u8],
    caller_tag_end: usize,
) -> Result<Result<ClassicUdpPayload, erly_symbols::Atom>, ()> {
    let reject = || Ok(Err(atom_einval()));
    let Some(bytes) = command.get(caller_tag_end..) else {
        return reject();
    };
    let Some(&tag) = bytes.first() else {
        return reject();
    };
    let (destination, address_len) = match tag {
        1 => {
            let Some(raw) = bytes.get(..7) else {
                return reject();
            };
            let port = u16::from_be_bytes([raw[1], raw[2]]);
            (
                Endpoint::Inet(SocketAddr::V4(std::net::SocketAddrV4::new(
                    Ipv4Addr::new(raw[3], raw[4], raw[5], raw[6]),
                    port,
                ))),
                7,
            )
        }
        2 => {
            let Some(raw) = bytes.get(..27) else {
                return reject();
            };
            let port = u16::from_be_bytes([raw[1], raw[2]]);
            let mut ip = [0_u8; 16];
            ip.copy_from_slice(&raw[3..19]);
            let flow = u32::from_be_bytes([raw[19], raw[20], raw[21], raw[22]]);
            let scope = u32::from_be_bytes([raw[23], raw[24], raw[25], raw[26]]);
            (
                Endpoint::Inet(SocketAddr::V6(std::net::SocketAddrV6::new(
                    Ipv6Addr::from(ip),
                    port,
                    flow,
                    scope,
                ))),
                27,
            )
        }
        3 | 4 => {
            let Some(raw) = bytes.get(..3) else {
                return reject();
            };
            let port = u16::from_be_bytes([raw[1], raw[2]]);
            let ip = match inner.sock_handle.local_endpoint() {
                Some(Endpoint::Inet(SocketAddr::V4(_))) => std::net::IpAddr::V4(if tag == 3 {
                    Ipv4Addr::UNSPECIFIED
                } else {
                    Ipv4Addr::LOCALHOST
                }),
                Some(Endpoint::Inet(SocketAddr::V6(_))) => std::net::IpAddr::V6(if tag == 3 {
                    Ipv6Addr::UNSPECIFIED
                } else {
                    Ipv6Addr::LOCALHOST
                }),
                _ => return reject(),
            };
            (Endpoint::Inet(SocketAddr::new(ip, port)), 3)
        }
        5 => {
            let Some(&length) = bytes.get(1) else {
                return reject();
            };
            let length = usize::from(length);
            let Some(path) = bytes.get(2..2 + length) else {
                return reject();
            };
            // Linux sockaddr_un has 108 path bytes. Filesystem paths also
            // need a terminating NUL; abstract paths preserve all bytes.
            if length + usize::from(path.first() != Some(&0)) > 108 {
                return reject();
            }
            let mut owned = Vec::new();
            owned.try_reserve_exact(length).map_err(|_| ())?;
            owned.extend_from_slice(path);
            (Endpoint::Unix(owned), 2 + length)
        }
        _ => return Ok(Err(erly_symbols::Atom::known("eafnosupport"))),
    };
    let Some(size) = bytes.get(address_len..address_len + 4) else {
        return reject();
    };
    let ancillary_len = u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize;
    let Some(ancillary_end) = (address_len + 4).checked_add(ancillary_len) else {
        return reject();
    };
    let Some(ancillary) = bytes.get(address_len + 4..ancillary_end) else {
        return reject();
    };
    let mut controls = [None; 2];
    if !ancillary_len.is_multiple_of(5) || ancillary_len / 5 > 2 {
        return reject();
    }
    for (slot, raw) in controls.iter_mut().zip(ancillary.as_chunks::<5>().0) {
        let value = i32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]);
        *slot = Some(match raw[0] {
            9 => ClassicUdpControl::Tos(value),
            46 => ClassicUdpControl::Ttl(value),
            41 => ClassicUdpControl::TClass(value),
            _ => return reject(),
        });
    }
    Ok(Ok(ClassicUdpPayload {
        destination,
        controls,
        body_start: caller_tag_end + ancillary_end,
    }))
}

async fn run_classic_udp_payload(
    inner: &UdpInner,
    payload: ClassicUdpPayload,
    command: &[u8],
) -> Result<(), erly_symbols::Atom> {
    let _io = inner.lock_descriptor_io().await;
    let guard = inner.socket.lock().await;
    let Some(socket) = &*guard else {
        return Err(atom_einval());
    };
    if inner.is_closed() {
        return Err(atom_einval());
    }
    let result = if payload.controls[0].is_some() {
        let destination = inner.connected_peer().unwrap_or(payload.destination);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        inner.stats.record_send(command.len());
        send_classic_udp_controls(socket.as_ref(), &destination, command, payload.controls).await
    } else if inner.connected_peer().is_some() {
        inner.stats.record_send(command.len());
        match socket.as_ref() {
            DatagramSocket::Sctp(_) => return Err(atom_einval()),
            socket => socket.send(command),
        }
    } else {
        inner.stats.record_send(command.len());
        socket.send_to(command, &payload.destination)
    };
    match result {
        Ok(_) => Ok(()),
        Err(error) => Err(classic_error_atom(&error)),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
async fn send_classic_udp_controls(
    socket: &DatagramSocket,
    destination: &Endpoint,
    bytes: &[u8],
    controls: [Option<ClassicUdpControl>; 2],
) -> std::io::Result<usize> {
    let fd = match socket {
        DatagramSocket::External(socket) => socket.as_raw_fd(),
        DatagramSocket::Inet(socket) => socket.as_raw_fd(),
        DatagramSocket::Unix(socket) => socket.as_raw_fd(),
        DatagramSocket::Sctp(_) => return Err(std::io::Error::from_raw_os_error(libc::EINVAL)),
    };
    let send = || {
        use nix::sys::socket::{
            ControlMessage, MsgFlags, SockaddrIn, SockaddrIn6, UnixAddr, sendmsg,
        };
        let dummy = 0_i32;
        // OTP inet_drv.c compile_ancillary_data passes IP_TOS as the original
        // int. The safe host API takes a byte, so reject rather than truncate
        // an out-of-range int into a different successful datagram.
        let mut tos = [0_u8; 2];
        for (index, control) in controls.iter().enumerate() {
            if let Some(ClassicUdpControl::Tos(value)) = control {
                tos[index] = u8::try_from(*value)
                    .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
            }
        }
        let mut native = std::array::from_fn::<_, 2, _>(|_| ControlMessage::Ipv4Ttl(&dummy));
        let mut count = 0;
        for (index, control) in controls.iter().enumerate() {
            if let Some(control) = control {
                native[count] = match control {
                    ClassicUdpControl::Tos(_) => ControlMessage::Ipv4Tos(&tos[index]),
                    ClassicUdpControl::Ttl(value) => ControlMessage::Ipv4Ttl(value),
                    ClassicUdpControl::TClass(value) => ControlMessage::Ipv6TClass(value),
                };
                count += 1;
            }
        }
        let iov = [IoSlice::new(bytes)];
        match destination {
            Endpoint::Inet(SocketAddr::V4(address)) => sendmsg(
                fd,
                &iov,
                &native[..count],
                MsgFlags::empty(),
                Some(&SockaddrIn::from(*address)),
            ),
            Endpoint::Inet(SocketAddr::V6(address)) => sendmsg(
                fd,
                &iov,
                &native[..count],
                MsgFlags::empty(),
                Some(&SockaddrIn6::from(*address)),
            ),
            Endpoint::Unix(path) => {
                use std::os::unix::ffi::OsStrExt;
                let address = if path.first() == Some(&0) {
                    UnixAddr::new_abstract(&path[1..])
                } else {
                    let end = path
                        .iter()
                        .position(|byte| *byte == 0)
                        .unwrap_or(path.len());
                    UnixAddr::new(std::ffi::OsStr::from_bytes(&path[..end]))
                }
                .map_err(nix_io_error)?;
                sendmsg(
                    fd,
                    &iov,
                    &native[..count],
                    MsgFlags::empty(),
                    Some(&address),
                )
            }
        }
        .map_err(nix_io_error)
    };
    send()
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
async fn send_classic_udp_controls(
    _socket: &DatagramSocket,
    _destination: &Endpoint,
    _bytes: &[u8],
    _controls: [Option<ClassicUdpControl>; 2],
) -> std::io::Result<usize> {
    Err(std::io::Error::from_raw_os_error(libc::EINVAL))
}

#[cfg(test)]
mod classic_error_tests {
    use super::{classic_error_atom, setopt_error_atom};

    fn reason(code: i32) -> String {
        classic_error_atom(&std::io::Error::from_raw_os_error(code))
            .as_str()
            .to_string()
    }

    /// `inet_drv.c` names every send error with `erl_errno_id`, so an
    /// oversized datagram answers `{error, emsgsize}` like TCP does.
    #[test]
    fn oversized_datagram_is_emsgsize() {
        assert_eq!(reason(libc::EMSGSIZE), "emsgsize");
    }

    /// Only the setopts path folds failures onto `einval`
    /// (`inet_ctl` `INET_REQ_SETOPTS`); other paths keep the errno name.
    #[test]
    fn missing_protocol_option_keeps_its_name_outside_setopts() {
        assert_eq!(reason(libc::ENOPROTOOPT), "enoprotoopt");
    }

    #[test]
    fn failed_option_set_is_einval() {
        for code in [libc::ENOPROTOOPT, libc::EINVAL] {
            let error = std::io::Error::from_raw_os_error(code);
            assert_eq!(setopt_error_atom(&error).as_str(), "einval");
        }
    }
}

#[cfg(test)]
mod concurrent_active_tests {
    use super::*;
    use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
    use dreamvm_term::VmIdentityDomain;
    use std::net::{IpAddr, Ipv4Addr};

    #[tokio::test]
    async fn canonical_udp_birth_keeps_one_owned_source_and_native_provider() {
        let options = OpenOpts::default();
        let canonical = match bind_selected_udp_socket(0, &options, true) {
            Ok(socket) => socket,
            Err(_) => panic!("canonical UDP bind"),
        };
        let DatagramSocket::External(source) = &canonical else {
            panic!("canonical Port retains mutable original descriptor")
        };
        assert!(
            !source.prebound(),
            "birth still owns its original descriptor"
        );
        let Some(Endpoint::Inet(address)) = canonical.local_endpoint() else {
            panic!("original bound endpoint")
        };
        let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender
            .send_to(b"original", (Ipv4Addr::LOCALHOST, address.port()))
            .await
            .unwrap();
        let mut bytes = [0; 32];
        let (length, _) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            canonical.recv_from(&mut bytes),
        )
        .await
        .expect("original receive deadline")
        .expect("original descriptor receives");
        assert_eq!(&bytes[..length], b"original");
        assert!(matches!(
            bind_selected_udp_socket(0, &options, false),
            Ok(DatagramSocket::Inet(_))
        ));

        let local = OpenOpts {
            local_family: true,
            ..OpenOpts::default()
        };
        let canonical_local = match bind_selected_udp_socket(0, &local, true) {
            Ok(socket) => socket,
            Err(_) => panic!("canonical local UDP bind"),
        };
        assert!(canonical_local.is_unix());
        assert!(matches!(canonical_local, DatagramSocket::External(_)));
        assert!(matches!(
            bind_selected_udp_socket(0, &local, false),
            Ok(DatagramSocket::Unix(_))
        ));
    }

    fn canonical_passive_socket() -> Resource<UdpSocketState> {
        let socket = match bind_selected_udp_socket(0, &OpenOpts::default(), true) {
            Ok(socket) => socket,
            Err(_) => panic!("canonical UDP bind"),
        };
        Resource::new_unregistered(UdpSocketState::with_mode(
            socket,
            None,
            true,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        ))
    }

    #[tokio::test]
    async fn canonical_zero_deadline_follows_original_receive_attempt() {
        let socket = canonical_passive_socket();
        let inner = socket.with_value(UdpSocketState::clone_inner).unwrap();
        let Some(Endpoint::Inet(address)) = inner.sock_handle.local_endpoint() else {
            panic!("bound original endpoint")
        };
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sender
            .send_to(b"ready", (Ipv4Addr::LOCALHOST, address.port()))
            .unwrap();
        let ready = prepare_classic_datagram_receive(&socket, Some(0)).unwrap();
        assert!(inner.passive_receive.admission_pending());
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), ready.start())
            .await
            .expect("original ready receive deadline");
        assert_eq!(result.io.unwrap().2, b"ready");
        let empty = prepare_classic_datagram_receive(&socket, Some(0)).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), empty.start())
            .await
            .expect("original empty receive deadline");
        assert_eq!(result.io.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(inner.passive_receive.acquire().is_some());
        udp_socket_close(&inner);
    }

    #[tokio::test]
    async fn canonical_passive_receive_retires_original_active_reader_attempt() {
        let socket = canonical_passive_socket();
        let inner = socket.with_value(UdpSocketState::clone_inner).unwrap();
        inner.arm_budget(ActiveMode::True);
        let (tx, _rx) = std::sync::mpsc::channel();
        spawn_udp_reader(
            inner.clone(),
            tx,
            socket_delivery::waker(),
            &tokio::runtime::Handle::current(),
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if inner.reconnect.state.lock().unwrap().reader_receiving {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("original active attempt admitted");
        {
            let _active = inner.active_transition.lock().unwrap();
            inner.arm_budget(ActiveMode::Passive);
        }
        let receive = prepare_classic_datagram_receive(&socket, Some(0)).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), receive.start())
            .await
            .expect("original passive handoff deadline");
        assert_eq!(result.io.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(!inner.reconnect.state.lock().unwrap().reader_receiving);
        assert!(inner.passive_receive.acquire().is_some());
        udp_socket_close(&inner);
    }

    #[tokio::test]
    async fn canonical_passive_retirement_preserves_current_active_selection() {
        use std::future::Future;
        let resource = canonical_passive_socket();
        let inner = resource.with_value(UdpSocketState::clone_inner).unwrap();
        let mut receive = Box::pin(udp_recv(&inner, None));
        std::future::poll_fn(|cx| {
            assert!(receive.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        {
            let _active = inner.active_transition.lock().unwrap();
            inner.arm_budget(ActiveMode::True);
        }
        drop(receive);
        let DatagramSocket::External(socket) = inner.sock_handle.as_ref() else {
            panic!("canonical descriptor")
        };
        assert!(socket.has_selected_read());
        let Some(Endpoint::Inet(address)) = inner.sock_handle.local_endpoint() else {
            panic!("bound original endpoint")
        };
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        sender
            .send_to(b"active", (Ipv4Addr::LOCALHOST, address.port()))
            .unwrap();
        let mut scratch = [0; 32];
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            udp_recv_canonical_datagram(&inner, socket, false, &mut scratch),
        )
        .await
        .expect("active callback deadline")
        .unwrap();
        assert_eq!(result.2, b"active");
        udp_socket_close(&inner);
    }

    /// Two processes set `{active, 2}` on a never-active socket at once. The
    /// socket keeps one registration and one reader, and the counts add up.
    #[test]
    fn concurrent_first_active_setopts_share_one_registration_and_accumulate() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime");
        let identity = VmIdentityDomain::new();
        let deliveries = Arc::new(SocketDeliveryRegistry::new(identity.clone()));
        let udp_registry = Arc::new(UdpRegistry::new());
        dreamvm_resources::socket_delivery::set_current_registry(Arc::clone(&deliveries));
        set_current_udp_registry(Arc::clone(&udp_registry));
        let owner = identity.mint_pid(91, 0).expect("owner");
        let option = crate::tcp::SelectedInetSetOpt::Action(crate::tcp::SetoptsEntry::Active(
            crate::tcp::ParsedActiveOpt::Delta(2),
        ));

        for round in 0..200 {
            let socket = runtime
                .block_on(tokio::net::UdpSocket::bind(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    0,
                )))
                .expect("bind UDP fixture");
            let state = Resource::new_unregistered(UdpSocketState::with_mode(
                DatagramSocket::Inet(socket),
                Some(owner.clone()),
                false,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            ));
            let (_, resource) = register_udp(state.clone());
            let before = deliveries.registration_count();
            let barrier = Arc::new(std::sync::Barrier::new(2));
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    scope.spawn(|| {
                        let _runtime = runtime.enter();
                        barrier.wait();
                        apply_original_udp_setopt_with_passive(
                            &state,
                            &resource,
                            &deliveries,
                            &option,
                            None,
                        )
                        .expect("active setopt");
                    });
                }
            });
            assert_eq!(
                deliveries.registration_count(),
                before + 1,
                "round {round}: one registration per socket"
            );
            let id = state
                .with_value(|state| state.delivery_id())
                .unwrap()
                .expect("armed socket has a delivery id");
            assert_eq!(
                deliveries.active_mode(id),
                Some(dreamvm_resources::socket_delivery::ActiveMode::Multi(4)),
                "round {round}: both deltas land on the one registration"
            );
        }
        clear_current_udp_registry();
        dreamvm_resources::socket_delivery::clear_current_registry();
    }
}
