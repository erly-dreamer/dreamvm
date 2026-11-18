//! Active-mode socket-message delivery registry.
//!
//! A per-VM registry that bridges `dreamvm-bif-inet` socket reader tasks to
//! the scheduler's mailbox delivery loop (`dreamvm-sched`). It is the socket
//! analogue of `dreamvm_port::PortTable::drain_port_messages`.
//!
//! Each VM environment owns one [`SocketDeliveryRegistry`] inside an `Arc`,
//! shared by its scheduler siblings. A scheduler installs that Arc into the
//! slot-scoped thread-local registry at the top of every dispatch slot and
//! clears it at the bottom, alongside the other VM-scoped runtime handles. Two VMs
//! in the same process see distinct registration ids, distinct buffered
//! messages, and never cross-deliver. Off-slot callers use a per-thread
//! fallback.
//!
//! # Placement
//!
//! Active-mode delivery has two ends in different crates:
//!
//! - The **producer** is a tokio reader task spawned by `inet:setopts` when
//!   `{active, once | true | N}` is set.
//!   It reads the socket's read half and pushes [`SocketMessage`] values onto a
//!   channel.
//! - The **consumer** is the scheduler's `run_one`, which drains the
//!   channel, converts each message to a BEAM mailbox term
//!   (`{tcp, Socket, Data}`, ...), enqueues it to the owner's mailbox, and wakes
//!   a parked owner.
//!
//! The producer and consumer crates cannot depend on each other:
//! `dreamvm-bif-inet` cannot depend on `dreamvm-sched`. This crate is the
//! lowest shared home both sides already depend on. A socket is a long-lived
//! `Resource<T>` whose async lifecycle this crate already exists to coordinate
//! (see the crate-level docs on the explicit-close and `Drop` hook). The
//! registry is therefore the natural shared home: producers and the consumer
//! all reach it downward, with no inverted edge.
//!
//! # Sans-IO
//!
//! This module holds a `std::sync::mpsc::Receiver` and an active-mode state
//! machine. No Tokio, no sockets, no `.await`. The tokio reader task that feeds
//! the channel lives in `dreamvm-bif-inet`; the `std::sync::mpsc::Sender` it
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
//! OTP: `INET_CHECK_ACTIVE_TO_PASSIVE` decrements the active state on
//! each delivered data message.

#[cfg(not(loom))]
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;

// Under `cfg(loom)` the Arc + Mutex are replaced by loom's model-checked
// equivalents so the concurrency harness can explore all interleavings of
// `register` / `drain` / `arm` calls from concurrent threads. In normal builds
// these are the standard `std::sync` primitives with zero overhead.
#[cfg(not(loom))]
use std::sync::{Arc, Mutex};
// Under loom both the shared `Arc<Mutex<..>>` refcount and the lock must be
// loom's instrumented types: the registry's `wakers` field is an
// `Arc<Mutex<..>>` cloned across threads in production code (not just the test
// crate), so `Arc::clone` here needs loom's `Arc` to model the atomic refcount.
#[cfg(loom)]
use loom::sync::{Arc, Mutex};

use dreamvm_error::{
    DeferredMessageBuildDisposition, DeferredMessageBuilder, PreparedDeferredMessageBuild,
};
use dreamvm_term::{
    BuiltTerm, ExecutionWord, OwnedBinaryBytes, PreparedTermBuildPlan, RegionSetTermBuildRejection,
    ResourceRef, TermBuilder,
};
use dreamvm_term::{Pid, VmIdentityDomain};

use crate::http_delivery::HttpParsed;
use crate::native_message_inbox::DrainDisposition;

/// The exact socket identity published in an active delivery.
/// Classic inet sockets use their canonical VM port; modern and native
/// resource APIs retain the same resource identity they already publish.
#[derive(Clone)]
pub enum SocketIdentity {
    /// Canonical classic socket port.
    Port(dreamvm_term::Port),
    /// Existing modern or native resource identity.
    Resource(ResourceRef),
}

impl From<ResourceRef> for SocketIdentity {
    fn from(resource: ResourceRef) -> Self {
        Self::Resource(resource)
    }
}
impl From<&ResourceRef> for SocketIdentity {
    fn from(resource: &ResourceRef) -> Self {
        Self::Resource(resource.clone())
    }
}

impl From<&SocketIdentity> for SocketIdentity {
    fn from(identity: &SocketIdentity) -> Self {
        identity.clone()
    }
}

impl SocketIdentity {
    fn accepts_domain(&self, domain: &VmIdentityDomain) -> bool {
        match self {
            Self::Port(port) => port.local_parts(domain).is_some(),
            Self::Resource(_) => true,
        }
    }
    fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Port(left), Self::Port(right)) => left == right,
            (Self::Resource(left), Self::Resource(right)) => left.ptr_eq(right),
            _ => false,
        }
    }
    pub(crate) fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Port(port) => builder.port(port),
            Self::Resource(resource) => builder.resource(resource),
        }
    }
}

/// Maximum list payload cells built by one selected socket-delivery slice.
///
/// One byte becomes one cons cell and costs one reduction. The complete byte
/// vector remains process owned, so this bounds each turn without imposing a
/// total message-size cap.
pub(crate) const SOCKET_CHARLIST_CELLS_PER_SLICE: usize = 256;

/// A datum produced by a socket reader task, awaiting delivery to the owner.
///
/// The variants are transport-agnostic; the wrapping atom is selected by the
/// registration's [`SocketKind`]. The selected producer is `dreamvm-bif-inet`.
/// The `Ssl` kind still names the registry's SSL message shape, but loaded OTP
/// `ssl.beam` does not register a native SSL reader here.
///
/// OTP shapes: `{tcp, S, Data}` (`tcp_message`),
/// `{tcp_closed, S}` (`tcp_closed_message`), `{tcp_error, S, Reason}`
/// (`tcp_error_message`). SSL mirrors these as `{ssl, S, Data}` /
/// `{ssl_closed, S}` / `{ssl_error, S, Reason}`. UDP delivers
/// `{udp, S, IP, Port, Data}` (the `gen_udp` active-mode shape).
#[derive(Debug, Clone)]
pub enum SocketMessage {
    /// Inbound bytes arrived from the peer (TCP / SSL).
    Data(Vec<u8>),
    /// Classic inet data delivered through the port protocol.
    ///
    /// `{deliver, port}` bypasses the transport-tagged term builders and emits
    /// `{Socket, {data, Payload}}`. `list` and `header` preserve the driver's
    /// `driver_output2` / `driver_output_binary` payload split. TCP carries its
    /// de-framed body here; UDP prepends the driver's encoded peer address.
    PortData {
        /// Bytes passed to the classic port-data delivery function.
        data: Vec<u8>,
        /// Whether the whole payload is a byte list.
        list: bool,
        /// Leading byte-list length in binary mode.
        header: u32,
    },
    /// A typed BINARY-mode frame produced by the socket BIF crate's length/line
    /// framing machine (active-mode `{packet, N | line | sunrm | tpkt | asn1 |
    /// cdr | fcgi}` delivery). The destination builds the exact payload shape:
    /// a binary when `header == 0`, a proper byte list when `header > data.len()`,
    /// or an improper byte-list prefix with a binary tail otherwise.
    ///
    /// Keeping bytes and the header split typed lets the selected scheduler
    /// construct every list cell under the owner process instead of carrying a
    /// detached raw term across the reader boundary.
    Framed {
        /// One complete de-framed packet.
        data: Vec<u8>,
        /// Number of leading bytes rendered as list cells in binary mode.
        header: u32,
    },
    /// A de-framed `{mode, list}` payload carried as RAW BYTES, so its charlist
    /// cons spine is built by the destination delivery path with the owner
    /// process's heap installed, rather than pre-built off-slot on the reader
    /// task (which strands it in the immortal
    /// `Box`-RAII form the Cheney GC never reclaims: the active-mode analogue of
    /// the passive-receive leak). Binary-mode framings keep [`Self::Framed`]
    /// (their payload is an `Arc`-backed binary, freed on drop). Spends one
    /// active-mode credit exactly like `Framed` / `Data`.
    FramedList(Vec<u8>),
    /// A `{packet, http | http_bin}` payload carried as the PARSED STRUCTURE
    /// ([`HttpParsed`]) plus the http-vs-http_bin flag, so the
    /// `{http_request, ...}` tuple -- and, in `http` (charlist) mode, its string
    /// fields' cons spines -- are built by an owner-process continuation, in
    /// bounded slices with the owner's young `Region` installed. Building the
    /// charlist strings off-slot on the reader task would strand them in the
    /// immortal `Box`-RAII form the Cheney GC never reclaims. This is the HTTP
    /// analogue of the [`Self::FramedList`] list-mode leak. `http_bin` payloads
    /// are binaries and were already leak-safe, and use the destination's direct
    /// construction path. The bounded charlist builder wraps as `{http, Socket, _}`
    /// (`{https, ...}` for SSL), matching OTP's `http_request_inetdrv`.
    /// Spends one active-mode credit exactly like `Framed` / `Data`.
    FramedHttp {
        /// The parsed HTTP line (raw byte slices, mode-agnostic).
        parsed: HttpParsed,
        /// `true` for `http_bin` (binary string fields), `false` for `http`
        /// (charlist string fields).
        binary: bool,
    },
    /// The peer closed the connection (read returned EOF).
    Closed,
    /// Original queued closed notice with its ordered publication receipt.
    #[doc(hidden)]
    ClosedNotice(ClosedSocketNoticeReceipt),
    /// A read error occurred; the string is the POSIX-style reason atom name.
    Error(String),
    /// Canonical driver error atom retained without posteffect string allocation.
    #[doc(hidden)]
    ErrorAtom(erly_symbols::Atom),
    /// Original driver failure, serviced by its immutable Port Home.
    #[doc(hidden)]
    DriverFailure {
        /// Original canonical row Home, independent of controlling process death.
        home: usize,
        /// Optional active-mode error preceding the closed notice.
        error: Option<erly_symbols::Atom>,
        /// Whether an active-mode closed notice is required.
        emit_closed: bool,
        /// Whether the canonical Port exits normally after its notice.
        close_port: bool,
    },
    /// A classic TCP framing error that emits `{tcp_error, Socket, Reason}`
    /// followed by `{tcp_closed, Socket}` in the same scheduler drain.
    ///
    /// OTP's inet driver sends both messages when packet decoding fails in
    /// active mode. Keeping this distinct from [`Self::Error`] avoids changing
    /// the established TLS and generic read-error contract.
    ErrorThenClosed(String),
    /// An immediate `{tcp_passive, Socket}` / `{ssl_passive, Socket}` /
    /// `{udp_passive, Socket}` notification caused by a numeric active-count
    /// update reaching zero.
    ///
    /// This is queued independently of a reader registration so `{active, 0}`
    /// also works on a socket that has never been active.
    Passive,
    /// One accepted ordinary output queue subscription reached zero.
    EmptyOutQueue,
    /// Exact raw classic command completion, addressed to its original caller.
    InetReply {
        /// Original ETF caller tag, retained as the selected semantic source.
        tag: Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        /// Result of the accepted driver callback.
        result: Result<(), erly_symbols::Atom>,
    },
    /// A UDP datagram arrived (active-mode `gen_udp`).
    ///
    /// Carried separately from `Data` because the `{udp, S, IP, Port, Data}`
    /// shape includes the sender address, which TCP's `{tcp, S, Data}` does not.
    Datagram {
        /// Sender address (an IP endpoint, or a Unix-domain peer path).
        from: DatagramFrom,
        /// Datagram payload bytes.
        data: Vec<u8>,
        /// Per-datagram IP control values returned by `recvmsg(2)`, in kernel
        /// order. An empty list keeps the ordinary five-element UDP message.
        ancillary: Vec<DatagramAncillary>,
        /// `true` to render `Data` as a charlist (`{mode, list}`); `false` for
        /// a binary (`{mode, binary}`). OTP's `gen_udp` default is `list`, but
        /// the reader task captures the socket's live mode at arming time and
        /// sets this per datagram so a `setopts({mode, _})` is honoured.
        list: bool,
    },
    /// An SCTP message arrived (active-mode `gen_sctp`).
    ///
    /// Distinct from [`Self::Datagram`] because `gen_sctp`'s active shape nests
    /// the ancillary data and the payload in one element --
    /// `{sctp, S, FromIP, FromPort, {AncData, Data}}` -- and because the
    /// payload may be a notification *event record* delivered in place of data,
    /// which flips the leading atom to `sctp_error` for the error events.
    ///
    /// Every field is plain Rust data, not a pre-built term. The classic
    /// scheduler constructs the record tuples during delivery. The selected
    /// scheduler admits a bounded deferred builder and constructs them under
    /// the destination process's complete root inventory.
    ///
    /// OTP: `lib/kernel/src/gen_sctp.erl` active-mode message format;
    /// `erts/emulator/drivers/common/inet_drv.c` `packet_binary_message`.
    Sctp {
        /// The peer that sent the message.
        from: std::net::SocketAddr,
        /// `[#sctp_sndrcvinfo{}]` ancillary records, usually zero or one.
        ancillary: Vec<SctpSndRcvInfo>,
        /// User data or a decoded notification.
        payload: SctpPayload,
    },
}

/// The payload half of an active-mode SCTP message.
#[derive(Debug, Clone)]
pub enum SctpPayload {
    /// User data. `list` selects `{mode, list}` charlist rendering.
    Data {
        /// The message bytes.
        data: Vec<u8>,
        /// `true` for a charlist payload, `false` for a binary.
        list: bool,
    },
    /// A notification delivered instead of data.
    Event(SctpEvent),
}

/// One `SCTP_SNDRCV` control message, in `#sctp_sndrcvinfo{}` field order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SctpSndRcvInfo {
    /// Stream the message travelled on.
    pub stream: u16,
    /// Stream sequence number.
    pub ssn: u16,
    /// Message flags, in the kernel's bit order.
    pub flags: Vec<SctpMsgFlag>,
    /// Payload protocol identifier, host order.
    pub ppid: u32,
    /// Opaque sender context.
    pub context: u32,
    /// Remaining lifetime, milliseconds.
    pub timetolive: u32,
    /// Transmission sequence number.
    pub tsn: u32,
    /// Cumulative transmission sequence number.
    pub cumtsn: u32,
    /// Association the message belongs to.
    pub assoc_id: i32,
}

impl SctpSndRcvInfo {
    /// Copy with fallible storage reservation for the variable-length flags.
    fn try_deep_clone(&self) -> Result<Self, ()> {
        Ok(Self {
            flags: try_copy_slice(&self.flags)?,
            ..*self
        })
    }
}

impl SctpPayload {
    /// Copy with fallible storage reservation for every variable-length part.
    fn try_deep_clone(&self) -> Result<Self, ()> {
        Ok(match self {
            Self::Data { data, list } => Self::Data {
                data: try_copy_slice(data)?,
                list: *list,
            },
            Self::Event(event) => Self::Event(event.try_deep_clone()?),
        })
    }
}

/// Copy `source` into a vector whose storage is reserved fallibly.
fn try_copy_slice<T: Copy>(source: &[T]) -> Result<Vec<T>, ()> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(source.len()).map_err(|_| ())?;
    copy.extend_from_slice(source);
    Ok(copy)
}

/// A flag from `#sctp_sndrcvinfo.flags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SctpMsgFlag {
    /// `unordered`: delivered without stream sequencing.
    Unordered,
    /// `addr_over`: the primary destination was overridden.
    AddrOver,
    /// `abort`: the message aborts the association.
    Abort,
    /// `eof`: the message ends the association gracefully.
    Eof,
}

impl SctpMsgFlag {
    /// The atom name OTP's `sctp_parse_sndrcvinfo` loads for this flag.
    fn name(self) -> &'static str {
        match self {
            SctpMsgFlag::Unordered => "unordered",
            SctpMsgFlag::AddrOver => "addr_over",
            SctpMsgFlag::Abort => "abort",
            SctpMsgFlag::Eof => "eof",
        }
    }
}

/// `#sctp_assoc_change.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SctpAssocState {
    /// The association is established.
    CommUp,
    /// The association was lost.
    CommLost,
    /// The peer restarted the association.
    Restart,
    /// A graceful shutdown completed.
    ShutdownComp,
    /// The association could not be established.
    CantAssoc,
}

impl SctpAssocState {
    fn name(self) -> &'static str {
        match self {
            SctpAssocState::CommUp => "comm_up",
            SctpAssocState::CommLost => "comm_lost",
            SctpAssocState::Restart => "restart",
            SctpAssocState::ShutdownComp => "shutdown_comp",
            SctpAssocState::CantAssoc => "cant_assoc",
        }
    }
}

/// `#sctp_paddr_change.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SctpAddrState {
    /// The address became usable.
    Available,
    /// The address became unreachable.
    Unreachable,
    /// The address was removed from the association.
    Removed,
    /// The address was added to the association.
    Added,
    /// The address became the primary destination.
    MadePrim,
    /// The address was confirmed reachable.
    Confirmed,
}

impl SctpAddrState {
    fn name(self) -> &'static str {
        match self {
            SctpAddrState::Available => "addr_available",
            SctpAddrState::Unreachable => "addr_unreachable",
            SctpAddrState::Removed => "addr_removed",
            SctpAddrState::Added => "addr_added",
            SctpAddrState::MadePrim => "addr_made_prim",
            SctpAddrState::Confirmed => "addr_confirmed",
        }
    }
}

/// A decoded SCTP notification, one variant per record in `inet_sctp.hrl`.
#[derive(Debug, Clone)]
pub enum SctpEvent {
    /// `#sctp_assoc_change{}`.
    AssocChange {
        /// Lifecycle transition the association just made.
        state: SctpAssocState,
        /// Protocol error code, `0` on success.
        error: u32,
        /// Streams the local endpoint may send on.
        outbound_streams: u32,
        /// Streams the peer may send on.
        inbound_streams: u32,
        /// The association's identifier.
        assoc_id: i32,
    },
    /// `#sctp_paddr_change{}`.
    PaddrChange {
        /// The affected peer address, when the kernel reported a decodable one.
        addr: Option<std::net::SocketAddr>,
        /// The transition the address made.
        state: SctpAddrState,
        /// Protocol error code.
        error: i32,
        /// The affected association.
        assoc_id: i32,
    },
    /// `#sctp_send_failed{}` -- an error event.
    SendFailed {
        /// `true` when the data reached the wire before failing.
        data_sent: bool,
        /// Protocol error code.
        error: u32,
        /// The send parameters the failed message carried.
        info: SctpSndRcvInfo,
        /// The affected association.
        assoc_id: i32,
        /// The undelivered payload.
        data: Vec<u8>,
    },
    /// `#sctp_remote_error{}` -- an error event.
    RemoteError {
        /// The peer's error code, host order.
        error: u16,
        /// The affected association.
        assoc_id: i32,
        /// Error-cause codes parsed out of the ABORT/ERROR chunk.
        causes: Vec<u16>,
    },
    /// `#sctp_shutdown_event{}`.
    ShutdownEvent {
        /// The association shutting down.
        assoc_id: i32,
    },
    /// `#sctp_adaptation_event{}`.
    AdaptationEvent {
        /// The peer's announced adaptation indication.
        adaptation_ind: u32,
        /// The association it was announced for.
        assoc_id: i32,
    },
    /// `#sctp_pdapi_event{}` -- an error event.
    PdapiEvent {
        /// The affected association.
        assoc_id: i32,
    },
}

impl SctpEvent {
    /// Copy with fallible storage reservation for the variable-length parts.
    fn try_deep_clone(&self) -> Result<Self, ()> {
        Ok(match self {
            Self::SendFailed {
                data_sent,
                error,
                info,
                assoc_id,
                data,
            } => Self::SendFailed {
                data_sent: *data_sent,
                error: *error,
                info: info.try_deep_clone()?,
                assoc_id: *assoc_id,
                data: try_copy_slice(data)?,
            },
            Self::RemoteError {
                error,
                assoc_id,
                causes,
            } => Self::RemoteError {
                error: *error,
                assoc_id: *assoc_id,
                causes: try_copy_slice(causes)?,
            },
            // Every other variant carries only scalars.
            scalar => scalar.clone(),
        })
    }

    /// Whether OTP flags this event as an error, replacing the `ok` / `sctp`
    /// tag with `error` / `sctp_error`.
    ///
    /// OTP: `sctp_parse_async_event` overwrites the memoised `ok_pos` for
    /// `SCTP_REMOTE_ERROR`, `SCTP_SEND_FAILED`, and
    /// `SCTP_PARTIAL_DELIVERY_EVENT`.
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            SctpEvent::SendFailed { .. }
                | SctpEvent::RemoteError { .. }
                | SctpEvent::PdapiEvent { .. }
        )
    }
}

/// The sender of one received datagram, in the shape the active-mode
/// `{udp, Socket, Address, Port, Data}` message reports it.
///
/// A `gen_udp` socket is either an IP socket or a Unix-domain (`AF_UNIX`
/// `SOCK_DGRAM`) socket, so the sender is either an IP endpoint or a socket
/// path. OTP renders the Unix case as `{local, PathBinary}` with a `Port` of
/// `0`, and an *unnamed* Unix sender (a socket that never bound a path) as
/// `{unspec, <<>>}` -- Linux reports a zero-length address for such a peer, and
/// `inet_drv.c:inet_get_address` falls through to its `AF_UNSPEC` arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatagramFrom {
    /// An IP sender: address plus port.
    Inet(std::net::SocketAddr),
    /// A Unix-domain sender: the peer's socket path, empty when unnamed.
    Unix(Vec<u8>),
}

/// An IP control value attached to one received UDP datagram.
///
/// The inet host keeps these values independent of BEAM atoms while I/O is
/// off-slot. The destination delivery path gives them their public
/// `{Name, Value}` shape under the owning process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramAncillary {
    /// IPv4 time to live (`{ttl, Value}`).
    Ttl(u8),
    /// IPv4 type of service (`{tos, Value}`).
    Tos(u8),
    /// IPv6 traffic class (`{tclass, Value}`).
    TClass(u8),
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
    /// `gen_sctp` socket: `{sctp, ...}` family.
    ///
    /// Active-mode delivery shape:
    /// `{sctp, Socket, FromIP, FromPort, {AncData, Data}}`, with `sctp_error`
    /// in place of `sctp` for the error notifications.
    /// OTP: `lib/kernel/src/gen_sctp.erl` active-mode message format.
    Sctp,
}

impl SocketKind {
    /// The atom that tags a delivered data message: `tcp`, `ssl`, `udp`, `sctp`.
    pub(crate) const fn data_tag(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Ssl => "ssl",
            Self::Udp => "udp",
            Self::Sctp => "sctp",
        }
    }

    /// The atom that tags a passive-mode notification: `tcp_passive`, ...
    pub(crate) const fn passive_tag(self) -> &'static str {
        match self {
            Self::Tcp => "tcp_passive",
            Self::Ssl => "ssl_passive",
            Self::Udp => "udp_passive",
            Self::Sctp => "sctp_passive",
        }
    }
}

/// Active-mode state, mirroring OTP's `inet_drv.c` active-state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveMode {
    /// Original unrecognized inet-driver active word. Nonzero delivers continuously.
    #[doc(hidden)]
    DriverWord(i32),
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
        matches!(self, ActiveMode::Once | ActiveMode::True)
            || matches!(self, ActiveMode::Multi(n) if *n > 0)
            || matches!(self, ActiveMode::DriverWord(word) if *word != 0)
    }

    fn normalized(self) -> Self {
        match self {
            ActiveMode::Multi(0) => ActiveMode::Passive,
            mode => mode,
        }
    }

    /// Apply OTP's `INET_CHECK_ACTIVE_TO_PASSIVE` transition after one data
    /// message has been delivered. Returns `true` if the transition to
    /// `Passive` just emitted a passive notification (only the `Multi(1) -> 0`
    /// edge does, matching `packet_passive_message`).
    ///
    /// OTP: `INET_ONCE` drops straight to `INET_PASSIVE` with no message;
    /// `INET_MULTI` decrements and, on reaching zero, reverts to passive and
    /// calls `packet_passive_message` (`{tcp_passive, S}`).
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
            ActiveMode::True | ActiveMode::Passive | ActiveMode::DriverWord(_) => false,
        }
    }
}

/// One registered active-capable socket.
struct SocketRegistration {
    /// Controlling process: target of all active-mode messages.
    owner: Pid,
    /// Optional shared owner cell allocated only when a targeted registration
    /// waker is minted, updated in lockstep with `owner`.
    shared_owner: Option<Arc<Mutex<Pid>>>,
    /// The exact canonical socket identity that user code matches on as
    /// the `Socket` element of each message tuple.
    socket: SocketIdentity,
    /// TCP vs TLS: selects the atom family.
    kind: SocketKind,
    /// Current active-mode state.
    active: ActiveMode,
    /// Channel from the reader task. `None` until a reader task is armed.
    rx: Option<Receiver<SocketMessage>>,
    /// `true` once a `Closed`/`Error` has been observed; further drains skip it.
    finished: bool,
}

impl SocketRegistration {
    fn update_owner(&mut self, new_owner: Pid) {
        if let Some(shared) = &self.shared_owner {
            *shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = new_owner.clone();
        }
        self.owner = new_owner;
    }

    fn shared_owner(&mut self) -> Arc<Mutex<Pid>> {
        Arc::clone(
            self.shared_owner
                .get_or_insert_with(|| Arc::new(Mutex::new(self.owner.clone()))),
        )
    }
}

/// Why one selected controlling-process pause rejected before mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SocketOwnerTransferPauseError {
    /// The active-delivery registration was already removed.
    Missing,
    /// The registration does not name the requested socket resource.
    SocketMismatch,
    /// The caller is no longer the registration's controlling process.
    NotOwner,
    /// The provider resource closed while its registry claim was retained.
    ProviderClosed,
}

/// Exact passive registry claim retained across one ownership transfer.
///
/// Creation changes only the active mode. Drop deliberately leaves the
/// registration passive and old-owned, which is OTP's post-pause state after
/// `port_connect` rejects the new owner. A successful commit changes owner and
/// restores the sampled active mode under one registry lock.
#[doc(hidden)]
#[must_use = "a paused socket owner transfer must commit or remain passive"]
pub struct SocketOwnerTransferPause {
    registry: Arc<SocketDeliveryRegistry>,
    id: u64,
    socket: SocketIdentity,
    old_owner: Pid,
    prior_active: ActiveMode,
}

impl SocketOwnerTransferPause {
    /// Active state sampled before the registry became passive.
    #[must_use]
    pub fn prior_active(&self) -> ActiveMode {
        self.prior_active
    }

    /// Commit owner and sampled active mode together.
    ///
    /// Failure leaves any surviving registration passive. It indicates a
    /// concurrent close or owner replacement rather than a retryable capacity
    /// failure.
    ///
    /// # Errors
    ///
    /// Returns `Missing` if the new owner is outside this VM or the registration
    /// is gone, `SocketMismatch` if its resource changed, `NotOwner` if its
    /// owner changed, or `ProviderClosed` if the provider rejects the update.
    /// Each rejection leaves any surviving registration passive.
    pub fn commit_with_owner(
        self,
        new_owner: Pid,
        set_provider_owner: impl FnOnce(&Pid) -> bool,
    ) -> Result<(), SocketOwnerTransferPauseError> {
        if !self.registry.accepts_owner(&new_owner) {
            return Err(SocketOwnerTransferPauseError::Missing);
        }
        let should_wake = {
            let mut registry = self
                .registry
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let registration = registry
                .sockets
                .get_mut(&self.id)
                .ok_or(SocketOwnerTransferPauseError::Missing)?;
            if !registration.socket.same_identity(&self.socket) {
                return Err(SocketOwnerTransferPauseError::SocketMismatch);
            }
            if registration.owner != self.old_owner {
                return Err(SocketOwnerTransferPauseError::NotOwner);
            }
            if !set_provider_owner(&new_owner) {
                return Err(SocketOwnerTransferPauseError::ProviderClosed);
            }
            registration.update_owner(new_owner.clone());
            registration.active = self.prior_active;
            self.prior_active.is_active() && !registration.finished
        };
        if should_wake {
            self.registry.wake_owner(&new_owner);
        }
        Ok(())
    }
}

/// A message ready for the scheduler to enqueue, with its destination owner and
/// the transport's atom family. Built by [`drain`] from buffered
/// [`SocketMessage`]s after applying the active-mode state machine.
pub struct PendingDelivery {
    /// Destination process.
    pub owner: Pid,
    /// The socket term (`Socket` element of the tuple).
    /// Typed socket identity for selected destination-owned construction.
    pub socket: SocketIdentity,
    /// TCP or SSL atom family.
    pub kind: SocketKind,
    /// The payload to wrap.
    pub message: SocketMessage,
    /// `true` if a `{tcp_passive, S}` / `{ssl_passive, S}` notification must
    /// follow this data message (active:N reaching zero).
    pub emit_passive: bool,
}

/// A tokio-free wakeup callback the scheduler installs so a reader-task push
/// can promptly wake a parked scheduler (the active-mode delivery wakeup seam).
///
/// # Why type-erased
///
/// The producer side (a socket reader task in `dreamvm-bif-inet`) pushes a
/// [`SocketMessage`] onto the per-registration channel, and the consumer (the
/// scheduler) drains it at slot entry. When the scheduler has gone idle (parked
/// in `park_for_io` or the daemon idle-select, a bounded notify-wait), a
/// freshly-pushed message has no deterministic wake: it sits buffered until the
/// next bounded re-poll, which under timing-sensitive protocols (ssh
/// `{active, once}` handshakes) stalls or mis-sequences the exchange. This
/// callback closes that seam: the reader fires it after each push so the parked
/// scheduler unblocks and drains within one loop trip.
///
/// The wake mechanism is a `tokio::sync::Notify::notify_one`, but this crate
/// stays sans-IO. The scheduler therefore installs a type-erased closure, the
/// same discipline by which `dreamvm_process::ProcessTable::set_cross_sched_waker`
/// wraps a `sched_inbox_notify` poke, and by which `PortTable::data_notify`
/// exposes the analogous port-reader wakeup. The registry holds only `Fn()`; it
/// never names tokio.
pub type SocketDeliveryWakeFn = Arc<dyn Fn() + Send + Sync>;

/// Thread-safe resolver mapping a VM-owned [`Pid`] to its zero-based scheduler
/// home index when uniquely resident, or `None` when in transit or unknown.
#[doc(hidden)]
pub type SocketDeliveryHomeResolver = std::sync::Arc<dyn Fn(&Pid) -> Option<usize> + Send + Sync>;

#[derive(Default)]
struct WakerSet {
    home_wakers: Vec<Option<SocketDeliveryWakeFn>>,
    untargeted: Vec<SocketDeliveryWakeFn>,
}

#[derive(Clone)]
struct SharedHomeResolver {
    #[cfg(not(loom))]
    inner: Arc<std::sync::OnceLock<SocketDeliveryHomeResolver>>,
    #[cfg(loom)]
    inner: Arc<Mutex<Option<SocketDeliveryHomeResolver>>>,
}

impl SharedHomeResolver {
    fn new() -> Self {
        Self {
            #[cfg(not(loom))]
            inner: Arc::new(std::sync::OnceLock::new()),
            #[cfg(loom)]
            inner: Arc::new(Mutex::new(None)),
        }
    }

    fn install(&self, resolver: SocketDeliveryHomeResolver) {
        #[cfg(not(loom))]
        {
            let _ = self.inner.set(resolver);
        }
        #[cfg(loom)]
        {
            *self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(resolver);
        }
    }

    fn resolve(&self, pid: &Pid) -> Option<usize> {
        self.with_resolver(|resolve| resolve(pid))
    }

    fn with_resolver<R>(
        &self,
        f: impl FnOnce(&SocketDeliveryHomeResolver) -> Option<R>,
    ) -> Option<R> {
        #[cfg(not(loom))]
        {
            self.inner.get().and_then(f)
        }
        #[cfg(loom)]
        {
            let resolver = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            resolver.as_ref().and_then(f)
        }
    }
}

#[derive(Clone)]
enum WakeTarget {
    All,
    Home(usize),
    Pid(Pid),
    SharedOwner(Arc<Mutex<Pid>>),
}

fn wake_waker_set(wakers: &Mutex<WakerSet>, target_home: Option<usize>) {
    enum WakePlan {
        None,
        One(SocketDeliveryWakeFn),
        Many(Vec<SocketDeliveryWakeFn>),
    }
    let plan = {
        let set = wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(home) = target_home
            && let Some(Some(home_fn)) = set.home_wakers.get(home)
        {
            if set.untargeted.is_empty() {
                WakePlan::One(Arc::clone(home_fn))
            } else {
                let mut list = Vec::with_capacity(1 + set.untargeted.len());
                list.push(Arc::clone(home_fn));
                list.extend(set.untargeted.iter().cloned());
                WakePlan::Many(list)
            }
        } else {
            let home_count = set.home_wakers.iter().flatten().count();
            let total = home_count + set.untargeted.len();
            if total == 0 {
                WakePlan::None
            } else if total == 1 {
                let one = set
                    .home_wakers
                    .iter()
                    .flatten()
                    .next()
                    .or_else(|| set.untargeted.first())
                    .cloned()
                    .expect("single waker present");
                WakePlan::One(one)
            } else {
                let mut list = Vec::with_capacity(total);
                list.extend(set.home_wakers.iter().flatten().cloned());
                list.extend(set.untargeted.iter().cloned());
                WakePlan::Many(list)
            }
        }
    };
    match plan {
        WakePlan::None => {}
        WakePlan::One(wake) => wake(),
        WakePlan::Many(list) => {
            for wake in list {
                wake();
            }
        }
    }
}

/// Guard removing a temporary untargeted waker on drop (such as a boot driver's
/// thread `unpark` hook).
#[doc(hidden)]
pub struct ScopedSocketWaker {
    wakers: Arc<Mutex<WakerSet>>,
    wake: SocketDeliveryWakeFn,
}

impl Drop for ScopedSocketWaker {
    fn drop(&mut self) {
        let mut set = self
            .wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pos) = set
            .untargeted
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, &self.wake))
        {
            set.untargeted.swap_remove(pos);
        }
    }
}

/// A cheap, `Clone + Send + Sync` handle a socket reader task or async trap
/// fires after publishing work to wake the owning parked scheduler (or fan out
/// conservatively when untargeted or in transit).
#[derive(Clone)]
pub struct SocketDeliveryWaker {
    wakers: Arc<Mutex<WakerSet>>,
    home_resolver: SharedHomeResolver,
    target: WakeTarget,
}

impl SocketDeliveryWaker {
    /// Fire the targeted owning scheduler waker when resolvable, or fan out to
    /// all registered wakers otherwise.
    pub fn wake(&self) {
        let target_home = match &self.target {
            WakeTarget::All => None,
            WakeTarget::Home(home) => Some(*home),
            WakeTarget::Pid(pid) => self.home_resolver.resolve(pid),
            WakeTarget::SharedOwner(owner) => self.home_resolver.with_resolver(|resolve| {
                let pid = owner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                resolve(&pid)
            }),
        };
        wake_waker_set(&self.wakers, target_home);
    }
}

/// Per-VM active-mode socket-delivery registry, keyed by a monotonically-issued
/// registration id.
///
/// # Per-VM ownership
///
/// A VM environment owns the registry in an `Arc` shared by its scheduler
/// siblings. Each scheduler installs that `Arc` while dispatching, so the free
/// functions in this module (`register`, `arm`, `active_mode`, `set_owner`,
/// `deregister`, and `drain`) resolve to the current VM. Off-slot callers use a
/// per-thread fallback intended for tests and compatibility paths.
///
/// The Scheduler also drains its own Arc directly via
/// [`SocketDeliveryRegistry::drain`] each slot, avoiding the thread-local
/// entirely on the hot path.
pub struct SocketDeliveryRegistry {
    /// Exact VM identity accepted for controlling-process authority.
    identity_domain: VmIdentityDomain,
    inner: Mutex<RegistryInner>,
    /// Number of registered sockets.
    ///
    /// This mirrors `inner.sockets.len()` so scheduler slot drains can skip the
    /// registry lock entirely on compute workloads that never registered a
    /// socket. Mutations still happen under `inner`; the atomic is only the
    /// disabled-default fast gate.
    registered_count: AtomicUsize,
    /// Immediate passive notifications waiting for a scheduler. This keeps the
    /// no-socket fast path lock-free without losing `{active, 0}` messages from
    /// sockets that never needed a reader registration.
    pending_passive_count: AtomicUsize,
    /// Scheduler wakeup callbacks fired by a reader task after each push so a
    /// parked scheduler drains the delivery promptly (the active-mode delivery
    /// wakeup seam). Empty until a scheduler installs one via
    /// [`Self::register_waker`] or [`Self::register_home_waker`].
    wakers: Arc<Mutex<WakerSet>>,
    home_resolver: SharedHomeResolver,
}

struct RegistryInner {
    next_id: u64,
    sockets: HashMap<u64, SocketRegistration>,
    pending_passive: VecDeque<PendingPassive>,
    #[cfg(feature = "test-observability")]
    held_inet_reply_owner: Option<Pid>,
    reserved_notices: usize,
}

struct PendingPassive {
    owner: Pid,
    socket: SocketIdentity,
    kind: SocketKind,
    notice: PreparedSocketNoticeKind,
}

#[derive(Clone)]
enum PreparedSocketNoticeKind {
    Passive,
    Error(erly_symbols::Atom),
    DriverFailure {
        home: usize,
        outcome: Option<(Option<erly_symbols::Atom>, bool, bool)>,
    },
    Closed {
        receipt: ClosedSocketNoticeReceipt,
    },
    EmptyOut,
    InetReply {
        tag: Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        result: Option<Result<(), erly_symbols::Atom>>,
    },
}

struct ClosedSocketNoticeState {
    owner: Pid,
    published: AtomicBool,
    waker: SocketDeliveryWaker,
}

/// Scalar receipt for one original closed notice's ordered mailbox admission.
/// It contains no term, resource, table seat, or semantic result.
#[doc(hidden)]
#[derive(Clone)]
pub struct ClosedSocketNoticeReceipt(Arc<ClosedSocketNoticeState>);
impl std::fmt::Debug for ClosedSocketNoticeReceipt {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("ClosedSocketNoticeReceipt")
            .finish_non_exhaustive()
    }
}
impl ClosedSocketNoticeReceipt {
    /// Original connected recipient captured before notice publication.
    #[must_use]
    pub fn owner(&self) -> &Pid {
        &self.0.owner
    }
    /// Whether the same notice was admitted to the mailbox or its recipient vanished.
    #[must_use]
    pub fn is_published(&self) -> bool {
        self.0.published.load(Ordering::Acquire)
    }
    /// Complete only after ordered mailbox admission or exact recipient absence.
    ///
    /// # Panics
    /// The existing scheduler wake callback may panic after completion is stored.
    pub fn complete(&self) {
        if !self.0.published.swap(true, Ordering::AcqRel) {
            self.0.waker.wake();
        }
    }
}

/// Original destination and reserved existing notice-queue seat.
/// Cancellation releases the scalar credit without publishing a notice.
#[doc(hidden)]
pub struct PreparedSocketNotice {
    registry: Arc<SocketDeliveryRegistry>,
    pending: Option<PendingPassive>,
}
impl std::fmt::Debug for PreparedSocketNotice {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("PreparedSocketNotice")
            .finish_non_exhaustive()
    }
}
impl PreparedSocketNotice {
    /// Bind a passive event's recipient at its original callback execution.
    /// The admitted same-VM queue credit and socket identity stay unchanged.
    /// Captured-caller replies and other notice purposes cannot be rebound.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_passive_owner(&mut self, port: &dreamvm_term::Port, owner: &Pid) -> bool {
        if !self.registry.accepts_owner(owner) {
            return false;
        }
        let Some(pending) = self.pending.as_mut() else {
            return false;
        };
        if !matches!((&pending.notice, &pending.socket),
            (PreparedSocketNoticeKind::Passive, SocketIdentity::Port(original)) if original == port)
        {
            return false;
        }
        pending.owner = owner.clone();
        true
    }

    /// Fill the original deferred driver outcome and consume its admitted credit.
    ///
    /// # Panics
    /// Panics if the token is not an original unfilled driver-failure credit.
    pub fn commit_driver_failure(
        mut self,
        error: Option<erly_symbols::Atom>,
        emit_closed: bool,
        close_port: bool,
    ) {
        let PreparedSocketNoticeKind::DriverFailure { outcome, .. } = &mut self
            .pending
            .as_mut()
            .expect("original driver credit")
            .notice
        else {
            panic!("original driver failure credit required")
        };
        assert!(outcome.is_none());
        *outcome = Some((error, emit_closed, close_port));
        self.commit();
    }
    /// Fill the original raw command's typed result after its host effect.
    ///
    /// # Panics
    /// Panics if this token is not an unfilled, admitted inet reply.
    pub fn commit_inet_reply(mut self, result: Result<(), erly_symbols::Atom>) {
        let PreparedSocketNoticeKind::InetReply { result: slot, .. } = &mut self
            .pending
            .as_mut()
            .expect("one original notice remains admitted")
            .notice
        else {
            panic!("an inet reply fills only its original command credit");
        };
        assert!(slot.is_none());
        *slot = Some(result);
        self.commit();
    }
    /// Publish the original preadmitted notice without allocating under the queue lock.
    ///
    /// # Panics
    /// Panics if the original notice credit or typed reply is missing.
    pub fn commit(mut self) {
        enum NoticeWake {
            Home(usize),
            Owner(Pid),
        }
        let notice_wake = {
            let mut reg = self
                .registry
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let pending = self
                .pending
                .take()
                .expect("one notice consumes its original credit");
            assert!(!matches!(
                &pending.notice,
                PreparedSocketNoticeKind::InetReply { result: None, .. }
                    | PreparedSocketNoticeKind::DriverFailure { outcome: None, .. }
            ));
            let target = match &pending.notice {
                PreparedSocketNoticeKind::DriverFailure { home, .. } => NoticeWake::Home(*home),
                _ => NoticeWake::Owner(pending.owner.clone()),
            };
            assert!(reg.reserved_notices > 0);
            reg.reserved_notices -= 1;
            assert!(reg.pending_passive.len() < reg.pending_passive.capacity());
            reg.pending_passive.push_back(pending);
            self.registry
                .pending_passive_count
                .store(reg.pending_passive.len(), Ordering::Relaxed);
            target
        };
        match notice_wake {
            NoticeWake::Home(home) => self.registry.wake_home(home),
            NoticeWake::Owner(owner) => self.registry.wake_owner(&owner),
        }
    }
}
impl Drop for PreparedSocketNotice {
    fn drop(&mut self) {
        if self.pending.is_some() {
            let mut reg = self
                .registry
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(reg.reserved_notices > 0);
            reg.reserved_notices -= 1;
        }
    }
}

impl SocketDeliveryRegistry {
    /// Borrow the VM domain which qualified this registry's original rows.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Create an empty per-VM registry.
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            inner: Mutex::new(RegistryInner {
                next_id: 1,
                sockets: HashMap::new(),
                pending_passive: VecDeque::new(),
                #[cfg(feature = "test-observability")]
                held_inet_reply_owner: None,
                reserved_notices: 0,
            }),
            registered_count: AtomicUsize::new(0),
            pending_passive_count: AtomicUsize::new(0),
            wakers: Arc::new(Mutex::new(WakerSet::default())),
            home_resolver: SharedHomeResolver::new(),
        }
    }

    /// Hold one owner's actual command replies in their original queue.
    /// Clear the hold before driving the delivery under test.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_hold_inet_replies(&self, owner: Option<Pid>) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held_inet_reply_owner = owner;
    }

    /// Count this owner's queued command replies without consuming delivery.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    #[must_use]
    pub fn test_pending_inet_reply_count(&self, owner: &Pid) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pending_passive
            .iter()
            .filter(|pending| {
                &pending.owner == owner
                    && matches!(pending.notice, PreparedSocketNoticeKind::InetReply { .. })
            })
            .count()
    }

    /// Whether this existing delivery registry belongs to the owner's VM.
    #[doc(hidden)]
    #[must_use]
    pub fn accepts_owner(&self, owner: &Pid) -> bool {
        owner.local_parts(&self.identity_domain).is_some()
    }

    /// Install an untargeted wakeup callback (for single-scheduler tests or
    /// non-indexed drivers).
    pub fn register_waker(&self, wake: SocketDeliveryWakeFn) {
        self.wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .untargeted
            .push(wake);
    }

    /// Install a temporary untargeted wakeup callback that is removed when the
    /// returned guard drops.
    #[doc(hidden)]
    #[must_use]
    pub fn register_scoped_waker(&self, wake: SocketDeliveryWakeFn) -> ScopedSocketWaker {
        self.wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .untargeted
            .push(Arc::clone(&wake));
        ScopedSocketWaker {
            wakers: Arc::clone(&self.wakers),
            wake,
        }
    }

    /// Install a wakeup callback for zero-based scheduler `home`.
    #[doc(hidden)]
    pub fn register_home_waker(&self, home: usize, wake: SocketDeliveryWakeFn) {
        let mut set = self
            .wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if set.home_wakers.len() <= home {
            set.home_wakers.resize_with(home + 1, || None);
        }
        set.home_wakers[home] = Some(wake);
    }

    /// Install the VM's thread-safe `Pid -> home` resolver for targeted wakes.
    #[doc(hidden)]
    pub fn install_home_resolver(&self, resolver: SocketDeliveryHomeResolver) {
        self.home_resolver.install(resolver);
    }

    fn wake_owner(&self, owner: &Pid) {
        let target_home = self.home_resolver.resolve(owner);
        wake_waker_set(&self.wakers, target_home);
    }

    fn wake_home(&self, home: usize) {
        wake_waker_set(&self.wakers, Some(home));
    }

    /// A cheap, clonable fan-out handle that wakes every registered scheduler.
    pub fn waker(&self) -> SocketDeliveryWaker {
        SocketDeliveryWaker {
            wakers: Arc::clone(&self.wakers),
            home_resolver: self.home_resolver.clone(),
            target: WakeTarget::All,
        }
    }

    /// A cheap, clonable handle that wakes only `owner`'s resolved scheduler
    /// home when available, falling back to fan-out otherwise.
    #[doc(hidden)]
    pub fn waker_for_pid(&self, owner: Pid) -> SocketDeliveryWaker {
        SocketDeliveryWaker {
            wakers: Arc::clone(&self.wakers),
            home_resolver: self.home_resolver.clone(),
            target: WakeTarget::Pid(owner),
        }
    }

    /// A cheap, clonable handle that wakes zero-based scheduler `home` when
    /// registered, falling back to fan-out otherwise.
    #[doc(hidden)]
    pub fn waker_for_home(&self, home: usize) -> SocketDeliveryWaker {
        SocketDeliveryWaker {
            wakers: Arc::clone(&self.wakers),
            home_resolver: self.home_resolver.clone(),
            target: WakeTarget::Home(home),
        }
    }

    /// A cheap, clonable handle bound to socket registration `id` that tracks
    /// `controlling_process/2` owner transfers and wakes only the current
    /// owner's scheduler home when available.
    #[doc(hidden)]
    pub fn waker_for_registration(&self, id: u64) -> SocketDeliveryWaker {
        let shared = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sockets
            .get_mut(&id)
            .map(SocketRegistration::shared_owner);
        match shared {
            Some(owner) => SocketDeliveryWaker {
                wakers: Arc::clone(&self.wakers),
                home_resolver: self.home_resolver.clone(),
                target: WakeTarget::SharedOwner(owner),
            },
            None => self.waker(),
        }
    }

    /// Register a socket for active-mode delivery.
    ///
    /// The socket starts `Passive` with no reader task; [`Self::arm`] attaches
    /// the reader channel and the active mode when `setopts({active, _})` is
    /// issued. Returns `None` when `owner` is external or belongs to another
    /// VM identity domain.
    pub fn register(
        &self,
        owner: Pid,
        socket: impl Into<SocketIdentity>,
        kind: SocketKind,
    ) -> Option<u64> {
        let socket = socket.into();
        if !self.accepts_owner(&owner) || !socket.accepts_domain(&self.identity_domain) {
            return None;
        }
        let mut reg = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = reg.next_id;
        reg.next_id += 1;
        reg.sockets.insert(
            id,
            SocketRegistration {
                owner,
                shared_owner: None,
                socket,
                kind,
                active: ActiveMode::Passive,
                rx: None,
                finished: false,
            },
        );
        self.registered_count
            .store(reg.sockets.len(), Ordering::Relaxed);
        Some(id)
    }

    /// Arm (or re-arm) active-mode delivery on a registered socket.
    ///
    /// `rx` is the receiver end of the channel the reader task pushes onto; it
    /// is supplied only the first time a reader task is spawned (subsequent
    /// re-arms pass `None` to keep the existing channel). `owner` refreshes
    /// the controlling process (a `controlling_process/2` may have re-targeted
    /// it).
    ///
    /// Returns `false` if the id is unknown (socket already closed/deregistered).
    pub fn arm(
        &self,
        id: u64,
        active: ActiveMode,
        owner: Pid,
        rx: Option<Receiver<SocketMessage>>,
    ) -> bool {
        if !self.accepts_owner(&owner) {
            return false;
        }
        let normalized = active.normalized();
        let rearming_existing_channel = rx.is_none();
        let (armed, owner_changed, finished) = {
            let mut reg = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match reg.sockets.get_mut(&id) {
                Some(s) => {
                    let owner_changed = s.owner != owner;
                    let finished = s.finished;
                    s.active = normalized;
                    s.update_owner(owner.clone());
                    if rx.is_some() {
                        s.rx = rx;
                    }
                    (true, owner_changed, finished)
                }
                None => (false, false, false),
            }
        };
        if armed
            && rearming_existing_channel
            && !finished
            && normalized.is_active()
            && (owner_changed
                || crate::async_bif::owning_pid_attribution().as_ref() != Some(&owner))
        {
            self.wake_owner(&owner);
        }
        armed
    }

    /// Reserve one original Home failure before deferred shutdown admission.
    ///
    /// # Errors
    /// Returns storage refusal before any driver effect.
    #[doc(hidden)]
    pub fn prepare_driver_failure_notice(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        owner: Pid,
        port: dreamvm_term::Port,
        home: usize,
    ) -> Result<PreparedSocketNotice, std::collections::TryReserveError> {
        #[cfg(not(loom))]
        let registry = self;
        let mut notice = Self::prepare_empty_out_notice(registry, owner, port)?;
        notice
            .pending
            .as_mut()
            .expect("original driver credit")
            .notice = PreparedSocketNoticeKind::DriverFailure {
            home,
            outcome: None,
        };
        Ok(notice)
    }
    /// Reserve the exact active error ahead of the original closed notice.
    ///
    /// # Errors
    /// Returns storage refusal before publishing the error.
    #[doc(hidden)]
    pub fn prepare_tcp_error_notice(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        owner: Pid,
        port: dreamvm_term::Port,
        reason: erly_symbols::Atom,
    ) -> Result<PreparedSocketNotice, std::collections::TryReserveError> {
        #[cfg(not(loom))]
        let registry = self;
        let mut notice = Self::prepare_empty_out_notice(registry, owner, port)?;
        notice
            .pending
            .as_mut()
            .expect("original error credit")
            .notice = PreparedSocketNoticeKind::Error(reason);
        Ok(notice)
    }
    /// Reserve a TCP closed notice in the original control-notice FIFO.
    /// The caller supplies the current canonical connected owner. The notice
    /// survives socket deregistration and follows already accepted inet replies.
    ///
    /// # Errors
    /// Returns storage refusal without publishing a notice.
    ///
    /// # Panics
    /// Panics if owner or Port does not belong to this registry's VM.
    #[doc(hidden)]
    pub fn prepare_tcp_closed_notice(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        owner: Pid,
        port: dreamvm_term::Port,
    ) -> Result<(PreparedSocketNotice, ClosedSocketNoticeReceipt), std::collections::TryReserveError>
    {
        #[cfg(not(loom))]
        let registry = self;
        let receipt = ClosedSocketNoticeReceipt(Arc::new(ClosedSocketNoticeState {
            owner: owner.clone(),
            published: AtomicBool::new(false),
            waker: registry.waker(),
        }));
        let mut notice = Self::prepare_empty_out_notice(registry, owner, port)?;
        notice
            .pending
            .as_mut()
            .expect("one original closed credit")
            .notice = PreparedSocketNoticeKind::Closed {
            receipt: receipt.clone(),
        };
        Ok((notice, receipt))
    }

    /// Withdraw only the same closed notice after exact recipient absence.
    /// Its scalar acknowledgement completes outside the registry loan.
    ///
    /// # Panics
    /// The existing scheduler wake callback may panic after completion is stored.
    #[doc(hidden)]
    pub fn complete_missing_tcp_closed_notice(&self, receipt: &ClosedSocketNoticeReceipt) {
        let removed = {
            let mut registry = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let index = registry.pending_passive.iter().position(|pending| {
                matches!(&pending.notice, PreparedSocketNoticeKind::Closed { receipt: original }
                    if Arc::ptr_eq(&original.0, &receipt.0))
            });
            let removed = index.and_then(|index| registry.pending_passive.remove(index));
            self.pending_passive_count
                .store(registry.pending_passive.len(), Ordering::Relaxed);
            removed
        };
        drop(removed);
        receipt.complete();
    }

    /// Reserve the original raw command caller, Port and decoded ETF tag before IO.
    ///
    /// # Errors
    /// Returns storage refusal without publishing a notice.
    #[doc(hidden)]
    pub fn prepare_inet_reply_notice(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        owner: Pid,
        port: dreamvm_term::Port,
        tag: Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
    ) -> Result<
        PreparedSocketNotice,
        (
            std::collections::TryReserveError,
            Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        ),
    > {
        #[cfg(not(loom))]
        let registry = self;
        let mut notice = match Self::prepare_empty_out_notice(registry, owner, port) {
            Ok(notice) => notice,
            Err(error) => return Err((error, tag)),
        };
        notice
            .pending
            .as_mut()
            .expect("one admitted notice retains its source")
            .notice = PreparedSocketNoticeKind::InetReply { tag, result: None };
        Ok(notice)
    }

    /// Admit one original numeric-active notification before changing mode.
    ///
    /// # Errors
    /// Storage refusal leaves mode and the original notice FIFO unchanged.
    #[doc(hidden)]
    pub fn prepare_passive_notice(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        owner: Pid,
        port: dreamvm_term::Port,
        kind: SocketKind,
    ) -> Result<PreparedSocketNotice, std::collections::TryReserveError> {
        #[cfg(not(loom))]
        let registry = self;
        let mut notice = Self::prepare_empty_out_notice(registry, owner, port)?;
        let pending = notice.pending.as_mut().expect("original passive credit");
        pending.kind = kind;
        pending.notice = PreparedSocketNoticeKind::Passive;
        Ok(notice)
    }

    /// Reserve one original caller and Port before subscribing to output.
    /// The existing notice queue retains the credit across drains.
    ///
    /// # Errors
    /// Returns storage refusal without subscribing or publishing a notice.
    #[doc(hidden)]
    pub fn prepare_empty_out_notice(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        owner: Pid,
        port: dreamvm_term::Port,
    ) -> Result<PreparedSocketNotice, std::collections::TryReserveError> {
        #[cfg(not(loom))]
        let registry = self;
        assert!(registry.accepts_owner(&owner));
        let socket = SocketIdentity::Port(port);
        assert!(socket.accepts_domain(&registry.identity_domain));
        let mut reg = registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let additional = reg
            .reserved_notices
            .checked_add(1)
            .expect("notice reservations fit usize");
        reg.pending_passive.try_reserve(additional)?;
        reg.reserved_notices = additional;
        drop(reg);
        Ok(PreparedSocketNotice {
            registry: registry.clone(),
            pending: Some(PendingPassive {
                owner,
                socket,
                kind: SocketKind::Tcp,
                notice: PreparedSocketNoticeKind::EmptyOut,
            }),
        })
    }

    /// Queue the notification when a numeric active update reaches zero.
    /// This includes updates on a socket that is already passive.
    /// Returns false without mutation for foreign VM identities.
    ///
    /// # Panics
    /// Panics if the notice population cannot be represented by usize.
    pub fn notify_passive(
        &self,
        owner: Pid,
        socket: impl Into<SocketIdentity>,
        kind: SocketKind,
    ) -> bool {
        let socket = socket.into();
        if !self.accepts_owner(&owner) || !socket.accepts_domain(&self.identity_domain) {
            return false;
        }
        let wake_owner = owner.clone();
        {
            let mut reg = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let additional = reg
                .reserved_notices
                .checked_add(1)
                .expect("notice population fits usize");
            reg.pending_passive.reserve(additional);
            reg.pending_passive.push_back(PendingPassive {
                owner,
                socket,
                kind,
                notice: PreparedSocketNoticeKind::Passive,
            });
            self.pending_passive_count
                .store(reg.pending_passive.len(), Ordering::Relaxed);
        }
        self.wake_owner(&wake_owner);
        true
    }

    /// Read the current active mode of a registration, if it exists.
    pub fn active_mode(&self, id: u64) -> Option<ActiveMode> {
        let reg = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reg.sockets.get(&id).map(|s| s.active)
    }

    /// Spend the active credit for an SCTP association notification consumed
    /// by `gen_sctp:connect` instead of published to the process mailbox.
    ///
    /// The reader calls `deliver` while holding the registration lock. It may
    /// only complete the already prepared, nonblocking waiter send. A failed
    /// send leaves the registration unchanged so the notification can follow
    /// the ordinary channel path. OTP's active `once` connect re-arms `once`
    /// after receiving the association event; doing both state changes under
    /// this lock keeps a concurrent socket drain from observing a stale credit.
    /// Returns whether `once` was re-armed only when the waiter accepted the
    /// event. The reader keeps its own budget for already queued messages;
    /// that budget can be lower than the registry's mode until it drains them.
    ///
    /// # Panics
    /// Panics if the notice population cannot be represented by usize, or if
    /// the supplied waiter callback panics.
    pub fn consume_sctp_connect_notification(
        &self,
        id: u64,
        deliver: impl FnOnce() -> bool,
    ) -> Option<bool> {
        let mut reg = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (rearmed_once, passive) = {
            let registration = reg.sockets.get_mut(&id)?;
            if registration.kind != SocketKind::Sctp || !registration.active.is_active() {
                return None;
            }
            if !deliver() {
                return None;
            }
            let was_once = registration.active == ActiveMode::Once;
            let emit_passive = registration.active.consume_one();
            if was_once {
                registration.active = ActiveMode::Once;
            }
            let passive = emit_passive.then(|| PendingPassive {
                owner: registration.owner.clone(),
                socket: registration.socket.clone(),
                kind: SocketKind::Sctp,
                notice: PreparedSocketNoticeKind::Passive,
            });
            (was_once, passive)
        };
        let passive_owner = passive.as_ref().map(|entry| entry.owner.clone());
        if let Some(passive) = passive {
            let additional = reg
                .reserved_notices
                .checked_add(1)
                .expect("notice population fits usize");
            reg.pending_passive.reserve(additional);
            reg.pending_passive.push_back(passive);
            self.pending_passive_count
                .store(reg.pending_passive.len(), Ordering::Relaxed);
        }
        drop(reg);
        if let Some(owner) = passive_owner {
            self.wake_owner(&owner);
        }
        Some(rearmed_once)
    }

    /// Refresh just the owner pid (called by `controlling_process/2`).
    pub fn set_owner(&self, id: u64, owner: Pid) -> bool {
        if !self.accepts_owner(&owner) {
            return false;
        }
        let (updated, should_wake) = {
            let mut reg = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match reg.sockets.get_mut(&id) {
                Some(s) => {
                    let should_wake = s.active.is_active() && !s.finished;
                    s.update_owner(owner.clone());
                    (true, should_wake)
                }
                None => (false, false),
            }
        };
        if should_wake {
            self.wake_owner(&owner);
        }
        updated
    }

    /// Replace a canonical port's current delivery owner without changing its
    /// active mode or consuming queued messages. The provider callback runs
    /// only after the exact original registration is qualified.
    #[doc(hidden)]
    pub fn connect_owner_with_provider(
        &self,
        id: u64,
        port: &dreamvm_term::Port,
        new_owner: Pid,
        update: impl FnOnce() -> bool,
    ) -> bool {
        if port.local_parts(&self.identity_domain).is_none() || !self.accepts_owner(&new_owner) {
            return false;
        }
        let should_wake = {
            let mut registry = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(row) = registry.sockets.get_mut(&id) else {
                return false;
            };
            if !matches!(&row.socket, SocketIdentity::Port(candidate)
                if candidate.local_parts(&self.identity_domain).is_some() && candidate == port)
            {
                return false;
            }
            if !update() {
                return false;
            }
            let should_wake = row.active.is_active() && !row.finished;
            row.update_owner(new_owner.clone());
            should_wake
        };
        if should_wake {
            self.wake_owner(&new_owner);
        }
        true
    }

    /// Pause one exact registration before a controlling-process mailbox sweep.
    ///
    /// Socket identity and old-owner authority are validated under the same
    /// lock that changes active mode. No channel item is consumed. The caller
    /// separately quiesces the provider reader before treating the returned
    /// token as the mailbox cutoff.
    #[doc(hidden)]
    pub fn pause_owner_transfer(
        #[cfg(not(loom))] self: &Arc<Self>,
        #[cfg(loom)] registry: &Arc<Self>,
        id: u64,
        socket: impl Into<SocketIdentity>,
        old_owner: &Pid,
    ) -> Result<SocketOwnerTransferPause, SocketOwnerTransferPauseError> {
        #[cfg(not(loom))]
        let registry = self;
        let socket = socket.into();
        if !socket.accepts_domain(&registry.identity_domain) {
            return Err(SocketOwnerTransferPauseError::SocketMismatch);
        }
        let prior_active = {
            let mut registry = registry
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let registration = registry
                .sockets
                .get_mut(&id)
                .ok_or(SocketOwnerTransferPauseError::Missing)?;
            if !registration.socket.same_identity(&socket) {
                return Err(SocketOwnerTransferPauseError::SocketMismatch);
            }
            if &registration.owner != old_owner {
                return Err(SocketOwnerTransferPauseError::NotOwner);
            }
            let prior_active = registration.active;
            registration.active = ActiveMode::Passive;
            prior_active
        };
        Ok(SocketOwnerTransferPause {
            registry: Arc::clone(registry),
            id,
            socket,
            old_owner: old_owner.clone(),
            prior_active,
        })
    }

    /// Return the number of currently registered sockets.
    pub fn registration_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sockets
            .len()
    }

    /// Return whether any socket is currently registered.
    ///
    /// This is the default-empty fast gate for scheduler paths that only need to
    /// know if a socket drain could do work. The exact count still comes from
    /// [`Self::registration_count`] for diagnostics.
    #[inline]
    pub fn has_registrations(&self) -> bool {
        self.registered_count.load(Ordering::Relaxed) != 0
    }

    /// Remove a socket from the registry (on close / owner exit).
    pub fn deregister(&self, id: u64) {
        let mut reg = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if reg.sockets.remove(&id).is_some() {
            self.registered_count
                .store(reg.sockets.len(), Ordering::Relaxed);
        }
    }

    /// Drain all pending socket messages across every armed registration,
    /// applying the active-mode state machine. See the [`drain`] free-function
    /// docs for the per-message semantics.
    pub fn drain(&self) -> Vec<PendingDelivery> {
        self.drain_where(|_| true)
    }

    /// Drain pending socket messages only for registrations whose controlling
    /// process satisfies `owner_keep`, applying the active-mode state machine.
    ///
    /// # Why the owner filter exists (multi-scheduler correctness)
    ///
    /// The registry is per-VM (shared across the `N` scheduler threads), but a
    /// socket's controlling process lives in exactly one scheduler's process
    /// table. The pull from a registration's channel is *destructive* (each
    /// `try_recv` consumes a message), so a scheduler that drains a socket it
    /// does not own would consume that socket's data and then drop it (the
    /// owner is absent from its local table) -- the data is gone forever and
    /// the owning process never receives `{tcp,_,_}` / `{ssl,_,_}`.
    ///
    /// `owner_keep` lets each scheduler pull only the sockets it owns
    /// (`ProcessTable::home_is_local`), leaving every other socket's data in
    /// its channel for the owning scheduler's next slot. At `N == 1` the call
    /// site passes `|_| true` (every local pid is self-owned), so the behaviour
    /// is byte-identical to the pre-multi-scheduler drain.
    ///
    /// # Panics
    /// Panics if a saved drain decision has no corresponding original notice,
    /// or if the supplied owner predicate panics.
    pub fn drain_where(&self, owner_keep: impl Fn(&Pid) -> bool) -> Vec<PendingDelivery> {
        self.drain_where_with_driver_home(|owner| owner_keep(owner).into(), None)
    }

    /// Drain ordinary recipients and original driver notices for one restored Home.
    ///
    /// `owner_class` may also `Discard` a queued control notice whose recipient
    /// no longer exists in the VM. Such a notice is resident on no scheduler,
    /// so leaving it would strand it, and the slow drain path, for the VM's
    /// lifetime. A discarded `Closed` receipt is settled as if its recipient
    /// vanished. Socket readers are still only ever taken or left.
    ///
    /// # Panics
    /// The owner predicate may panic; every selection is computed before withdrawal.
    #[doc(hidden)]
    pub fn drain_where_with_driver_home(
        &self,
        owner_class: impl Fn(&Pid) -> DrainDisposition,
        home: Option<usize>,
    ) -> Vec<PendingDelivery> {
        let owner_keep = |owner: &Pid| owner_class(owner) == DrainDisposition::Take;
        if self.registered_count.load(Ordering::Relaxed) == 0
            && self.pending_passive_count.load(Ordering::Relaxed) == 0
        {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut reg = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Numeric active-count updates can emit a passive notification without
        // an active reader. Leave notifications for another scheduler queued;
        // pulling them here would lose them just like draining another
        // scheduler's reader channel would.
        //
        // Ask `owner_keep` about every queued notification BEFORE removing any
        // of them. The predicate is caller-supplied code that can panic; a
        // pop-then-ask loop would unwind with the popped notifications already
        // gone, and the recovered guard a later caller sees would be silently
        // short. Deciding first keeps the queue intact through a panic, and the
        // partition below is infallible.
        let mut discarded = Vec::new();
        if !reg.pending_passive.is_empty() {
            let selected: Vec<DrainDisposition> = reg
                .pending_passive
                .iter()
                .map(|pending| {
                    #[cfg(feature = "test-observability")]
                    if reg.held_inet_reply_owner.as_ref() == Some(&pending.owner)
                        && matches!(pending.notice, PreparedSocketNoticeKind::InetReply { .. })
                    {
                        return DrainDisposition::Leave;
                    }
                    match &pending.notice {
                        PreparedSocketNoticeKind::DriverFailure { home: original, .. } => {
                            (home == Some(*original)).into()
                        }
                        _ => owner_class(&pending.owner),
                    }
                })
                .collect();
            // Retain the queue allocation promised to accepted subscription credits.
            // The original population is visited once, preserving kept FIFO order.
            for disposition in selected {
                let pending = reg
                    .pending_passive
                    .pop_front()
                    .expect("one decision names one original notice");
                if disposition == DrainDisposition::Discard {
                    discarded.push(pending);
                } else if disposition == DrainDisposition::Take {
                    out.push(PendingDelivery {
                        owner: pending.owner,
                        socket: pending.socket,
                        kind: pending.kind,
                        message: match pending.notice {
                            PreparedSocketNoticeKind::Passive => SocketMessage::Passive,
                            PreparedSocketNoticeKind::Error(reason) => {
                                SocketMessage::ErrorAtom(reason)
                            }
                            PreparedSocketNoticeKind::DriverFailure { home, outcome } => {
                                let (error, emit_closed, close_port) =
                                    outcome.expect("completed original driver failure");
                                SocketMessage::DriverFailure {
                                    home,
                                    error,
                                    emit_closed,
                                    close_port,
                                }
                            }
                            PreparedSocketNoticeKind::Closed { receipt } => {
                                SocketMessage::ClosedNotice(receipt)
                            }
                            PreparedSocketNoticeKind::EmptyOut => SocketMessage::EmptyOutQueue,
                            PreparedSocketNoticeKind::InetReply { tag, result } => {
                                SocketMessage::InetReply {
                                    tag,
                                    result: result
                                        .expect("only a completed command publishes its notice"),
                                }
                            }
                        },
                        emit_passive: false,
                    });
                } else {
                    reg.pending_passive.push_back(pending);
                }
            }
            self.pending_passive_count
                .store(reg.pending_passive.len(), Ordering::Relaxed);
        }

        for s in reg.sockets.values_mut() {
            if s.finished {
                continue;
            }
            // Skip sockets this scheduler does not own: do not even peek at the
            // channel, so the message stays buffered for the owning scheduler.
            if !owner_keep(&s.owner) {
                continue;
            }
            let Some(rx) = s.rx.as_ref() else {
                continue;
            };

            // Pull from the channel only while the socket is delivering. A
            // passive socket leaves everything (including a buffered close) in
            // the channel until it is re-armed -- matching OTP, where the
            // close/error message is an active-mode message queued only while
            // the socket is active.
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
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: SocketMessage::Data(bytes),
                            emit_passive,
                        });
                    }
                    framed @ (SocketMessage::PortData { .. }
                    | SocketMessage::Framed { .. }
                    | SocketMessage::FramedList(_)
                    | SocketMessage::FramedHttp { .. }) => {
                        // A framed payload is one data message: it spends one
                        // active-mode credit exactly like a raw `Data`, matching
                        // OTP `inet_drv.c:1554` (one credit per delivered packet,
                        // framed, port-protocol, or not). `FramedList` (raw list
                        // bytes) and `FramedHttp` (the parsed HTTP structure) are
                        // the same one-credit message; only their term-build site
                        // differs only at the destination-owned builder.
                        let emit_passive = s.active.consume_one();
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: framed,
                            emit_passive,
                        });
                    }
                    sctp @ SocketMessage::Sctp { .. } => {
                        // One SCTP message -- data or notification -- is one
                        // active-mode credit, exactly like a UDP datagram.
                        // OTP delivers notifications through the same
                        // `packet_binary_message` path as data, so they spend
                        // the same budget.
                        let emit_passive = s.active.consume_one();
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: sctp,
                            emit_passive,
                        });
                    }
                    datagram @ SocketMessage::Datagram { .. } => {
                        // UDP datagrams use the same active-mode budget as TCP
                        // data. Each datagram is one active-mode credit,
                        // matching OTP `inet_drv.c:1554` -- one message per
                        // credit regardless of whether the message is TCP data
                        // or a UDP datagram.
                        let emit_passive = s.active.consume_one();
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: datagram,
                            emit_passive,
                        });
                    }
                    SocketMessage::ErrorThenClosed(reason) => {
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: SocketMessage::Error(reason),
                            emit_passive: false,
                        });
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: SocketMessage::Closed,
                            emit_passive: false,
                        });
                        s.finished = true;
                        break;
                    }
                    close_or_err @ (SocketMessage::Closed
                    | SocketMessage::ClosedNotice(_)
                    | SocketMessage::Error(_)
                    | SocketMessage::ErrorAtom(_)) => {
                        // A close/error is terminal: deliver once, mark
                        // finished, and stop pulling. OTP delivers
                        // `{tcp_closed, S}` then the socket produces no further
                        // active messages.
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: close_or_err,
                            emit_passive: false,
                        });
                        s.finished = true;
                        break;
                    }
                    notice @ (SocketMessage::Passive
                    | SocketMessage::EmptyOutQueue
                    | SocketMessage::InetReply { .. }
                    | SocketMessage::DriverFailure { .. }) => {
                        // Reader tasks do not produce this control variant; it
                        // normally comes from `pending_passive` above. Handle it
                        // defensively if a producer ever sends it through `rx`.
                        out.push(PendingDelivery {
                            owner: s.owner.clone(),
                            socket: s.socket.clone(),
                            kind: s.kind,
                            message: notice,
                            emit_passive: false,
                        });
                    }
                }
            }
        }

        drop(reg);
        // Settle outside the registry lock: completion runs the scheduler wake.
        // Every receipt settles even if one wake panics; the first panic is
        // re-raised once all are done.
        let mut first_panic = None;
        for pending in discarded {
            if let PreparedSocketNoticeKind::Closed { receipt } = pending.notice
                && let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| receipt.complete()))
            {
                first_panic.get_or_insert(incident);
            }
        }
        if let Some(incident) = first_panic {
            std::panic::resume_unwind(incident);
        }
        out
    }
}

// The thread-local scheduler-slot shims and their free-function wrappers use
// `std::cell::RefCell` which is not instrumented by loom. Under `cfg(loom)`
// the harness tests the `SocketDeliveryRegistry` struct directly; the shim
// layer is excluded to keep the loom model well-formed.
#[cfg(not(loom))]
thread_local! {
    /// The per-VM socket-delivery registry installed by the Scheduler driving
    /// the current slot. `None` outside a slot (unit tests, daemon pre-slot
    /// wiring); non-authority helpers fall back to [`fallback_registry`] in
    /// that case. Owner-bearing mutations reject pids outside that fallback's
    /// isolated identity domain, so production socket registration requires
    /// an installed VM registry.
    static CURRENT_REGISTRY: RefCell<Option<Arc<SocketDeliveryRegistry>>> =
        const { RefCell::new(None) };
}

/// Install `registry` as the per-VM socket-delivery registry for the running
/// scheduler slot. Paired with [`clear_current_registry`] at slot end. The
/// `Arc` is cheap to clone; each Scheduler holds its own and installs the same
/// `Arc` every slot.
#[cfg(not(loom))]
pub fn set_current_registry(registry: Arc<SocketDeliveryRegistry>) {
    CURRENT_REGISTRY.with(|c| *c.borrow_mut() = Some(registry));
}

/// Remove the per-VM socket-delivery registry from the slot-scoped
/// thread-local. Paired with [`set_current_registry`] at slot start.
#[cfg(not(loom))]
pub fn clear_current_registry() {
    CURRENT_REGISTRY.with(|c| *c.borrow_mut() = None);
}

/// The slot-scoped per-VM registry, if a scheduler slot is currently active on
/// this thread.
#[cfg(not(loom))]
pub fn current_registry() -> Option<Arc<SocketDeliveryRegistry>> {
    CURRENT_REGISTRY.with(|c| c.borrow().clone())
}

/// Per-thread fallback for off-slot non-authority helpers and tests.
///
/// Cross-VM isolation still holds *between schedulers*: each Scheduler carries
/// its own `Arc<SocketDeliveryRegistry>` and installs it; only off-slot legacy
/// paths land here. The fallback has its own identity domain, so a pid from a
/// running VM cannot register or retarget a socket through it. It is **per OS
/// thread** rather than
/// process-wide so parallel cargo-test threads don't share registration
/// state -- preserving the implicit isolation `cargo test` parallelism
/// requires. Off-slot callers on the same OS thread share the fallback, so it
/// is not an embedding or isolation boundary.
#[cfg(not(loom))]
#[doc(hidden)]
pub fn fallback_registry() -> Arc<SocketDeliveryRegistry> {
    thread_local! {
        static THREAD_FALLBACK: Arc<SocketDeliveryRegistry> =
            Arc::new(SocketDeliveryRegistry::new(VmIdentityDomain::new()));
    }
    THREAD_FALLBACK.with(Arc::clone)
}

/// The slot-scoped current registry, or the per-thread fallback when off-slot.
#[cfg(not(loom))]
#[doc(hidden)]
pub fn current_or_fallback() -> Arc<SocketDeliveryRegistry> {
    current_registry().unwrap_or_else(fallback_registry)
}

/// Read the current active mode of a registration, if it exists.
///
/// See [`SocketDeliveryRegistry::active_mode`].
#[cfg(not(loom))]
pub fn active_mode(id: u64) -> Option<ActiveMode> {
    current_or_fallback().active_mode(id)
}

/// Remove a socket from the registry (on close / owner exit).
///
/// See [`SocketDeliveryRegistry::deregister`].
#[cfg(not(loom))]
pub fn deregister(id: u64) {
    current_or_fallback().deregister(id);
}

/// A fan-out wakeup handle for the currently-installed per-VM registry.
///
/// Called by the arming BIF (`inet:setopts({active, _})`) to hand a wake handle
/// to the reader task it spawns. See [`SocketDeliveryRegistry::waker`].
#[cfg(not(loom))]
pub fn waker() -> SocketDeliveryWaker {
    current_or_fallback().waker()
}

/// A PID-targeted wakeup handle for the currently-installed per-VM registry.
#[cfg(not(loom))]
#[doc(hidden)]
pub fn waker_for_pid(owner: Pid) -> SocketDeliveryWaker {
    current_or_fallback().waker_for_pid(owner)
}

/// A wakeup handle targeting the currently-attributed slot owner if present,
/// or untargeted fan-out otherwise.
#[cfg(not(loom))]
#[doc(hidden)]
pub fn waker_for_current_owner() -> SocketDeliveryWaker {
    match crate::async_bif::owning_pid_attribution() {
        Some(owner) => current_or_fallback().waker_for_pid(owner),
        None => waker(),
    }
}

/// Construct an inert off-slot wake handle for loom builds.
///
/// Loom has no slot-scoped or thread-local fallback registry, but modules that
/// are outside a particular model still need to type-check against the same
/// wake interface. An empty fan-out is the exact off-slot behavior when no
/// scheduler callback has been installed: completion data remains published,
/// and there is simply no parked scheduler to notify.
#[cfg(loom)]
pub fn waker() -> SocketDeliveryWaker {
    SocketDeliveryWaker {
        wakers: Arc::new(Mutex::new(WakerSet::default())),
        home_resolver: SharedHomeResolver::new(),
        target: WakeTarget::All,
    }
}

/// Inert PID-targeted wake handle for loom builds.
#[cfg(loom)]
#[doc(hidden)]
pub fn waker_for_pid(_owner: Pid) -> SocketDeliveryWaker {
    waker()
}

/// Inert current-owner wake handle for loom builds.
#[cfg(loom)]
#[doc(hidden)]
pub fn waker_for_current_owner() -> SocketDeliveryWaker {
    waker()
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
/// Called once per scheduler slot. Never blocks. The Scheduler itself prefers
/// [`SocketDeliveryRegistry::drain`] on its owned `Arc` to skip the
/// thread-local lookup on the hot path; this free-function form is for callers
/// that don't carry the Arc directly.
#[cfg(not(loom))]
pub fn drain() -> Vec<PendingDelivery> {
    current_or_fallback().drain()
}

/// Prepare one selected socket close or error notification.
///
/// The terminal variant remains host-owned while this rootless recipe records
/// canonical atom and socket identity values. The destination resolves and publishes
/// the complete tuple under its own mailbox transaction.
#[doc(hidden)]
pub fn prepare_selected_socket_terminal_plan(
    message: &SocketMessage,
    socket: &SocketIdentity,
    kind: SocketKind,
) -> Result<Option<PreparedTermBuildPlan>, RegionSetTermBuildRejection> {
    let (tag, reason) = match message {
        SocketMessage::Closed | SocketMessage::ClosedNotice(_) => (
            match kind {
                SocketKind::Tcp => "tcp_closed",
                SocketKind::Ssl => "ssl_closed",
                SocketKind::Udp => "udp_closed",
                SocketKind::Sctp => "sctp_closed",
            },
            None,
        ),
        SocketMessage::Error(reason) => (
            match kind {
                SocketKind::Tcp => "tcp_error",
                SocketKind::Ssl => "ssl_error",
                SocketKind::Udp => "udp_error",
                SocketKind::Sctp => "sctp_error",
            },
            Some(
                erly_symbols::Atom::from_utf8(reason.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            ),
        ),
        SocketMessage::ErrorAtom(reason) => (
            match kind {
                SocketKind::Tcp => "tcp_error",
                SocketKind::Ssl => "ssl_error",
                SocketKind::Udp => "udp_error",
                SocketKind::Sctp => "sctp_error",
            },
            Some(reason.clone()),
        ),
        _ => return Ok(None),
    };
    let tag = erly_symbols::Atom::from_utf8(tag.as_bytes())
        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    let socket = socket.clone();
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let tag = builder.atom(tag)?;
        let socket = socket.build(builder)?;
        let message = if let Some(reason) = reason {
            let reason = builder.atom(reason)?;
            builder.tuple(&[tag, socket, reason])?
        } else {
            builder.tuple(&[tag, socket])?
        };
        builder.select_result(message)
    })
    .map(Some)
}

fn deferred_socket_local_roots(
    root_count: usize,
) -> Result<Box<[usize]>, RegionSetTermBuildRejection> {
    let mut roots = Vec::new();
    roots
        .try_reserve_exact(root_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    roots.extend(0..root_count);
    Ok(roots.into_boxed_slice())
}

fn deferred_socket_yielded(
    root_count: usize,
    plan: PreparedTermBuildPlan,
    reductions: u32,
) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
    Ok(PreparedDeferredMessageBuild::new(
        plan,
        deferred_socket_local_roots(root_count)?,
        reductions,
        DeferredMessageBuildDisposition::Yielded,
    ))
}

fn deferred_socket_complete(
    root_count: usize,
    plan: PreparedTermBuildPlan,
    reductions: u32,
    message_count: usize,
) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
    Ok(PreparedDeferredMessageBuild::new(
        plan,
        deferred_socket_local_roots(root_count)?,
        reductions,
        DeferredMessageBuildDisposition::Complete { message_count },
    ))
}

fn deferred_socket_slice_disposition(
    root_count: usize,
    plan: PreparedTermBuildPlan,
    reductions: u32,
    complete: bool,
    emit_passive: bool,
) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
    if complete {
        deferred_socket_complete(root_count, plan, reductions, 1 + usize::from(emit_passive))
    } else {
        deferred_socket_yielded(root_count, plan, reductions)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReverseSliceStep {
    count: usize,
    start: usize,
    complete: bool,
}

impl ReverseSliceStep {
    fn from_remaining(remaining: usize) -> Self {
        let count = remaining.min(SOCKET_CHARLIST_CELLS_PER_SLICE);
        let start = remaining - count;
        let complete = start == 0;
        Self {
            count,
            start,
            complete,
        }
    }
}

fn prepend_reverse_byte_slice<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: &[u8],
    mut tail: BuiltTerm<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    for byte in bytes.iter().rev().copied() {
        let byte = builder.small(i64::from(byte))?;
        tail = builder.cons(byte, tail)?;
    }
    Ok(tail)
}

fn wrap_with_optional_passive<'build>(
    builder: &mut TermBuilder<'build>,
    socket: BuiltTerm<'build>,
    message: BuiltTerm<'build>,
    passive_tag: &str,
    emit_passive: bool,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    if emit_passive {
        let tag = erly_symbols::Atom::from_utf8(passive_tag.as_bytes())
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let tag = builder.atom(tag)?;
        let passive = builder.tuple(&[tag, socket])?;
        builder.tuple(&[message, passive])
    } else {
        builder.tuple(&[message])
    }
}

struct SingleRootSliceState {
    remaining: usize,
    started: bool,
    current: ExecutionWord,
}

impl SingleRootSliceState {
    fn new(remaining: usize) -> Self {
        Self {
            remaining,
            started: false,
            current: dreamvm_term::execution_word_proof().nil(),
        }
    }

    fn step(&self) -> ReverseSliceStep {
        ReverseSliceStep::from_remaining(self.remaining)
    }

    fn commit_yield(&mut self) {
        self.remaining = self
            .remaining
            .saturating_sub(SOCKET_CHARLIST_CELLS_PER_SLICE);
        self.started = true;
    }
}

macro_rules! impl_single_root_deferred_socket_builder {
    ($ty:ident) => {
        impl DeferredMessageBuilder for $ty {
            fn prepare_selected(
                &self,
            ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
                self.prepare_slice()
            }

            fn selected_partial_root_mut(&mut self) -> Option<&mut ExecutionWord> {
                Some(&mut self.slice.current)
            }

            fn commit_selected_yield(&mut self) {
                self.slice.commit_yield();
            }

            fn visit_execution_word_roots_mut<'roots>(
                &'roots mut self,
                visit: &mut dyn FnMut(&'roots mut ExecutionWord),
            ) {
                visit(&mut self.slice.current);
            }

            fn term_root_count(&self) -> usize {
                1
            }
        }
    };
}

/// Rootless selected builder for one raw active socket delivery.
///
/// The scheduler retains the exact [`PendingDelivery`] until this copied
/// source has acquired its destination placeholder. The destination then
/// builds the data notification and optional active-count exhaustion notice
/// in one complete inventory and publishes them at that one retained mailbox
/// position.
#[doc(hidden)]
pub struct SelectedDeferredSocketDataBuilder {
    data: Vec<u8>,
    socket: SocketIdentity,
    kind: SocketKind,
    emit_passive: bool,
}

impl SelectedDeferredSocketDataBuilder {
    /// Copy one raw delivery before destination admission mutates any owner.
    ///
    /// Allocation refusal leaves the caller's [`PendingDelivery`] unchanged,
    /// so the scheduler can retain and retry the exact FIFO head.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not raw data or copying its
    /// bytes cannot reserve storage. The supplied delivery remains unchanged for
    /// the caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        let SocketMessage::Data(source) = &delivery.message else {
            return Err(());
        };
        let mut data = Vec::new();
        data.try_reserve_exact(source.len()).map_err(|_| ())?;
        data.extend_from_slice(source);
        Ok(Self {
            data,
            socket: delivery.socket.clone(),
            kind: delivery.kind,
            emit_passive: delivery.emit_passive,
        })
    }

    fn prepare_complete(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let mut data = Vec::new();
        data.try_reserve_exact(self.data.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        data.extend_from_slice(&self.data);
        let socket = self.socket.clone();
        let kind = self.kind;
        let emit_passive = self.emit_passive;
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let data_tag = erly_symbols::Atom::from_utf8(kind.data_tag().as_bytes())
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let data_tag = builder.atom(data_tag)?;
            let socket_term = socket.build(builder)?;
            let payload = builder.binary(OwnedBinaryBytes::from_vec(data))?;
            let data = builder.tuple(&[data_tag, socket_term, payload])?;
            let messages = wrap_with_optional_passive(
                builder,
                socket_term,
                data,
                kind.passive_tag(),
                emit_passive,
            )?;
            builder.select_result(messages)
        })?;
        deferred_socket_complete(0, plan, 0, 1 + usize::from(emit_passive))
    }
}

impl DeferredMessageBuilder for SelectedDeferredSocketDataBuilder {
    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        self.prepare_complete()
    }

    fn visit_execution_word_roots_mut<'roots>(
        &'roots mut self,
        _visit: &mut dyn FnMut(&'roots mut ExecutionWord),
    ) {
    }

    fn term_root_count(&self) -> usize {
        0
    }
}

/// Selected rootless builder for one standalone active-count passive notice.
///
/// The notification is independent of any reader delivery, so the scheduler
/// retains its exact [`PendingDelivery`] until this builder acquires the
/// destination placeholder. The destination then constructs and publishes the
/// transport-specific tuple under one complete inventory.
#[doc(hidden)]
pub struct SelectedDeferredSocketPassiveBuilder {
    socket: SocketIdentity,
    kind: SocketKind,
    notice: PreparedSocketNoticeKind,
}

impl SelectedDeferredSocketPassiveBuilder {
    /// Copy one passive notice without mutating the scheduler FIFO head.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not a passive notice. The
    /// supplied delivery remains unchanged for the caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        if !matches!(
            delivery.message,
            SocketMessage::Passive
                | SocketMessage::ClosedNotice(_)
                | SocketMessage::EmptyOutQueue
                | SocketMessage::InetReply { .. }
        ) {
            return Err(());
        }
        Ok(Self {
            socket: delivery.socket.clone(),
            kind: delivery.kind,
            notice: match &delivery.message {
                SocketMessage::Passive => PreparedSocketNoticeKind::Passive,
                SocketMessage::ClosedNotice(receipt) => PreparedSocketNoticeKind::Closed {
                    receipt: receipt.clone(),
                },
                SocketMessage::EmptyOutQueue => PreparedSocketNoticeKind::EmptyOut,
                SocketMessage::InetReply { tag, result } => PreparedSocketNoticeKind::InetReply {
                    tag: Arc::clone(tag),
                    result: Some(result.clone()),
                },
                _ => unreachable!("the notice shape was qualified above"),
            },
        })
    }

    fn prepare_complete(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let socket = self.socket.clone();
        let kind = self.kind;
        let notice = self.notice.clone();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            if let PreparedSocketNoticeKind::InetReply { tag, result } = notice {
                let message_tag = builder.atom(erly_symbols::Atom::known("inet_reply"))?;
                let socket = socket.build(builder)?;
                let reply = match result.expect("a command notice retains its completed result") {
                    Ok(()) => builder.atom(erly_symbols::Atom::known("ok"))?,
                    Err(reason) => {
                        let error = builder.atom(erly_symbols::Atom::known("error"))?;
                        let reason = builder.atom(reason)?;
                        builder.tuple(&[error, reason])?
                    }
                };
                let caller_tag = tag.stage_value(builder)?;
                let message = builder.tuple(&[message_tag, socket, reply, caller_tag])?;
                let messages = builder.tuple(&[message])?;
                return builder.select_result(messages);
            }
            let passive_tag = erly_symbols::Atom::from_utf8(
                if matches!(notice, PreparedSocketNoticeKind::Closed { .. }) {
                    "tcp_closed"
                } else if matches!(notice, PreparedSocketNoticeKind::EmptyOut) {
                    "empty_out_q"
                } else {
                    kind.passive_tag()
                }
                .as_bytes(),
            )
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let passive_tag = builder.atom(passive_tag)?;
            let socket = socket.build(builder)?;
            let passive = builder.tuple(&[passive_tag, socket])?;
            let messages = builder.tuple(&[passive])?;
            builder.select_result(messages)
        })?;
        Ok(PreparedDeferredMessageBuild::new(
            plan,
            Vec::new().into_boxed_slice(),
            0,
            DeferredMessageBuildDisposition::Complete { message_count: 1 },
        ))
    }
}

impl DeferredMessageBuilder for SelectedDeferredSocketPassiveBuilder {
    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        self.prepare_complete()
    }

    fn visit_execution_word_roots_mut<'roots>(
        &'roots mut self,
        _visit: &mut dyn FnMut(&'roots mut ExecutionWord),
    ) {
    }

    fn term_root_count(&self) -> usize {
        0
    }
}

/// Selected bounded builder for one classic inet port-data delivery.
///
/// TCP and Unix streams carry their frame bytes directly. UDP and Unix
/// datagrams prepend the driver's encoded peer bytes before entering this
/// builder. The complete byte vector remains owned here while list or header
/// prefixes are built in bounded reverse slices under the destination's root
/// inventory.
#[doc(hidden)]
pub struct SelectedDeferredSocketPortDataBuilder {
    data: Vec<u8>,
    list: bool,
    header: u32,
    socket: SocketIdentity,
    kind: SocketKind,
    emit_passive: bool,
    slice: SingleRootSliceState,
}

impl SelectedDeferredSocketPortDataBuilder {
    /// Copy one typed port-data source while its scheduler FIFO head remains.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not port data or copying its
    /// bytes cannot reserve storage. The supplied delivery remains unchanged for
    /// the caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        let SocketMessage::PortData {
            data: source,
            list,
            header,
        } = &delivery.message
        else {
            return Err(());
        };
        let mut data = Vec::new();
        data.try_reserve_exact(source.len()).map_err(|_| ())?;
        data.extend_from_slice(source);
        let next_prefix = if *list || (*header as usize) > data.len() {
            data.len()
        } else {
            *header as usize
        };
        Ok(Self {
            data,
            list: *list,
            header: *header,
            socket: delivery.socket.clone(),
            kind: delivery.kind,
            emit_passive: delivery.emit_passive,
            slice: SingleRootSliceState::new(next_prefix),
        })
    }

    fn prepare_slice(&self) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let step = self.slice.step();
        let prefix = &self.data[step.start..self.slice.remaining];
        let tail = if !self.slice.started && !self.list && (self.header as usize) <= self.data.len()
        {
            let mut tail = Vec::new();
            tail.try_reserve_exact(self.data.len() - self.slice.remaining)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            tail.extend_from_slice(&self.data[self.slice.remaining..]);
            Some(tail)
        } else {
            None
        };
        let started = self.slice.started;
        let socket = &self.socket;
        let kind = self.kind;
        let emit_passive = self.emit_passive;
        let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
            let payload = if started {
                builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?
            } else if let Some(tail) = tail {
                builder.binary(OwnedBinaryBytes::from_vec(tail))?
            } else {
                builder.nil()?
            };
            let payload = prepend_reverse_byte_slice(builder, prefix, payload)?;
            if !step.complete {
                return builder.select_result(payload);
            }
            let data_tag = erly_symbols::Atom::from_utf8(b"data")
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let data_tag = builder.atom(data_tag)?;
            let socket_term = socket.clone().build(builder)?;
            let data = builder.tuple(&[data_tag, payload])?;
            let port_data = builder.tuple(&[socket_term, data])?;
            let messages = wrap_with_optional_passive(
                builder,
                socket_term,
                port_data,
                kind.passive_tag(),
                emit_passive,
            )?;
            builder.select_result(messages)
        })?;
        deferred_socket_slice_disposition(1, plan, step.count as u32, step.complete, emit_passive)
    }
}

impl_single_root_deferred_socket_builder!(SelectedDeferredSocketPortDataBuilder);

/// Selected bounded builder for one active UDP datagram.
///
/// The off-slot reader retains only typed address, control, and byte values.
/// Binary payloads complete in one destination pass. List payloads build one
/// bounded reverse slice at a time and expose only their partial tail to the
/// complete process root inventory.
#[doc(hidden)]
pub struct SelectedDeferredSocketDatagramBuilder {
    from: DatagramFrom,
    data: Vec<u8>,
    ancillary: Vec<DatagramAncillary>,
    list: bool,
    socket: SocketIdentity,
    emit_passive: bool,
    slice: SingleRootSliceState,
}

impl SelectedDeferredSocketDatagramBuilder {
    /// Copy one typed datagram while its exact scheduler FIFO head remains.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not a datagram or copying its
    /// address, payload, or ancillary values cannot reserve storage. The supplied
    /// delivery remains unchanged for the caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        let SocketMessage::Datagram {
            from: source_from,
            data: source_data,
            ancillary: source_ancillary,
            list,
        } = &delivery.message
        else {
            return Err(());
        };
        let from = match source_from {
            DatagramFrom::Inet(address) => DatagramFrom::Inet(*address),
            DatagramFrom::Unix(source) => {
                let mut path = Vec::new();
                path.try_reserve_exact(source.len()).map_err(|_| ())?;
                path.extend_from_slice(source);
                DatagramFrom::Unix(path)
            }
        };
        let mut data = Vec::new();
        data.try_reserve_exact(source_data.len()).map_err(|_| ())?;
        data.extend_from_slice(source_data);
        let mut ancillary = Vec::new();
        ancillary
            .try_reserve_exact(source_ancillary.len())
            .map_err(|_| ())?;
        ancillary.extend_from_slice(source_ancillary);
        Ok(Self {
            from,
            slice: SingleRootSliceState::new(if *list { data.len() } else { 0 }),
            data,
            ancillary,
            list: *list,
            socket: delivery.socket.clone(),
            emit_passive: delivery.emit_passive,
        })
    }

    fn prepare_slice(&self) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let step = self.slice.step();
        let bytes = &self.data[step.start..self.slice.remaining];
        let binary = if self.list {
            None
        } else {
            let mut data = Vec::new();
            data.try_reserve_exact(self.data.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            data.extend_from_slice(&self.data);
            Some(data)
        };
        let from = if step.complete {
            Some(match &self.from {
                DatagramFrom::Inet(address) => DatagramFrom::Inet(*address),
                DatagramFrom::Unix(source) => {
                    let mut path = Vec::new();
                    path.try_reserve_exact(source.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    path.extend_from_slice(source);
                    DatagramFrom::Unix(path)
                }
            })
        } else {
            None
        };
        let ancillary = if step.complete {
            Some(self.ancillary.as_slice())
        } else {
            None
        };
        let list = self.list;
        let socket = &self.socket;
        let emit_passive = self.emit_passive;
        let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
            let payload = if list {
                builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?
            } else {
                builder.binary(OwnedBinaryBytes::from_vec(
                    binary.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                ))?
            };
            let payload = prepend_reverse_byte_slice(builder, bytes, payload)?;
            if !step.complete {
                return builder.select_result(payload);
            }
            let from = from.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let (address, port) = match from {
                DatagramFrom::Inet(address) => {
                    let port = address.port();
                    let address = selected_socket_ip(builder, address.ip())?;
                    (address, builder.small(i64::from(port))?)
                }
                DatagramFrom::Unix(path) if path.is_empty() => {
                    let family = erly_symbols::Atom::from_utf8(b"unspec")
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let family = builder.atom(family)?;
                    let path = builder.binary(OwnedBinaryBytes::from_vec(path))?;
                    (builder.tuple(&[family, path])?, builder.small(0)?)
                }
                DatagramFrom::Unix(path) => {
                    let family = erly_symbols::Atom::from_utf8(b"local")
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let family = builder.atom(family)?;
                    let path = builder.binary(OwnedBinaryBytes::from_vec(path))?;
                    (builder.tuple(&[family, path])?, builder.small(0)?)
                }
            };
            let mut controls = builder.nil()?;
            let ancillary = ancillary.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            for control in ancillary.iter().rev() {
                let (name, value) = match control {
                    DatagramAncillary::Ttl(value) => ("ttl", *value),
                    DatagramAncillary::Tos(value) => ("tos", *value),
                    DatagramAncillary::TClass(value) => ("tclass", *value),
                };
                let name = erly_symbols::Atom::from_utf8(name.as_bytes())
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let name = builder.atom(name)?;
                let value = builder.small(i64::from(value))?;
                let control = builder.tuple(&[name, value])?;
                controls = builder.cons(control, controls)?;
            }
            let udp = erly_symbols::Atom::from_utf8(b"udp")
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let udp = builder.atom(udp)?;
            let socket_term = socket.clone().build(builder)?;
            let datagram = if ancillary.is_empty() {
                builder.tuple(&[udp, socket_term, address, port, payload])?
            } else {
                builder.tuple(&[udp, socket_term, address, port, controls, payload])?
            };
            let messages = wrap_with_optional_passive(
                builder,
                socket_term,
                datagram,
                "udp_passive",
                emit_passive,
            )?;
            builder.select_result(messages)
        })?;
        deferred_socket_slice_disposition(1, plan, step.count as u32, step.complete, emit_passive)
    }
}

impl_single_root_deferred_socket_builder!(SelectedDeferredSocketDatagramBuilder);

enum SelectedSocketSctpBuildPhase {
    PayloadOrCauses,
    EventInfoFlags,
    CurrentAncillaryFlags,
    AncillaryList,
}

#[derive(Clone, Copy)]
struct SelectedSctpSndRcvInfoFields {
    stream: u16,
    ssn: u16,
    ppid: u32,
    context: u32,
    timetolive: u32,
    tsn: u32,
    cumtsn: u32,
    assoc_id: i32,
}

impl From<&SctpSndRcvInfo> for SelectedSctpSndRcvInfoFields {
    fn from(info: &SctpSndRcvInfo) -> Self {
        Self {
            stream: info.stream,
            ssn: info.ssn,
            ppid: info.ppid,
            context: info.context,
            timetolive: info.timetolive,
            tsn: info.tsn,
            cumtsn: info.cumtsn,
            assoc_id: info.assoc_id,
        }
    }
}

pub(crate) fn selected_socket_atom<'build>(
    builder: &mut TermBuilder<'build>,
    name: &str,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    builder.atom(atom)
}

fn selected_socket_ip<'build>(
    builder: &mut TermBuilder<'build>,
    ip: std::net::IpAddr,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match ip {
        std::net::IpAddr::V4(address) => {
            let octets = address.octets();
            let a = builder.small(i64::from(octets[0]))?;
            let b = builder.small(i64::from(octets[1]))?;
            let c = builder.small(i64::from(octets[2]))?;
            let d = builder.small(i64::from(octets[3]))?;
            builder.tuple(&[a, b, c, d])
        }
        std::net::IpAddr::V6(address) => {
            let segments = address.segments();
            let a = builder.small(i64::from(segments[0]))?;
            let b = builder.small(i64::from(segments[1]))?;
            let c = builder.small(i64::from(segments[2]))?;
            let d = builder.small(i64::from(segments[3]))?;
            let e = builder.small(i64::from(segments[4]))?;
            let f = builder.small(i64::from(segments[5]))?;
            let g = builder.small(i64::from(segments[6]))?;
            let h = builder.small(i64::from(segments[7]))?;
            builder.tuple(&[a, b, c, d, e, f, g, h])
        }
    }
}

fn selected_sctp_sndrcvinfo<'build>(
    builder: &mut TermBuilder<'build>,
    info: SelectedSctpSndRcvInfoFields,
    flags: BuiltTerm<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let tag = selected_socket_atom(builder, "sctp_sndrcvinfo")?;
    let stream = builder.small(i64::from(info.stream))?;
    let ssn = builder.small(i64::from(info.ssn))?;
    let ppid = builder.small(i64::from(info.ppid))?;
    let context = builder.small(i64::from(info.context))?;
    let timetolive = builder.small(i64::from(info.timetolive))?;
    let tsn = builder.small(i64::from(info.tsn))?;
    let cumtsn = builder.small(i64::from(info.cumtsn))?;
    let assoc_id = builder.small(i64::from(info.assoc_id))?;
    builder.tuple(&[
        tag, stream, ssn, flags, ppid, context, timetolive, tsn, cumtsn, assoc_id,
    ])
}

/// Selected bounded builder state for one active SCTP delivery.
///
/// Construction copies the complete typed source before destination admission.
/// Later slices can therefore build each nested reverse list under the exact
/// process root inventory without retaining the scheduler FIFO head.
#[doc(hidden)]
pub struct SelectedDeferredSocketSctpBuilder {
    from: std::net::SocketAddr,
    ancillary: Vec<SctpSndRcvInfo>,
    payload: SctpPayload,
    socket: SocketIdentity,
    emit_passive: bool,
    phase: SelectedSocketSctpBuildPhase,
    next_payload_or_cause: usize,
    next_event_info_flag: usize,
    next_ancillary: usize,
    next_ancillary_flag: usize,
    payload_or_causes: ExecutionWord,
    event_info_flags: ExecutionWord,
    current_ancillary_flags: ExecutionWord,
    ancillary_list: ExecutionWord,
}

impl SelectedDeferredSocketSctpBuilder {
    /// Copy one typed SCTP delivery while its exact scheduler FIFO head remains.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not an SCTP message for an
    /// SCTP socket, or copying its payload, ancillary values, or event fields
    /// cannot reserve storage. The supplied delivery remains unchanged for the
    /// caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        let SocketMessage::Sctp {
            from,
            ancillary: source_ancillary,
            payload: source_payload,
        } = &delivery.message
        else {
            return Err(());
        };
        if delivery.kind != SocketKind::Sctp {
            return Err(());
        }

        let mut ancillary = Vec::new();
        ancillary
            .try_reserve_exact(source_ancillary.len())
            .map_err(|_| ())?;
        for info in source_ancillary {
            ancillary.push(info.try_deep_clone()?);
        }
        let payload = source_payload.try_deep_clone()?;

        let next_payload_or_cause = match &payload {
            SctpPayload::Data { data, list: true } => data.len(),
            SctpPayload::Event(SctpEvent::RemoteError { causes, .. }) => causes.len(),
            _ => 0,
        };
        let next_event_info_flag = match &payload {
            SctpPayload::Event(SctpEvent::SendFailed { info, .. }) => info.flags.len(),
            _ => 0,
        };
        let next_ancillary = ancillary.len();
        let next_ancillary_flag = ancillary.last().map_or(0, |info| info.flags.len());
        let nil = dreamvm_term::execution_word_proof().nil();
        let phase = if matches!(payload, SctpPayload::Event(SctpEvent::SendFailed { .. })) {
            SelectedSocketSctpBuildPhase::EventInfoFlags
        } else {
            SelectedSocketSctpBuildPhase::PayloadOrCauses
        };
        Ok(Self {
            from: *from,
            ancillary,
            payload,
            socket: delivery.socket.clone(),
            emit_passive: delivery.emit_passive,
            phase,
            next_payload_or_cause,
            next_event_info_flag,
            next_ancillary,
            next_ancillary_flag,
            payload_or_causes: nil,
            event_info_flags: nil,
            current_ancillary_flags: nil,
            ancillary_list: nil,
        })
    }

    fn yielded(
        plan: PreparedTermBuildPlan,
        reductions: u32,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        deferred_socket_yielded(4, plan, reductions)
    }

    fn complete(
        plan: PreparedTermBuildPlan,
        reductions: u32,
        message_count: usize,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        deferred_socket_complete(4, plan, reductions, message_count)
    }

    fn prepare_event_info_flags(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let SctpPayload::Event(SctpEvent::SendFailed { info, .. }) = &self.payload else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        if self.next_event_info_flag > info.flags.len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let count = self
            .next_event_info_flag
            .min(SOCKET_CHARLIST_CELLS_PER_SLICE);
        let start = self.next_event_info_flag - count;
        let flags = &info.flags[start..self.next_event_info_flag];
        let plan = PreparedTermBuildPlan::build(4, move |builder, roots| {
            let mut list = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            for flag in flags.iter().rev().copied() {
                let flag = selected_socket_atom(builder, flag.name())?;
                list = builder.cons(flag, list)?;
            }
            builder.select_result(list)
        })?;
        Self::yielded(plan, count as u32)
    }

    fn prepare_payload_or_causes(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        match &self.payload {
            SctpPayload::Data { data, list: true } => {
                if self.next_payload_or_cause > data.len() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let count = self
                    .next_payload_or_cause
                    .min(SOCKET_CHARLIST_CELLS_PER_SLICE);
                let start = self.next_payload_or_cause - count;
                let bytes = &data[start..self.next_payload_or_cause];
                let plan = PreparedTermBuildPlan::build(4, move |builder, roots| {
                    let list = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let list = prepend_reverse_byte_slice(builder, bytes, list)?;
                    builder.select_result(list)
                })?;
                Self::yielded(plan, count as u32)
            }
            SctpPayload::Data { data, list: false } => {
                let mut data_copy = Vec::new();
                data_copy
                    .try_reserve_exact(data.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                data_copy.extend_from_slice(data);
                let plan = PreparedTermBuildPlan::build(4, move |builder, _roots| {
                    let payload = builder.binary(OwnedBinaryBytes::from_vec(data_copy))?;
                    builder.select_result(payload)
                })?;
                Self::yielded(plan, 0)
            }
            SctpPayload::Event(event) => self.prepare_event(event),
        }
    }

    fn prepare_event(
        &self,
        event: &SctpEvent,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let (plan, reductions) = match event {
            SctpEvent::AssocChange {
                state,
                error,
                outbound_streams,
                inbound_streams,
                assoc_id,
            } => {
                let state = *state;
                let error = *error;
                let outbound_streams = *outbound_streams;
                let inbound_streams = *inbound_streams;
                let assoc_id = *assoc_id;
                (
                    PreparedTermBuildPlan::build(4, move |builder, _roots| {
                        let tag = selected_socket_atom(builder, "sctp_assoc_change")?;
                        let state = selected_socket_atom(builder, state.name())?;
                        let error = builder.small(i64::from(error))?;
                        let outbound_streams = builder.small(i64::from(outbound_streams))?;
                        let inbound_streams = builder.small(i64::from(inbound_streams))?;
                        let assoc_id = builder.small(i64::from(assoc_id))?;
                        let event = builder.tuple(&[
                            tag,
                            state,
                            error,
                            outbound_streams,
                            inbound_streams,
                            assoc_id,
                        ])?;
                        builder.select_result(event)
                    })?,
                    0,
                )
            }
            SctpEvent::PaddrChange {
                addr,
                state,
                error,
                assoc_id,
            } => {
                let addr = *addr;
                let state = *state;
                let error = *error;
                let assoc_id = *assoc_id;
                (
                    PreparedTermBuildPlan::build(4, move |builder, _roots| {
                        let tag = selected_socket_atom(builder, "sctp_paddr_change")?;
                        let addr = if let Some(addr) = addr {
                            let ip = selected_socket_ip(builder, addr.ip())?;
                            let port = builder.small(i64::from(addr.port()))?;
                            builder.tuple(&[ip, port])?
                        } else {
                            builder.nil()?
                        };
                        let state = selected_socket_atom(builder, state.name())?;
                        let error = builder.small(i64::from(error))?;
                        let assoc_id = builder.small(i64::from(assoc_id))?;
                        let event = builder.tuple(&[tag, addr, state, error, assoc_id])?;
                        builder.select_result(event)
                    })?,
                    0,
                )
            }
            SctpEvent::SendFailed {
                data_sent,
                error,
                info,
                assoc_id,
                data,
            } => {
                let data_sent = *data_sent;
                let error = *error;
                let info = SelectedSctpSndRcvInfoFields::from(info);
                let assoc_id = *assoc_id;
                let mut data_copy = Vec::new();
                data_copy
                    .try_reserve_exact(data.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                data_copy.extend_from_slice(data);
                (
                    PreparedTermBuildPlan::build(4, move |builder, roots| {
                        let tag = selected_socket_atom(builder, "sctp_send_failed")?;
                        let data_sent = selected_socket_atom(
                            builder,
                            if data_sent { "true" } else { "false" },
                        )?;
                        let error = builder.small(i64::from(error))?;
                        let flags = builder.existing(
                            roots
                                .get(1)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        let info = selected_sctp_sndrcvinfo(builder, info, flags)?;
                        let assoc_id = builder.small(i64::from(assoc_id))?;
                        let data = builder.binary(OwnedBinaryBytes::from_vec(data_copy))?;
                        let event =
                            builder.tuple(&[tag, data_sent, error, info, assoc_id, data])?;
                        builder.select_result(event)
                    })?,
                    0,
                )
            }
            SctpEvent::RemoteError {
                error,
                assoc_id,
                causes,
            } => {
                if self.next_payload_or_cause > causes.len() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let count = self
                    .next_payload_or_cause
                    .min(SOCKET_CHARLIST_CELLS_PER_SLICE);
                let start = self.next_payload_or_cause - count;
                let cause_slice = &causes[start..self.next_payload_or_cause];
                let error = *error;
                let assoc_id = *assoc_id;
                let complete = start == 0;
                (
                    PreparedTermBuildPlan::build(4, move |builder, roots| {
                        let mut causes = builder.existing(
                            roots
                                .first()
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?;
                        for cause in cause_slice.iter().rev().copied() {
                            let cause = builder.small(i64::from(cause))?;
                            causes = builder.cons(cause, causes)?;
                        }
                        if complete {
                            let tag = selected_socket_atom(builder, "sctp_remote_error")?;
                            let error = builder.small(i64::from(error))?;
                            let assoc_id = builder.small(i64::from(assoc_id))?;
                            causes = builder.tuple(&[tag, error, assoc_id, causes])?;
                        }
                        builder.select_result(causes)
                    })?,
                    count as u32,
                )
            }
            SctpEvent::ShutdownEvent { assoc_id } => {
                let assoc_id = *assoc_id;
                (
                    PreparedTermBuildPlan::build(4, move |builder, _roots| {
                        let tag = selected_socket_atom(builder, "sctp_shutdown_event")?;
                        let assoc_id = builder.small(i64::from(assoc_id))?;
                        let event = builder.tuple(&[tag, assoc_id])?;
                        builder.select_result(event)
                    })?,
                    0,
                )
            }
            SctpEvent::AdaptationEvent {
                adaptation_ind,
                assoc_id,
            } => {
                let adaptation_ind = *adaptation_ind;
                let assoc_id = *assoc_id;
                (
                    PreparedTermBuildPlan::build(4, move |builder, _roots| {
                        let tag = selected_socket_atom(builder, "sctp_adaptation_event")?;
                        let adaptation_ind = builder.small(i64::from(adaptation_ind))?;
                        let assoc_id = builder.small(i64::from(assoc_id))?;
                        let event = builder.tuple(&[tag, adaptation_ind, assoc_id])?;
                        builder.select_result(event)
                    })?,
                    0,
                )
            }
            SctpEvent::PdapiEvent { assoc_id } => {
                let assoc_id = *assoc_id;
                (
                    PreparedTermBuildPlan::build(4, move |builder, _roots| {
                        let tag = selected_socket_atom(builder, "sctp_pdapi_event")?;
                        let state = selected_socket_atom(builder, "partial_delivery_aborted")?;
                        let assoc_id = builder.small(i64::from(assoc_id))?;
                        let event = builder.tuple(&[tag, state, assoc_id])?;
                        builder.select_result(event)
                    })?,
                    0,
                )
            }
        };
        Self::yielded(plan, reductions)
    }

    fn prepare_current_ancillary_flags(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let index = self
            .next_ancillary
            .checked_sub(1)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let info = self
            .ancillary
            .get(index)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if self.next_ancillary_flag > info.flags.len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let count = self
            .next_ancillary_flag
            .min(SOCKET_CHARLIST_CELLS_PER_SLICE);
        let start = self.next_ancillary_flag - count;
        let complete = start == 0;
        let fields = SelectedSctpSndRcvInfoFields::from(info);
        let flags = &info.flags[start..self.next_ancillary_flag];
        let plan = PreparedTermBuildPlan::build(4, move |builder, roots| {
            let mut value = builder.existing(
                roots
                    .get(2)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            for flag in flags.iter().rev().copied() {
                let flag = selected_socket_atom(builder, flag.name())?;
                value = builder.cons(flag, value)?;
            }
            if complete {
                value = selected_sctp_sndrcvinfo(builder, fields, value)?;
            }
            builder.select_result(value)
        })?;
        Self::yielded(plan, count as u32)
    }

    fn prepare_ancillary_list(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        if self.next_ancillary > self.ancillary.len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        if self.next_ancillary > 1 {
            let plan = PreparedTermBuildPlan::build(4, move |builder, roots| {
                let info = builder.existing(
                    roots
                        .get(2)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let tail = builder.existing(
                    roots
                        .get(3)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let list = builder.cons(info, tail)?;
                builder.select_result(list)
            })?;
            return Self::yielded(plan, 1);
        }

        let prepend_current = self.next_ancillary == 1;
        let from = self.from;
        let socket = self.socket.clone();
        let emit_passive = self.emit_passive;
        let error = matches!(&self.payload, SctpPayload::Event(event) if event.is_error());
        let plan = PreparedTermBuildPlan::build(4, move |builder, roots| {
            let mut ancillary = builder.existing(
                roots
                    .get(3)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            if prepend_current {
                let info = builder.existing(
                    roots
                        .get(2)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                ancillary = builder.cons(info, ancillary)?;
            }
            let payload = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tag = selected_socket_atom(builder, if error { "sctp_error" } else { "sctp" })?;
            let socket = socket.build(builder)?;
            let address = selected_socket_ip(builder, from.ip())?;
            let port = builder.small(i64::from(from.port()))?;
            let body = builder.tuple(&[ancillary, payload])?;
            let message = builder.tuple(&[tag, socket, address, port, body])?;
            let messages =
                wrap_with_optional_passive(builder, socket, message, "sctp_passive", emit_passive)?;
            builder.select_result(messages)
        })?;
        Self::complete(
            plan,
            u32::from(prepend_current),
            1 + usize::from(emit_passive),
        )
    }

    fn prepare_slice(&self) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        match self.phase {
            SelectedSocketSctpBuildPhase::PayloadOrCauses => self.prepare_payload_or_causes(),
            SelectedSocketSctpBuildPhase::EventInfoFlags => self.prepare_event_info_flags(),
            SelectedSocketSctpBuildPhase::CurrentAncillaryFlags => {
                self.prepare_current_ancillary_flags()
            }
            SelectedSocketSctpBuildPhase::AncillaryList => self.prepare_ancillary_list(),
        }
    }
}

impl DeferredMessageBuilder for SelectedDeferredSocketSctpBuilder {
    fn prepare_selected(
        &self,
    ) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        self.prepare_slice()
    }

    fn selected_partial_root_mut(&mut self) -> Option<&mut ExecutionWord> {
        Some(match self.phase {
            SelectedSocketSctpBuildPhase::PayloadOrCauses => &mut self.payload_or_causes,
            SelectedSocketSctpBuildPhase::EventInfoFlags => &mut self.event_info_flags,
            SelectedSocketSctpBuildPhase::CurrentAncillaryFlags => {
                &mut self.current_ancillary_flags
            }
            SelectedSocketSctpBuildPhase::AncillaryList => &mut self.ancillary_list,
        })
    }

    fn commit_selected_yield(&mut self) {
        match self.phase {
            SelectedSocketSctpBuildPhase::EventInfoFlags => {
                self.next_event_info_flag = self
                    .next_event_info_flag
                    .saturating_sub(SOCKET_CHARLIST_CELLS_PER_SLICE);
                if self.next_event_info_flag == 0 {
                    self.phase = SelectedSocketSctpBuildPhase::PayloadOrCauses;
                }
            }
            SelectedSocketSctpBuildPhase::PayloadOrCauses => {
                self.next_payload_or_cause = self
                    .next_payload_or_cause
                    .saturating_sub(SOCKET_CHARLIST_CELLS_PER_SLICE);
                if self.next_payload_or_cause == 0 {
                    self.phase = if self.next_ancillary == 0 {
                        SelectedSocketSctpBuildPhase::AncillaryList
                    } else {
                        SelectedSocketSctpBuildPhase::CurrentAncillaryFlags
                    };
                }
            }
            SelectedSocketSctpBuildPhase::CurrentAncillaryFlags => {
                self.next_ancillary_flag = self
                    .next_ancillary_flag
                    .saturating_sub(SOCKET_CHARLIST_CELLS_PER_SLICE);
                if self.next_ancillary_flag == 0 {
                    self.phase = SelectedSocketSctpBuildPhase::AncillaryList;
                }
            }
            SelectedSocketSctpBuildPhase::AncillaryList => {
                debug_assert!(self.next_ancillary > 1);
                self.next_ancillary = self.next_ancillary.saturating_sub(1);
                self.next_ancillary_flag = self.ancillary[self.next_ancillary - 1].flags.len();
                self.current_ancillary_flags = dreamvm_term::execution_word_proof().nil();
                self.phase = SelectedSocketSctpBuildPhase::CurrentAncillaryFlags;
            }
        }
    }

    fn visit_execution_word_roots_mut<'roots>(
        &'roots mut self,
        visit: &mut dyn FnMut(&'roots mut ExecutionWord),
    ) {
        visit(&mut self.payload_or_causes);
        visit(&mut self.event_info_flags);
        visit(&mut self.current_ancillary_flags);
        visit(&mut self.ancillary_list);
    }

    fn term_root_count(&self) -> usize {
        4
    }
}

/// Selected bounded builder for one active framed BINARY-mode delivery.
///
/// The first slice establishes the binary or nil tail, then builds at most one
/// bounded chunk of the header prefix. Later slices retain only the partial
/// payload root. This preserves the exact OTP distinction between a proper
/// list (`header > len`) and an improper list with an empty binary tail
/// (`header == len`).
#[doc(hidden)]
pub struct SelectedDeferredSocketFramedBuilder {
    data: Vec<u8>,
    header: u32,
    socket: SocketIdentity,
    kind: SocketKind,
    emit_passive: bool,
    slice: SingleRootSliceState,
}

impl SelectedDeferredSocketFramedBuilder {
    /// Copy one typed frame while the exact scheduler FIFO head remains live.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not a framed binary message
    /// or copying its bytes cannot reserve storage. The supplied delivery remains
    /// unchanged for the caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        let SocketMessage::Framed {
            data: source,
            header,
        } = &delivery.message
        else {
            return Err(());
        };
        let mut data = Vec::new();
        data.try_reserve_exact(source.len()).map_err(|_| ())?;
        data.extend_from_slice(source);
        let next_prefix = if *header == 0 {
            0
        } else {
            (*header as usize).min(data.len())
        };
        Ok(Self {
            data,
            header: *header,
            socket: delivery.socket.clone(),
            kind: delivery.kind,
            emit_passive: delivery.emit_passive,
            slice: SingleRootSliceState::new(next_prefix),
        })
    }

    fn prepare_slice(&self) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let step = self.slice.step();
        let prefix = &self.data[step.start..self.slice.remaining];
        let tail = if !self.slice.started && (self.header as usize) <= self.data.len() {
            let tail_start = if self.header == 0 {
                0
            } else {
                self.slice.remaining
            };
            let mut tail = Vec::new();
            tail.try_reserve_exact(self.data.len() - tail_start)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            tail.extend_from_slice(&self.data[tail_start..]);
            Some(tail)
        } else {
            None
        };
        let started = self.slice.started;
        let socket = &self.socket;
        let kind = self.kind;
        let emit_passive = self.emit_passive;
        let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
            let payload = if started {
                builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?
            } else if let Some(tail) = tail {
                builder.binary(OwnedBinaryBytes::from_vec(tail))?
            } else {
                builder.nil()?
            };
            let payload = prepend_reverse_byte_slice(builder, prefix, payload)?;
            if !step.complete {
                return builder.select_result(payload);
            }
            let data_tag = erly_symbols::Atom::from_utf8(kind.data_tag().as_bytes())
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let data_tag = builder.atom(data_tag)?;
            let socket_term = socket.clone().build(builder)?;
            let data = builder.tuple(&[data_tag, socket_term, payload])?;
            let messages = wrap_with_optional_passive(
                builder,
                socket_term,
                data,
                kind.passive_tag(),
                emit_passive,
            )?;
            builder.select_result(messages)
        })?;
        deferred_socket_slice_disposition(1, plan, step.count as u32, step.complete, emit_passive)
    }
}

impl_single_root_deferred_socket_builder!(SelectedDeferredSocketFramedBuilder);

/// Selected bounded builder for one active `{mode, list}` socket delivery.
///
/// The reader and scheduler retain raw bytes only. Once the copied source owns
/// its destination placeholder, this builder constructs the charlist in
/// bounded reverse chunks and exposes its one partial tail to the complete
/// process root inventory between slices.
#[doc(hidden)]
pub struct SelectedDeferredSocketListBuilder {
    data: Vec<u8>,
    socket: SocketIdentity,
    kind: SocketKind,
    emit_passive: bool,
    slice: SingleRootSliceState,
}

impl SelectedDeferredSocketListBuilder {
    /// Copy one list delivery while the exact scheduler FIFO head remains live.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the delivery is not a framed list message or
    /// copying its bytes cannot reserve storage. The supplied delivery remains
    /// unchanged for the caller to retain or retry.
    #[allow(
        clippy::result_unit_err,
        reason = "destination preparation exposes refusal without mutating the retained delivery source"
    )]
    pub fn try_from_delivery(delivery: &PendingDelivery) -> Result<Self, ()> {
        let SocketMessage::FramedList(source) = &delivery.message else {
            return Err(());
        };
        let mut data = Vec::new();
        data.try_reserve_exact(source.len()).map_err(|_| ())?;
        data.extend_from_slice(source);
        Ok(Self {
            slice: SingleRootSliceState::new(data.len()),
            data,
            socket: delivery.socket.clone(),
            kind: delivery.kind,
            emit_passive: delivery.emit_passive,
        })
    }

    fn prepare_slice(&self) -> Result<PreparedDeferredMessageBuild, RegionSetTermBuildRejection> {
        let step = self.slice.step();
        let bytes = &self.data[step.start..self.slice.remaining];
        let socket = &self.socket;
        let kind = self.kind;
        let emit_passive = self.emit_passive;
        let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
            let list = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let list = prepend_reverse_byte_slice(builder, bytes, list)?;
            if !step.complete {
                return builder.select_result(list);
            }
            let data_tag = erly_symbols::Atom::from_utf8(kind.data_tag().as_bytes())
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let data_tag = builder.atom(data_tag)?;
            let socket_term = socket.clone().build(builder)?;
            let data = builder.tuple(&[data_tag, socket_term, list])?;
            let messages = wrap_with_optional_passive(
                builder,
                socket_term,
                data,
                kind.passive_tag(),
                emit_passive,
            )?;
            builder.select_result(messages)
        })?;
        deferred_socket_slice_disposition(1, plan, step.count as u32, step.complete, emit_passive)
    }
}

impl_single_root_deferred_socket_builder!(SelectedDeferredSocketListBuilder);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn test_registry() -> SocketDeliveryRegistry {
        SocketDeliveryRegistry::new(VmIdentityDomain::new())
    }

    fn test_pid(registry: &SocketDeliveryRegistry, n: u32) -> Pid {
        registry
            .identity_domain
            .mint_pid(n, 0)
            .expect("valid local test pid")
    }

    fn standalone_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
    }

    fn dummy_socket_ref() -> ResourceRef {
        crate::Resource::new_unregistered(()).as_resource_ref()
    }

    fn registered_owner(registry: &SocketDeliveryRegistry, id: u64) -> Pid {
        registry
            .inner
            .lock()
            .expect("socket delivery registry poisoned")
            .sockets
            .get(&id)
            .expect("registered socket")
            .owner
            .clone()
    }

    #[test]
    fn owner_transfer_pause_commits_provider_and_registry_before_rearming() {
        let registry = Arc::new(test_registry());
        let old_owner = test_pid(&registry, 70);
        let new_owner = test_pid(&registry, 71);
        let socket = dummy_socket_ref();
        let id = registry
            .register(old_owner.clone(), socket.clone(), SocketKind::Tcp)
            .expect("local socket registration");
        assert!(registry.arm(id, ActiveMode::True, old_owner.clone(), None));

        let pause =
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &socket, &old_owner)
                .expect("exact old-owner pause");
        assert_eq!(pause.prior_active(), ActiveMode::True);
        assert_eq!(registry.active_mode(id), Some(ActiveMode::Passive));

        let mut provider_owner = old_owner.clone();
        pause
            .commit_with_owner(new_owner.clone(), |owner| {
                provider_owner = owner.clone();
                true
            })
            .expect("retarget exact socket");

        assert_eq!(provider_owner, new_owner);
        assert_eq!(registered_owner(&registry, id), new_owner);
        assert_eq!(registry.active_mode(id), Some(ActiveMode::True));
    }

    #[test]
    fn owner_transfer_cutoff_drains_old_prefix_before_new_owner_delivery() {
        let registry = Arc::new(test_registry());
        let old_owner = test_pid(&registry, 79);
        let new_owner = test_pid(&registry, 80);
        let socket = dummy_socket_ref();
        let (tx, rx) = channel();
        let id = registry
            .register(old_owner.clone(), socket.clone(), SocketKind::Udp)
            .expect("local socket registration");
        assert!(registry.arm(id, ActiveMode::True, old_owner.clone(), Some(rx),));

        tx.send(SocketMessage::Data(b"old-prefix".to_vec()))
            .expect("reader publication before quiescence");
        let old_prefix = registry.drain();
        assert_eq!(old_prefix.len(), 1);
        assert_eq!(old_prefix[0].owner, old_owner);

        let pause =
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &socket, &old_owner)
                .expect("cutoff after old-prefix drain");
        pause
            .commit_with_owner(new_owner.clone(), |_| true)
            .expect("retarget exact socket");

        tx.send(SocketMessage::Data(b"new-suffix".to_vec()))
            .expect("reader publication after rearm");
        let new_suffix = registry.drain();
        assert_eq!(new_suffix.len(), 1);
        assert_eq!(new_suffix[0].owner, new_owner);
    }

    #[test]
    fn dropped_owner_transfer_pause_leaves_old_owner_passive() {
        let registry = Arc::new(test_registry());
        let old_owner = test_pid(&registry, 72);
        let socket = dummy_socket_ref();
        let id = registry
            .register(old_owner.clone(), socket.clone(), SocketKind::Udp)
            .expect("local socket registration");
        assert!(registry.arm(id, ActiveMode::Once, old_owner.clone(), None));

        let pause =
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &socket, &old_owner)
                .expect("exact old-owner pause");
        drop(pause);

        assert_eq!(registered_owner(&registry, id), old_owner);
        assert_eq!(registry.active_mode(id), Some(ActiveMode::Passive));
    }

    #[test]
    fn owner_transfer_pause_rejects_stale_authority_without_mutation() {
        let registry = Arc::new(test_registry());
        let old_owner = test_pid(&registry, 73);
        let other_owner = test_pid(&registry, 74);
        let socket = dummy_socket_ref();
        let other_socket = dummy_socket_ref();
        let id = registry
            .register(old_owner.clone(), socket.clone(), SocketKind::Tcp)
            .expect("local socket registration");
        assert!(registry.arm(id, ActiveMode::True, old_owner.clone(), None));

        assert!(matches!(
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &other_socket, &old_owner),
            Err(SocketOwnerTransferPauseError::SocketMismatch)
        ));
        assert!(matches!(
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &socket, &other_owner),
            Err(SocketOwnerTransferPauseError::NotOwner)
        ));
        assert_eq!(registered_owner(&registry, id), old_owner);
        assert_eq!(registry.active_mode(id), Some(ActiveMode::True));
    }

    #[test]
    fn owner_transfer_provider_failure_retires_active_mode() {
        let registry = Arc::new(test_registry());
        let old_owner = test_pid(&registry, 75);
        let new_owner = test_pid(&registry, 76);
        let socket = dummy_socket_ref();
        let id = registry
            .register(old_owner.clone(), socket.clone(), SocketKind::Tcp)
            .expect("local socket registration");
        assert!(registry.arm(id, ActiveMode::True, old_owner.clone(), None));
        let pause =
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &socket, &old_owner)
                .expect("exact old-owner pause");

        assert_eq!(
            pause.commit_with_owner(new_owner, |_| false),
            Err(SocketOwnerTransferPauseError::ProviderClosed)
        );
        assert_eq!(registered_owner(&registry, id), old_owner);
        assert_eq!(registry.active_mode(id), Some(ActiveMode::Passive));
    }

    #[test]
    fn owner_transfer_rejects_foreign_target_after_pause() {
        let registry = Arc::new(test_registry());
        let old_owner = test_pid(&registry, 77);
        let foreign_owner = VmIdentityDomain::new()
            .mint_pid(78, 0)
            .expect("foreign owner");
        let socket = dummy_socket_ref();
        let id = registry
            .register(old_owner.clone(), socket.clone(), SocketKind::Udp)
            .expect("local socket registration");
        assert!(registry.arm(id, ActiveMode::Once, old_owner.clone(), None));
        let pause =
            SocketDeliveryRegistry::pause_owner_transfer(&registry, id, &socket, &old_owner)
                .expect("exact old-owner pause");

        assert_eq!(
            pause.commit_with_owner(foreign_owner, |_| true),
            Err(SocketOwnerTransferPauseError::Missing)
        );
        assert_eq!(registered_owner(&registry, id), old_owner);
        assert_eq!(registry.active_mode(id), Some(ActiveMode::Passive));
    }

    #[test]
    fn passive_socket_buffers_and_delivers_nothing() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 1), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::Passive, test_pid(&reg, 1), Some(rx));
        tx.send(SocketMessage::Data(b"hello".to_vec())).unwrap();

        let delivered = reg.drain();
        assert!(delivered.is_empty(), "passive socket must deliver nothing");
        reg.deregister(id);
    }

    #[test]
    fn zero_count_is_normalized_to_passive_without_consuming_data() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let owner = test_pid(&reg, 43);
        let id = reg
            .register(owner.clone(), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::Multi(0), owner.clone(), Some(rx));
        tx.send(SocketMessage::Data(b"queued".to_vec())).unwrap();

        assert_eq!(reg.active_mode(id), Some(ActiveMode::Passive));
        assert!(reg.drain().is_empty());

        reg.arm(id, ActiveMode::Once, owner, None);
        assert_eq!(reg.drain().len(), 1, "the buffered message was not lost");
    }

    #[test]
    fn prepared_passive_notice_binds_only_same_vm_execution_owner() {
        let registry = Arc::new(test_registry());
        let original = test_pid(&registry, 81);
        let current = test_pid(&registry, 82);
        let foreign = VmIdentityDomain::new().mint_pid(83, 0).unwrap();
        let port = registry.identity_domain().mint_port(9).unwrap();
        let mut notice = registry
            .prepare_passive_notice(original.clone(), port.clone(), SocketKind::Udp)
            .unwrap();
        assert!(!notice.bind_passive_owner(&port, &foreign));
        assert!(
            !notice
                .bind_passive_owner(&registry.identity_domain().mint_port(10).unwrap(), &current)
        );
        assert_eq!(registry.inner.lock().unwrap().reserved_notices, 1);
        assert!(notice.bind_passive_owner(&port, &current));
        assert_eq!(registry.inner.lock().unwrap().reserved_notices, 1);
        notice.commit();
        assert!(registry.drain_where(|pid| pid == &original).is_empty());
        let delivered = registry.drain_where(|pid| pid == &current);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].owner, current);
        assert!(
            delivered[0]
                .socket
                .same_identity(&SocketIdentity::Port(port.clone()))
        );
        assert!(matches!(delivered[0].message, SocketMessage::Passive));
        assert!(registry.drain().is_empty());
        assert_eq!(registry.inner.lock().unwrap().reserved_notices, 0);

        let mut captured = registry
            .prepare_empty_out_notice(original.clone(), port.clone())
            .unwrap();
        assert!(!captured.bind_passive_owner(&port, &current));
        captured.commit();
        assert!(registry.drain_where(|pid| pid == &current).is_empty());
        let delivered = registry.drain_where(|pid| pid == &original);
        assert_eq!(delivered.len(), 1);
        assert!(matches!(delivered[0].message, SocketMessage::EmptyOutQueue));
    }

    #[test]
    fn immediate_passive_notification_needs_no_reader_registration() {
        let reg = Arc::new(test_registry());
        let owner = test_pid(&reg, 41);
        assert!(reg.notify_passive(owner.clone(), dummy_socket_ref(), SocketKind::Udp));

        let delivered = reg.drain_where(|pid| pid == &owner);
        assert_eq!(delivered.len(), 1);
        assert!(matches!(delivered[0].message, SocketMessage::Passive));
        assert_eq!(delivered[0].kind, SocketKind::Udp);
        assert!(!delivered[0].emit_passive);
        assert!(reg.drain().is_empty(), "notification is delivered once");

        let port = reg.identity_domain().mint_port(7).unwrap();
        let mut decode = dreamvm_etf::SelectedEtfDecodeSession::new(
            vec![131, 104, 2, 97, 7, 106].into_boxed_slice(),
            dreamvm_etf::SelectedEtfDecodeOptions::new(false, false),
            reg.identity_domain().clone(),
            dreamvm_etf::SelectedEtfTermBuildLimits::unlimited(),
        );
        let caller_tag = loop {
            match decode.resume(64) {
                dreamvm_etf::SelectedEtfDecodeProgress::Pending { session, .. } => decode = session,
                dreamvm_etf::SelectedEtfDecodeProgress::Ready { decoded, .. } => {
                    break Arc::new(decoded.into_parts().0);
                }
                _ => panic!("scalar caller tag decodes without effects"),
            }
        };
        let empty =
            SocketDeliveryRegistry::prepare_empty_out_notice(&reg, owner.clone(), port.clone())
                .unwrap();
        let reply = SocketDeliveryRegistry::prepare_inet_reply_notice(
            &reg,
            owner.clone(),
            port.clone(),
            caller_tag,
        )
        .unwrap();
        let (closed, receipt) =
            SocketDeliveryRegistry::prepare_tcp_closed_notice(&reg, owner.clone(), port.clone())
                .unwrap();
        let cancelled =
            SocketDeliveryRegistry::prepare_tcp_closed_notice(&reg, owner.clone(), port).unwrap();
        drop(cancelled);
        // Drains and ordinary passive publication keep outstanding credits.
        assert!(reg.notify_passive(owner.clone(), dummy_socket_ref(), SocketKind::Udp));
        assert_eq!(reg.drain().len(), 1);
        assert!(reg.drain().is_empty());
        empty.commit();
        reply.commit_inet_reply(Err(erly_symbols::Atom::known("einval")));
        closed.commit();
        let notices = reg.drain_where(|pid| pid == &owner);
        assert_eq!(notices.len(), 3);
        assert!(matches!(notices[0].message, SocketMessage::EmptyOutQueue));
        assert!(
            matches!(&notices[1].message, SocketMessage::InetReply { tag: _, result: Err(reason) }
            if reason.as_str() == "einval")
        );
        assert!(matches!(notices[2].message, SocketMessage::ClosedNotice(_)));
        assert!(!receipt.is_published());
        receipt.complete();
        assert!(receipt.is_published());
        assert_eq!(reg.inner.lock().unwrap().reserved_notices, 0);
        assert!(reg.drain().is_empty());
    }

    #[test]
    fn notices_for_an_exited_owner_are_discarded_and_settled() {
        let reg = Arc::new(test_registry());
        let owner = test_pid(&reg, 42);
        let port = reg.identity_domain.mint_port(7).expect("local port");
        let (closed, receipt) =
            SocketDeliveryRegistry::prepare_tcp_closed_notice(&reg, owner.clone(), port).unwrap();
        closed.commit();
        assert!(reg.notify_passive(owner.clone(), dummy_socket_ref(), SocketKind::Tcp));

        // A sibling scheduler's process stays queued.
        assert!(
            reg.drain_where_with_driver_home(|_| DrainDisposition::Leave, None)
                .is_empty()
        );
        assert_eq!(reg.pending_passive_count.load(Ordering::Relaxed), 2);
        assert!(!receipt.is_published());

        // A process that left the VM can never take them: drop, do not strand.
        assert!(
            reg.drain_where_with_driver_home(|_| DrainDisposition::Discard, None)
                .is_empty()
        );
        assert_eq!(reg.pending_passive_count.load(Ordering::Relaxed), 0);
        assert!(receipt.is_published(), "a discarded Closed receipt settles");
    }

    #[test]
    fn a_panicking_wake_does_not_strand_the_other_discarded_receipts() {
        let reg = Arc::new(test_registry());
        let owner = test_pid(&reg, 42);
        let receipts: Vec<_> = (1..=2)
            .map(|n| {
                let port = reg.identity_domain.mint_port(n).expect("local port");
                let (closed, receipt) =
                    SocketDeliveryRegistry::prepare_tcp_closed_notice(&reg, owner.clone(), port)
                        .unwrap();
                closed.commit();
                receipt
            })
            .collect();

        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&wakes);
        reg.register_waker(Arc::new(move || {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("deliberate wake panic");
            }
        }));
        let drained = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reg.drain_where_with_driver_home(|_| DrainDisposition::Discard, None)
        }));

        assert!(drained.is_err(), "the first wake panic is re-raised");
        assert!(receipts.iter().all(ClosedSocketNoticeReceipt::is_published));
    }

    #[test]
    fn immediate_passive_notification_waits_for_owning_scheduler() {
        let reg = test_registry();
        let owner = test_pid(&reg, 42);
        assert!(reg.notify_passive(owner.clone(), dummy_socket_ref(), SocketKind::Tcp));

        assert!(reg.drain_where(|_| false).is_empty());
        let delivered = reg.drain_where(|pid| pid == &owner);
        assert_eq!(delivered.len(), 1);
        assert!(matches!(delivered[0].message, SocketMessage::Passive));
    }

    #[test]
    fn active_once_delivers_exactly_one_then_reverts() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 2), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::Once, test_pid(&reg, 2), Some(rx));
        tx.send(SocketMessage::Data(b"a".to_vec())).unwrap();
        tx.send(SocketMessage::Data(b"b".to_vec())).unwrap();

        let first = reg.drain();
        assert_eq!(first.len(), 1, "active:once delivers exactly one");
        assert!(
            !first[0].emit_passive,
            "once does not emit a passive notice"
        );

        // Second drain: socket is now passive, second message stays buffered.
        let second = reg.drain();
        assert!(
            second.is_empty(),
            "after once, socket is passive: no further delivery"
        );
    }

    #[test]
    fn active_multi_counts_down_and_emits_passive() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 3), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::Multi(2), test_pid(&reg, 3), Some(rx));
        tx.send(SocketMessage::Data(b"1".to_vec())).unwrap();
        tx.send(SocketMessage::Data(b"2".to_vec())).unwrap();
        tx.send(SocketMessage::Data(b"3".to_vec())).unwrap();

        let delivered = reg.drain();
        assert_eq!(delivered.len(), 2, "active:2 delivers exactly two");
        assert!(!delivered[0].emit_passive, "first does not emit passive");
        assert!(
            delivered[1].emit_passive,
            "second (count -> 0) emits a passive notice"
        );
    }

    #[test]
    fn active_true_delivers_all_buffered() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 4), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::True, test_pid(&reg, 4), Some(rx));
        for i in 0..5 {
            tx.send(SocketMessage::Data(vec![i])).unwrap();
        }
        let delivered = reg.drain();
        assert_eq!(delivered.len(), 5, "active:true delivers all buffered");
    }

    #[test]
    fn closed_is_terminal() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 5), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::True, test_pid(&reg, 5), Some(rx));
        tx.send(SocketMessage::Data(b"x".to_vec())).unwrap();
        tx.send(SocketMessage::Closed).unwrap();
        tx.send(SocketMessage::Data(b"never".to_vec())).unwrap();

        let delivered = reg.drain();
        // Data then Closed; the post-close data is never delivered.
        assert_eq!(delivered.len(), 2);
        assert!(matches!(delivered[0].message, SocketMessage::Data(_)));
        assert!(matches!(delivered[1].message, SocketMessage::Closed));

        // Subsequent drains yield nothing (finished).
        let after = reg.drain();
        assert!(after.is_empty());
    }

    #[test]
    fn framing_error_expands_to_error_then_closed() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 6), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::True, test_pid(&reg, 6), Some(rx));
        tx.send(SocketMessage::ErrorThenClosed("emsgsize".into()))
            .unwrap();
        tx.send(SocketMessage::Data(b"never".to_vec())).unwrap();

        let delivered = reg.drain();
        assert_eq!(delivered.len(), 2);
        assert!(matches!(
            &delivered[0].message,
            SocketMessage::Error(reason) if reason == "emsgsize"
        ));
        assert!(matches!(delivered[1].message, SocketMessage::Closed));
        assert!(reg.drain().is_empty());
    }

    /// A flood of buffered messages on an `{active, true}` socket is pulled in
    /// one drain: there is no per-socket bound on the backlog.
    #[test]
    fn active_true_drains_the_whole_flooded_backlog() {
        let reg = test_registry();
        let (tx, rx) = channel();
        let id = reg
            .register(test_pid(&reg, 20), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        reg.arm(id, ActiveMode::True, test_pid(&reg, 20), Some(rx));

        let flood = 2000;
        for i in 0..flood {
            tx.send(SocketMessage::Data(vec![i as u8])).unwrap();
        }
        assert_eq!(reg.drain().len(), flood);
        reg.deregister(id);
    }

    #[test]
    fn waker_fans_out_to_every_registered_callback() {
        // The reader-task wakeup seam: the registry fans a single `wake()` out
        // to every scheduler that installed a callback, so each parked
        // scheduler unblocks and drains its own deliveries. (At N>1 the per-VM
        // registry is shared; firing all wakers is what wakes the right owner.)
        use std::sync::atomic::{AtomicUsize, Ordering};

        let reg = test_registry();
        let fired_a = Arc::new(AtomicUsize::new(0));
        let fired_b = Arc::new(AtomicUsize::new(0));

        let a = Arc::clone(&fired_a);
        reg.register_waker(Arc::new(move || {
            a.fetch_add(1, Ordering::SeqCst);
        }));
        let b = Arc::clone(&fired_b);
        reg.register_waker(Arc::new(move || {
            b.fetch_add(1, Ordering::SeqCst);
        }));

        // A handle minted before the second push still sees both callbacks: the
        // handle shares the registry's waker list, not a snapshot.
        let waker = reg.waker();
        waker.wake();
        waker.wake();

        assert_eq!(
            fired_a.load(Ordering::SeqCst),
            2,
            "callback A fired per wake"
        );
        assert_eq!(
            fired_b.load(Ordering::SeqCst),
            2,
            "callback B fired per wake"
        );
    }

    #[test]
    fn waker_with_no_callbacks_is_a_noop() {
        // A registry with no scheduler waker installed (bare-unit / off-slot)
        // must not panic on wake -- the delivery just drains on the next
        // bounded park.
        let reg = test_registry();
        reg.waker().wake();
    }

    #[test]
    fn two_registries_isolate() {
        // Independent SocketDeliveryRegistry instances must never see each
        // other's registrations -- the cross-VM isolation invariant.
        let reg_a = test_registry();
        let reg_b = test_registry();

        let (tx_a, rx_a) = channel();
        let (tx_b, rx_b) = channel();

        let id_a = reg_a
            .register(test_pid(&reg_a, 10), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        let id_b = reg_b
            .register(test_pid(&reg_b, 11), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");

        reg_a.arm(id_a, ActiveMode::True, test_pid(&reg_a, 10), Some(rx_a));
        reg_b.arm(id_b, ActiveMode::True, test_pid(&reg_b, 11), Some(rx_b));

        tx_a.send(SocketMessage::Data(b"alpha".to_vec())).unwrap();
        tx_b.send(SocketMessage::Data(b"beta".to_vec())).unwrap();

        let drained_a = reg_a.drain();
        let drained_b = reg_b.drain();

        assert_eq!(drained_a.len(), 1, "VM A drained its own message");
        assert!(
            matches!(&drained_a[0].message, SocketMessage::Data(b) if b == b"alpha"),
            "VM A's drain returns only its own payload"
        );
        assert_eq!(drained_b.len(), 1, "VM B drained its own message");
        assert!(
            matches!(&drained_b[0].message, SocketMessage::Data(b) if b == b"beta"),
            "VM B's drain returns only its own payload"
        );
    }

    #[test]
    fn same_visible_foreign_and_external_owners_are_rejected() {
        let domain = VmIdentityDomain::new();
        let reg = SocketDeliveryRegistry::new(domain.clone());
        let local = domain.mint_pid(21, 4).expect("local owner");
        let foreign = VmIdentityDomain::new()
            .mint_pid(21, 4)
            .expect("foreign owner");
        let external = Pid::external(local.to_erly());

        assert_eq!(
            reg.register(foreign.clone(), dummy_socket_ref(), SocketKind::Tcp),
            None
        );
        assert_eq!(
            reg.register(external.clone(), dummy_socket_ref(), SocketKind::Tcp),
            None
        );
        assert_eq!(reg.registration_count(), 0);

        let id = reg
            .register(local.clone(), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        assert!(!reg.arm(id, ActiveMode::True, foreign.clone(), None));
        assert!(!reg.arm(id, ActiveMode::True, external.clone(), None));
        assert_eq!(reg.active_mode(id), Some(ActiveMode::Passive));
        assert!(!reg.set_owner(id, foreign));
        assert!(!reg.set_owner(id, external));
        assert!(
            !reg.notify_passive(
                VmIdentityDomain::new()
                    .mint_pid(21, 4)
                    .expect("foreign owner"),
                dummy_socket_ref(),
                SocketKind::Tcp,
            )
        );
        assert!(reg.drain().is_empty());
    }

    #[test]
    fn canonical_port_delivery_rejects_equal_wire_foreign_identity() {
        let domain = VmIdentityDomain::new();
        let reg = Arc::new(SocketDeliveryRegistry::new(domain.clone()));
        let owner = domain.mint_pid(23, 0).unwrap();
        let port = domain.mint_port(7).unwrap();
        let foreign = VmIdentityDomain::new().mint_port(7).unwrap();
        assert_eq!(port, foreign, "wire equality does not qualify custody");
        assert!(
            reg.register(
                owner.clone(),
                SocketIdentity::Port(foreign.clone()),
                SocketKind::Tcp
            )
            .is_none()
        );
        let id = reg
            .register(
                owner.clone(),
                SocketIdentity::Port(port.clone()),
                SocketKind::Tcp,
            )
            .unwrap();
        assert!(matches!(
            SocketDeliveryRegistry::pause_owner_transfer(
                &reg,
                id,
                SocketIdentity::Port(foreign.clone()),
                &owner
            ),
            Err(SocketOwnerTransferPauseError::SocketMismatch)
        ));
        assert!(!reg.notify_passive(
            owner.clone(),
            SocketIdentity::Port(foreign),
            SocketKind::Tcp
        ));
        assert!(reg.notify_passive(
            owner.clone(),
            SocketIdentity::Port(port.clone()),
            SocketKind::Tcp
        ));
        let delivery = reg.drain().pop().unwrap();
        assert_eq!(delivery.owner, owner);
        let SocketIdentity::Port(retained) = delivery.socket else {
            panic!("canonical notice retains its Port")
        };
        assert!(retained.local_parts(&domain).is_some());
        assert_eq!(retained, port);
    }

    #[test]
    fn retained_owner_survives_distribution_activation() {
        use dreamvm_term::{NodeIdentityReservation, NodeName};

        let domain = VmIdentityDomain::new();
        let reg = SocketDeliveryRegistry::new(domain.clone());
        let owner = domain.mint_pid(22, 1).expect("local owner");
        let (tx, rx) = channel();
        let id = reg
            .register(owner.clone(), dummy_socket_ref(), SocketKind::Tcp)
            .expect("local owner");
        assert!(reg.arm(id, ActiveMode::Once, owner.clone(), Some(rx)));

        let token = domain.begin_distribution_incarnation().unwrap();
        let node = NodeName::parse("sockets@lifecycle.test").unwrap();
        let mut reservation = NodeIdentityReservation::exact(node.clone(), 19).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        tx.send(SocketMessage::Data(b"after-activation".to_vec()))
            .unwrap();
        let delivered = reg.drain();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].owner, owner);
        assert_eq!(delivered[0].owner.node_atom().as_str(), node.as_str());
    }

    // -- Mutex poisoning ----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_registry_locks_do_not_disable_socket_delivery() {
        let registry = std::sync::Arc::new(test_registry());
        let owner_pid = test_pid(&registry, 1);

        let owner = std::sync::Arc::clone(&registry);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.inner.lock().expect("registry lock");
                panic!("poison the socket registry");
            })
            .join()
            .is_err()
        );

        let id = registry
            .register(owner_pid, dummy_socket_ref(), SocketKind::Tcp)
            .expect("registration survives the poisoned lock");
        assert!(registry.active_mode(id).is_some());
        registry.deregister(id);

        let owner = std::sync::Arc::clone(&registry);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.wakers.lock().expect("waker lock");
                panic!("poison the waker list");
            })
            .join()
            .is_err()
        );

        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&fired);
        registry.register_waker(std::sync::Arc::new(move || {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }));
        registry.waker().wake();
        assert!(fired.load(std::sync::atomic::Ordering::Relaxed));
    }

    // `owner_keep` is caller-supplied code running inside the critical
    // section, so `drain_where` decides against the intact queue before it
    // takes the queue apart. A panicking predicate must leave every pending
    // passive notification queued for the next drain.
    #[test]
    fn a_panicking_owner_predicate_loses_no_pending_passive_notification() {
        let registry = std::sync::Arc::new(test_registry());
        let owner_pid = test_pid(&registry, 1);
        assert!(registry.notify_passive(owner_pid.clone(), dummy_socket_ref(), SocketKind::Tcp));
        assert!(registry.notify_passive(owner_pid, dummy_socket_ref(), SocketKind::Tcp));
        let queued_before = registry.pending_passive_count.load(Ordering::Relaxed);
        assert_eq!(queued_before, 2);

        let owner = std::sync::Arc::clone(&registry);
        assert!(
            std::thread::spawn(move || {
                owner.drain_where(|_| panic!("predicate panics mid-drain"));
            })
            .join()
            .is_err()
        );

        assert_eq!(
            registry.pending_passive_count.load(Ordering::Relaxed),
            queued_before
        );
        assert_eq!(registry.drain_where(|_| true).len(), queued_before);
    }

    mod selected_sctp_builder_tests {
        use core::convert::Infallible;
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

        use dreamvm_error::{DeferredMessageBuildDisposition, PreparedDeferredMessageBuild};
        use dreamvm_gc::{ProcessHeap, Rootset};
        use dreamvm_term::{
            ExecutionWord, RegionSetListItem, RegionSetListVisit, RegionSetTermRef,
            SchedulerTermLease, TermBuildRootMap, TermDomainOwner, VmIdentityRuntimeOwner,
            atom_registry,
        };

        use super::*;

        #[derive(Clone, Debug, Eq, PartialEq)]
        enum TestTerm {
            Atom(String),
            Int(i64),
            Nil,
            Binary(Vec<u8>),
            Resource,
            Tuple(Vec<Self>),
            List(Vec<Self>),
        }

        fn snapshot(term: RegionSetTermRef<'_>) -> TestTerm {
            if term.is_nil() {
                return TestTerm::Nil;
            }
            if let Some(value) = term.as_small() {
                return TestTerm::Int(value);
            }
            if let Some(atom) = term.as_atom().expect("valid selected atom") {
                return TestTerm::Atom(atom.as_str().to_owned());
            }
            if let Some(bytes) = term.as_binary_bytes().expect("valid selected binary") {
                return TestTerm::Binary(bytes);
            }
            if term
                .as_resource_ref()
                .expect("valid selected resource")
                .is_some()
            {
                return TestTerm::Resource;
            }
            if let Some(arity) = term.tuple_arity().expect("valid selected tuple") {
                let mut fields = Vec::with_capacity(arity);
                for index in 0..arity {
                    fields.push(
                        term.with_tuple_element(index, snapshot)
                            .expect("valid tuple child")
                            .expect("tuple has every indexed child"),
                    );
                }
                return TestTerm::Tuple(fields);
            }
            if term
                .with_cons(|_, _| ())
                .expect("valid selected cons")
                .is_some()
            {
                let mut elements = Vec::new();
                let visit = term
                    .visit_list(16_384, |item| {
                        match item {
                            RegionSetListItem::Element(element) => {
                                elements.push(snapshot(element));
                            }
                            RegionSetListItem::ImproperTail(_) => {
                                panic!("SCTP builders emit only proper lists");
                            }
                        }
                        true
                    })
                    .expect("valid selected list");
                assert!(matches!(visit, RegionSetListVisit::Proper { .. }));
                return TestTerm::List(elements);
            }
            panic!("unexpected selected SCTP term family");
        }

        fn atom(name: &str) -> TestTerm {
            TestTerm::Atom(name.to_owned())
        }

        const fn int(value: i64) -> TestTerm {
            TestTerm::Int(value)
        }

        fn tuple(fields: impl IntoIterator<Item = TestTerm>) -> TestTerm {
            TestTerm::Tuple(fields.into_iter().collect())
        }

        fn list(fields: impl IntoIterator<Item = TestTerm>) -> TestTerm {
            let fields: Vec<_> = fields.into_iter().collect();
            if fields.is_empty() {
                TestTerm::Nil
            } else {
                TestTerm::List(fields)
            }
        }

        fn ip(address: IpAddr) -> TestTerm {
            match address {
                IpAddr::V4(address) => {
                    tuple(address.octets().into_iter().map(|byte| int(byte.into())))
                }
                IpAddr::V6(address) => tuple(
                    address
                        .segments()
                        .into_iter()
                        .map(|segment| int(segment.into())),
                ),
            }
        }

        fn expected_info(info: &SctpSndRcvInfo) -> TestTerm {
            tuple([
                atom("sctp_sndrcvinfo"),
                int(info.stream.into()),
                int(info.ssn.into()),
                list(info.flags.iter().map(|flag| atom(flag.name()))),
                int(info.ppid.into()),
                int(info.context.into()),
                int(info.timetolive.into()),
                int(info.tsn.into()),
                int(info.cumtsn.into()),
                int(info.assoc_id.into()),
            ])
        }

        fn expected_message(
            from: SocketAddr,
            error: bool,
            ancillary: Vec<TestTerm>,
            payload: TestTerm,
        ) -> TestTerm {
            tuple([
                atom(if error { "sctp_error" } else { "sctp" }),
                TestTerm::Resource,
                ip(from.ip()),
                int(from.port().into()),
                tuple([list(ancillary), payload]),
            ])
        }

        fn info(seed: u16, flags: Vec<SctpMsgFlag>) -> SctpSndRcvInfo {
            SctpSndRcvInfo {
                stream: seed,
                ssn: seed + 1,
                flags,
                ppid: u32::from(seed) + 2,
                context: u32::from(seed) + 3,
                timetolive: u32::from(seed) + 4,
                tsn: u32::from(seed) + 5,
                cumtsn: u32::from(seed) + 6,
                assoc_id: i32::from(seed) + 7,
            }
        }

        fn delivery(
            from: SocketAddr,
            ancillary: Vec<SctpSndRcvInfo>,
            payload: SctpPayload,
            emit_passive: bool,
        ) -> PendingDelivery {
            PendingDelivery {
                owner: standalone_pid(900),
                socket: dummy_socket_ref().into(),
                kind: SocketKind::Sctp,
                message: SocketMessage::Sctp {
                    from,
                    ancillary,
                    payload,
                },
                emit_passive,
            }
        }

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        enum TestDisposition {
            Yielded,
            Complete(usize),
        }

        struct BuiltStep {
            word: ExecutionWord,
            reductions: u32,
            disposition: TestDisposition,
        }

        struct TestDomain {
            _runtime: VmIdentityRuntimeOwner,
            _owner: TermDomainOwner,
            lease: SchedulerTermLease,
            heap: ProcessHeap,
        }

        impl TestDomain {
            fn new() -> Self {
                let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
                let (owner, lease) = runtime.claim_term_domain_owner().expect("term domain");
                let heap = ProcessHeap::new_in_term_domain(&lease).expect("selected process heap");
                Self {
                    _runtime: runtime,
                    _owner: owner,
                    lease,
                    heap,
                }
            }

            fn snapshot(&mut self, word: ExecutionWord) -> TestTerm {
                self.heap.with_term_scope(|mut scope| {
                    scope
                        .with_term_ref(word, snapshot)
                        .expect("owner-valid selected result")
                })
            }

            fn build_step(
                &mut self,
                builder: &mut SelectedDeferredSocketSctpBuilder,
                prepared: PreparedDeferredMessageBuild,
            ) -> BuiltStep {
                let (plan, local_roots, reductions, disposition) = prepared.into_parts();
                assert_eq!(local_roots.as_ref(), [0, 1, 2, 3]);
                assert_eq!(builder.term_root_count(), 4);
                let mut root_count = 0;
                builder.visit_execution_word_roots_mut(&mut |_| root_count += 1);
                assert_eq!(root_count, 4);
                let root_map = TermBuildRootMap::from_complete_inventory_ordinals(4, local_roots)
                    .expect("four exact SCTP roots");
                let commit = self
                    .heap
                    .with_term_scope(|mut scope| {
                        scope
                            .prepare_term_build(
                                &self.lease,
                                plan,
                                root_map,
                                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                                |admission| {
                                    let mut roots = Rootset::with_capacity(4);
                                    let mut rejection = None;
                                    builder.visit_execution_word_roots_mut(&mut |root| {
                                        if rejection.is_none() {
                                            match admission.admit(*root) {
                                                Ok(_) => roots.push(root),
                                                Err(err) => rejection = Some(err),
                                            }
                                        }
                                    });
                                    if let Some(err) = rejection {
                                        return Err(err);
                                    }
                                    Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
                                },
                            )
                            .expect("SCTP plan prepares against its four roots")
                            .build()
                    })
                    .expect("SCTP plan builds under the process owner");
                let mut word = self.heap.with_term_scope(|scope| scope.nil());
                commit.into_parts().0.publish_into(&mut word);
                BuiltStep {
                    word,
                    reductions,
                    disposition: match disposition {
                        DeferredMessageBuildDisposition::Yielded => TestDisposition::Yielded,
                        DeferredMessageBuildDisposition::Complete { message_count } => {
                            TestDisposition::Complete(message_count)
                        }
                        DeferredMessageBuildDisposition::CompleteSignal { .. } => {
                            unreachable!("a socket builder publishes data messages, not signals")
                        }
                    },
                }
            }

            fn commit_yield(&mut self, builder: &mut SelectedDeferredSocketSctpBuilder) -> u32 {
                let prepared = builder.prepare_selected().expect("immutable SCTP prepare");
                let step = self.build_step(builder, prepared);
                assert_eq!(step.disposition, TestDisposition::Yielded);
                *builder.selected_partial_root_mut().unwrap() = step.word;
                builder.commit_selected_yield();
                step.reductions
            }

            fn drive(
                &mut self,
                builder: &mut SelectedDeferredSocketSctpBuilder,
            ) -> (Vec<TestTerm>, Vec<(u32, TestDisposition)>) {
                let mut steps = Vec::new();
                for _ in 0..16_384 {
                    let prepared = builder.prepare_selected().expect("immutable SCTP prepare");
                    let step = self.build_step(builder, prepared);
                    steps.push((step.reductions, step.disposition));
                    match step.disposition {
                        TestDisposition::Yielded => {
                            *builder.selected_partial_root_mut().unwrap() = step.word;
                            builder.commit_selected_yield();
                        }
                        TestDisposition::Complete(message_count) => {
                            let TestTerm::Tuple(messages) = self.snapshot(step.word) else {
                                panic!("complete SCTP plan returns its exact message tuple");
                            };
                            assert_eq!(messages.len(), message_count);
                            return (messages, steps);
                        }
                    }
                }
                panic!("SCTP builder exceeded its bounded phase schedule");
            }
        }

        #[test]
        fn selected_sctp_binary_and_long_list_data_preserve_outer_address_shapes() {
            let ipv4 = SocketAddr::new(Ipv4Addr::new(127, 2, 3, 4).into(), 4242);
            let binary = delivery(
                ipv4,
                Vec::new(),
                SctpPayload::Data {
                    data: b"binary-data".to_vec(),
                    list: false,
                },
                false,
            );
            let mut builder = SelectedDeferredSocketSctpBuilder::try_from_delivery(&binary)
                .expect("typed SCTP delivery");
            let (messages, steps) = TestDomain::new().drive(&mut builder);
            assert_eq!(
                messages,
                [expected_message(
                    ipv4,
                    false,
                    Vec::new(),
                    TestTerm::Binary(b"binary-data".to_vec()),
                )]
            );
            assert_eq!(
                steps,
                [
                    (0, TestDisposition::Yielded),
                    (0, TestDisposition::Complete(1)),
                ]
            );

            let ipv6 =
                SocketAddr::new(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 3, 4, 5, 6).into(), 65000);
            let bytes: Vec<u8> = (0..300).map(|index| index as u8).collect();
            let listed = delivery(
                ipv6,
                Vec::new(),
                SctpPayload::Data {
                    data: bytes.clone(),
                    list: true,
                },
                false,
            );
            let mut builder = SelectedDeferredSocketSctpBuilder::try_from_delivery(&listed)
                .expect("typed SCTP delivery");
            let (messages, steps) = TestDomain::new().drive(&mut builder);
            assert_eq!(
                messages,
                [expected_message(
                    ipv6,
                    false,
                    Vec::new(),
                    list(bytes.into_iter().map(|byte| int(byte.into()))),
                )]
            );
            assert_eq!(
                steps,
                [
                    (256, TestDisposition::Yielded),
                    (44, TestDisposition::Yielded),
                    (0, TestDisposition::Complete(1)),
                ]
            );
        }

        #[test]
        fn selected_sctp_ancillary_records_preserve_record_and_flag_order() {
            let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 9000);
            let first = info(10, vec![SctpMsgFlag::Unordered, SctpMsgFlag::Abort]);
            let second = info(30, vec![SctpMsgFlag::Eof, SctpMsgFlag::AddrOver]);
            let pending = delivery(
                from,
                vec![first.clone(), second.clone()],
                SctpPayload::Data {
                    data: Vec::new(),
                    list: false,
                },
                false,
            );
            let mut builder = SelectedDeferredSocketSctpBuilder::try_from_delivery(&pending)
                .expect("typed SCTP delivery");
            let (messages, _) = TestDomain::new().drive(&mut builder);
            let expected_first = expected_info(&first);
            let expected_second = expected_info(&second);
            assert!(matches!(&expected_first, TestTerm::Tuple(fields) if fields.len() == 10));
            assert!(matches!(&expected_second, TestTerm::Tuple(fields) if fields.len() == 10));
            assert_eq!(
                messages,
                [expected_message(
                    from,
                    false,
                    vec![expected_first, expected_second],
                    TestTerm::Binary(Vec::new()),
                )]
            );
        }

        #[test]
        fn selected_sctp_builds_every_event_and_only_error_events_use_error_tag() {
            let from = SocketAddr::new(Ipv4Addr::new(10, 20, 30, 40).into(), 7777);
            let changed =
                SocketAddr::new(Ipv6Addr::new(0x2001, 0xdb8, 7, 6, 5, 4, 3, 2).into(), 8888);
            let send_info = info(50, vec![SctpMsgFlag::AddrOver, SctpMsgFlag::Eof]);
            let cases = vec![
                (
                    SctpEvent::AssocChange {
                        state: SctpAssocState::Restart,
                        error: 11,
                        outbound_streams: 12,
                        inbound_streams: 13,
                        assoc_id: -14,
                    },
                    false,
                    tuple([
                        atom("sctp_assoc_change"),
                        atom("restart"),
                        int(11),
                        int(12),
                        int(13),
                        int(-14),
                    ]),
                ),
                (
                    SctpEvent::PaddrChange {
                        addr: Some(changed),
                        state: SctpAddrState::Confirmed,
                        error: -15,
                        assoc_id: 16,
                    },
                    false,
                    tuple([
                        atom("sctp_paddr_change"),
                        tuple([ip(changed.ip()), int(changed.port().into())]),
                        atom("addr_confirmed"),
                        int(-15),
                        int(16),
                    ]),
                ),
                (
                    SctpEvent::PaddrChange {
                        addr: None,
                        state: SctpAddrState::Removed,
                        error: 17,
                        assoc_id: 18,
                    },
                    false,
                    tuple([
                        atom("sctp_paddr_change"),
                        TestTerm::Nil,
                        atom("addr_removed"),
                        int(17),
                        int(18),
                    ]),
                ),
                (
                    SctpEvent::SendFailed {
                        data_sent: false,
                        error: 19,
                        info: send_info.clone(),
                        assoc_id: -20,
                        data: b"undelivered".to_vec(),
                    },
                    true,
                    tuple([
                        atom("sctp_send_failed"),
                        atom("false"),
                        int(19),
                        expected_info(&send_info),
                        int(-20),
                        TestTerm::Binary(b"undelivered".to_vec()),
                    ]),
                ),
                (
                    SctpEvent::RemoteError {
                        error: 21,
                        assoc_id: 22,
                        causes: vec![0, 23, 24],
                    },
                    true,
                    tuple([
                        atom("sctp_remote_error"),
                        int(21),
                        int(22),
                        list([int(0), int(23), int(24)]),
                    ]),
                ),
                (
                    SctpEvent::ShutdownEvent { assoc_id: 25 },
                    false,
                    tuple([atom("sctp_shutdown_event"), int(25)]),
                ),
                (
                    SctpEvent::AdaptationEvent {
                        adaptation_ind: 26,
                        assoc_id: -27,
                    },
                    false,
                    tuple([atom("sctp_adaptation_event"), int(26), int(-27)]),
                ),
                (
                    SctpEvent::PdapiEvent { assoc_id: 28 },
                    true,
                    tuple([
                        atom("sctp_pdapi_event"),
                        atom("partial_delivery_aborted"),
                        int(28),
                    ]),
                ),
            ];

            for (event, error, expected) in cases {
                let pending = delivery(from, Vec::new(), SctpPayload::Event(event), false);
                let mut builder = SelectedDeferredSocketSctpBuilder::try_from_delivery(&pending)
                    .expect("typed SCTP event");
                let (messages, _) = TestDomain::new().drive(&mut builder);
                assert_eq!(
                    messages,
                    [expected_message(from, error, Vec::new(), expected)]
                );
            }
        }

        #[test]
        fn selected_sctp_prepare_is_repeatable_and_phase_roots_advance_exactly() {
            let from = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 9999);
            let bytes: Vec<u8> = (0..300).map(|index| index as u8).collect();
            let pending = delivery(
                from,
                Vec::new(),
                SctpPayload::Data {
                    data: bytes,
                    list: true,
                },
                false,
            );
            let mut builder = SelectedDeferredSocketSctpBuilder::try_from_delivery(&pending)
                .expect("typed SCTP list");
            assert_eq!(builder.term_root_count(), 4);
            let mut root_count = 0;
            builder.visit_execution_word_roots_mut(&mut |_| root_count += 1);
            assert_eq!(root_count, 4);
            let first = builder.prepare_selected().expect("first immutable prepare");
            let second = builder
                .prepare_selected()
                .expect("second immutable prepare");
            let mut domain = TestDomain::new();
            let first = domain.build_step(&mut builder, first);
            let first_view = domain.snapshot(first.word);
            let second = domain.build_step(&mut builder, second);
            let second_view = domain.snapshot(second.word);
            assert_eq!(first.reductions, 256);
            assert_eq!(first.disposition, TestDisposition::Yielded);
            assert_eq!(second.reductions, 256);
            assert_eq!(second.disposition, TestDisposition::Yielded);
            assert_eq!(first_view, second_view);
            assert_eq!(builder.next_payload_or_cause, 300);
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::PayloadOrCauses
            ));

            let event_info = info(70, vec![SctpMsgFlag::Unordered; 257]);
            let ancillary_info = info(80, vec![SctpMsgFlag::Abort; 257]);
            let pending = delivery(
                from,
                vec![ancillary_info],
                SctpPayload::Event(SctpEvent::SendFailed {
                    data_sent: true,
                    error: 81,
                    info: event_info,
                    assoc_id: 82,
                    data: b"x".to_vec(),
                }),
                true,
            );
            let mut builder = SelectedDeferredSocketSctpBuilder::try_from_delivery(&pending)
                .expect("typed SCTP send failure");
            let mut domain = TestDomain::new();
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::EventInfoFlags
            ));
            assert_eq!(domain.commit_yield(&mut builder), 256);
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::EventInfoFlags
            ));
            assert_eq!(domain.commit_yield(&mut builder), 1);
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::PayloadOrCauses
            ));
            assert_eq!(domain.commit_yield(&mut builder), 0);
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::CurrentAncillaryFlags
            ));
            assert_eq!(domain.commit_yield(&mut builder), 256);
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::CurrentAncillaryFlags
            ));
            assert_eq!(domain.commit_yield(&mut builder), 1);
            assert!(matches!(
                builder.phase,
                SelectedSocketSctpBuildPhase::AncillaryList
            ));
            let (messages, steps) = domain.drive(&mut builder);
            assert_eq!(steps, [(1, TestDisposition::Complete(2))]);
            assert_eq!(messages.len(), 2);
            assert!(matches!(
                &messages[0],
                TestTerm::Tuple(fields)
                    if matches!(&fields[0], TestTerm::Atom(tag) if tag == "sctp_error")
            ));
            assert_eq!(
                messages[1],
                tuple([atom("sctp_passive"), TestTerm::Resource])
            );
        }
    }

    #[test]
    fn targeted_home_wakers_wake_only_owner_home_and_follow_owner_transfer() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let domain = VmIdentityDomain::new();
        let reg = Arc::new(SocketDeliveryRegistry::new(domain.clone()));
        let wakes: [Arc<AtomicUsize>; 4] = std::array::from_fn(|_| Arc::new(AtomicUsize::new(0)));
        for (home, counter) in wakes.iter().enumerate() {
            let counter = Arc::clone(counter);
            reg.register_home_waker(
                home,
                Arc::new(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                }),
            );
        }
        let resolver_domain = domain.clone();
        reg.install_home_resolver(std::sync::Arc::new(move |pid| {
            let (id, _) = pid.local_parts(&resolver_domain)?;
            if id == 99 {
                None
            } else {
                Some((id as usize) % 4)
            }
        }));

        let owner_1 = domain.mint_pid(1, 0).unwrap(); // home 1
        let owner_3 = domain.mint_pid(3, 0).unwrap(); // home 3
        let moving = domain.mint_pid(99, 0).unwrap(); // unresolved -> broadcast
        let port = domain.mint_port(5).unwrap();

        let id = reg
            .register(
                owner_1.clone(),
                SocketIdentity::Port(port.clone()),
                SocketKind::Tcp,
            )
            .unwrap();
        let reg_waker = reg.waker_for_registration(id);
        reg_waker.wake();
        assert_eq!(
            wakes
                .iter()
                .map(|c| c.load(Ordering::SeqCst))
                .collect::<Vec<_>>(),
            vec![0, 1, 0, 0]
        );

        // Owner transfer updates existing registration waker without re-spawning reader.
        assert!(reg.set_owner(id, owner_3.clone()));
        reg_waker.wake();
        assert_eq!(
            wakes
                .iter()
                .map(|c| c.load(Ordering::SeqCst))
                .collect::<Vec<_>>(),
            vec![0, 1, 0, 1]
        );

        // Passive notice wakes only target owner's home.
        assert!(reg.notify_passive(
            owner_1.clone(),
            SocketIdentity::Port(port.clone()),
            SocketKind::Tcp
        ));
        assert_eq!(
            wakes
                .iter()
                .map(|c| c.load(Ordering::SeqCst))
                .collect::<Vec<_>>(),
            vec![0, 2, 0, 1]
        );

        // DriverFailure targets its explicit Port Home even if owner differs.
        let driver_notice =
            SocketDeliveryRegistry::prepare_driver_failure_notice(&reg, owner_1, port, 2).unwrap();
        driver_notice.commit_driver_failure(None, false, false);
        assert_eq!(
            wakes
                .iter()
                .map(|c| c.load(Ordering::SeqCst))
                .collect::<Vec<_>>(),
            vec![0, 2, 1, 1]
        );

        // Unresolved / moving PID falls back to conservative broadcast across all homes.
        reg.waker_for_pid(moving).wake();
        assert_eq!(
            wakes
                .iter()
                .map(|c| c.load(Ordering::SeqCst))
                .collect::<Vec<_>>(),
            vec![1, 3, 2, 2]
        );

        // Scoped waker fires while held and unregisters on drop.
        let boot_wakes = Arc::new(AtomicUsize::new(0));
        {
            let boot_counter = Arc::clone(&boot_wakes);
            let _guard = reg.register_scoped_waker(Arc::new(move || {
                boot_counter.fetch_add(1, Ordering::SeqCst);
            }));
            reg_waker.wake();
            assert_eq!(boot_wakes.load(Ordering::SeqCst), 1);
        }
        reg_waker.wake();
        assert_eq!(boot_wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn active_owner_transfers_and_cross_scheduler_arm_wake_only_target_home() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;

        let domain = VmIdentityDomain::new();
        let reg = Arc::new(SocketDeliveryRegistry::new(domain.clone()));
        let wakes: [Arc<AtomicUsize>; 4] = std::array::from_fn(|_| Arc::new(AtomicUsize::new(0)));
        for (home, counter) in wakes.iter().enumerate() {
            let counter = Arc::clone(counter);
            reg.register_home_waker(
                home,
                Arc::new(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                }),
            );
        }
        let resolver_domain = domain.clone();
        reg.install_home_resolver(std::sync::Arc::new(move |pid| {
            let (id, _) = pid.local_parts(&resolver_domain)?;
            Some((id as usize) % 4)
        }));
        let snapshot_and_reset =
            || -> [usize; 4] { std::array::from_fn(|i| wakes[i].swap(0, Ordering::SeqCst)) };

        let owner_0 = domain.mint_pid(4, 0).unwrap(); // home 0
        let owner_3 = domain.mint_pid(3, 0).unwrap(); // home 3
        let port = domain.mint_port(7).unwrap();

        let id = reg
            .register(
                owner_0.clone(),
                SocketIdentity::Port(port.clone()),
                SocketKind::Tcp,
            )
            .unwrap();
        let (tx, rx) = mpsc::channel();
        assert!(reg.arm(id, ActiveMode::Once, owner_0.clone(), Some(rx)));
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 0]);

        // 1. Reader pushes a packet right before `pause_owner_transfer` -> `commit_with_owner`.
        // Committing the active transfer to `owner_3` wakes ONLY Home 3 (`home_3_wakes == 1`,
        // `home_0_wakes == 0`), and Home 3 drains the stranded message.
        tx.send(SocketMessage::Data(b"before-pause".to_vec()))
            .unwrap();
        let pause = SocketDeliveryRegistry::pause_owner_transfer(
            &reg,
            id,
            SocketIdentity::Port(port.clone()),
            &owner_0,
        )
        .unwrap();
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 0]);
        pause
            .commit_with_owner(owner_3.clone(), |pid| pid == &owner_3)
            .unwrap();
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 1]);
        assert!(reg.drain_where(|pid| pid == &owner_0).is_empty());
        let delivered = reg.drain_where(|pid| pid == &owner_3);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].owner, owner_3);

        // 2. Steady-state in-slot `{active, once}` re-arm by `owner_3` itself (`rx == None`,
        // `owning_pid_attribution() == Some(owner_3)`) triggers ZERO extra wakes, whereas a
        // cross-scheduler / off-slot `arm` (`owning_pid_attribution() != Some(owner_3)`) wakes
        // ONLY Home 3 so buffered data/EOF in `s.rx` cannot strand.
        crate::async_bif::set_current_pid(owner_3.clone());
        assert!(reg.arm(id, ActiveMode::Once, owner_3.clone(), None));
        crate::async_bif::clear_current_pid();
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 0]);

        // Revert to passive via delivering one message, buffer data while passive, then
        // re-arm cross-scheduler.
        tx.send(SocketMessage::Data(b"consume-once".to_vec()))
            .unwrap();
        assert_eq!(reg.drain_where(|pid| pid == &owner_3).len(), 1);
        tx.send(SocketMessage::Data(b"buffered-while-passive".to_vec()))
            .unwrap();
        crate::async_bif::set_current_pid(owner_0.clone());
        assert!(reg.arm(id, ActiveMode::Once, owner_3.clone(), None));
        crate::async_bif::clear_current_pid();
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 1]);
        assert_eq!(reg.drain_where(|pid| pid == &owner_3).len(), 1);

        // 3. `set_owner` on an active registration wakes ONLY the new owner's home.
        crate::async_bif::set_current_pid(owner_0.clone());
        assert!(reg.arm(id, ActiveMode::True, owner_0.clone(), None));
        crate::async_bif::clear_current_pid();
        let _ = snapshot_and_reset();
        tx.send(SocketMessage::Data(b"race-set-owner".to_vec()))
            .unwrap();
        assert!(reg.set_owner(id, owner_3.clone()));
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 1]);
        assert_eq!(reg.drain_where(|pid| pid == &owner_3).len(), 1);

        // 4. `connect_owner_with_provider` on an active canonical Port registration wakes
        // ONLY the new owner's home, and terminal `Closed` suppresses redundant post-close wakes.
        assert!(reg.set_owner(id, owner_0.clone()));
        assert_eq!(snapshot_and_reset(), [1, 0, 0, 0]);
        tx.send(SocketMessage::Closed).unwrap();
        assert!(reg.connect_owner_with_provider(id, &port, owner_3.clone(), || true));
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 1]);
        assert_eq!(reg.drain_where(|pid| pid == &owner_3).len(), 1);
        assert!(reg.set_owner(id, owner_0));
        assert_eq!(snapshot_and_reset(), [0, 0, 0, 0]);
    }
}
