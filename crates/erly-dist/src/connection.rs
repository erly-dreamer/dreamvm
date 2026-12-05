//! Post-handshake connection state machine.
//!
//! [`Connection`] parses the 4-byte-prefixed distribution message stream
//! once the handshake is complete. Construct via
//! [`crate::Handshake::into_connection`].

use std::collections::HashMap;
use std::sync::Arc;

use erly_etf::{Term, decode_term, decode_term_resolving_cache_refs, describe_term, encode_term};
use erly_symbols::{Atom, Pid, Ref};

use crate::atom_cache::{
    AtomCache, AtomCacheStats, decode_dist_header_into, encode_outbound_message_into,
};
use crate::message::{
    AltactTarget, MonitorTarget, SpawnOptList, SpawnOption, SpawnReplyFlags, SpawnResult,
};
use crate::prepared::PreparedFrameOwner;
use crate::{DFlag, DFlags, DistError, DistMessage, IdentityKind, TrafficObserver};
use crate::{
    PreparedDistFrame, PreparedDistSend, PreparedDistSendFailure, PreparedDistSpawnRequest,
    PreparedDistSpawnRequestFailure,
};

// ETF version magic byte.
const ETF_VERSION: u8 = 131;

/// Maximum inbound frame body length we will buffer.
///
/// 64 MiB matches a reasonable upper bound for distribution messages in
/// practice.  OTP does not document a hard cap; this is a correctness bound
/// that prevents runaway allocation before a byte is read from the socket.
/// We surface `DistError::FrameLengthExceedsCap` rather than crashing or
/// silently allocating.
pub const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

// Distribution-header tag bytes.
const TAG_DIST_HEADER: u8 = b'D'; // 68
const TAG_PASSTHROUGH: u8 = b'p'; // 112
const TAG_FRAG_HEADER: u8 = b'E'; // 69
const TAG_FRAG_CONT: u8 = b'F'; // 70

/// Bytes of a bare-tag fragment frame before its payload:
/// tag(1) + seq_id(8) + frag_id(8).
const FRAG_TAG_EXTENT: usize = 1 + 8 + 8;

/// Bytes of a version-prefixed (canonical OTP) fragment frame before its
/// payload: VERSION_MAGIC(1) + tag(1) + seq_id(8) + frag_id(8)
/// (`dist.h:211 ERTS_DIST_FRAGMENT_HEADER_SIZE`).
const FRAG_TAG_EXTENT_WITH_VERSION: usize = 1 + FRAG_TAG_EXTENT;

/// Maximum payload bytes per distribution fragment, matching
/// `ERTS_DIST_FRAGMENT_SIZE` in `erts/emulator/beam/dist.h`.
///
/// OTP uses 64 KiB in production builds. Messages whose encoded body
/// exceeds this threshold are split into fragment frames when
/// `DFLAG_FRAGMENTS` was negotiated during the handshake.
pub const FRAGMENT_SIZE: usize = 64 * 1024;

/// Maximum number of concurrent in-progress fragment reassembly sequences.
///
/// A hostile or buggy peer can announce many `DIST_FRAG_HEADER` sequences
/// without ever completing them, and each open sequence retains its own
/// body and atom-translation table. The count of open sequences is capped
/// at admission alongside the aggregate byte budget. Exceeding the cap is
/// a fatal framing error, matching how OTP treats fragment-sequence
/// misuse (`data_error` -> `erts_kill_dist_connection`).
///
/// The cap is generous because valid traffic needs the headroom: OTP's
/// receiver keeps no count cap (`dist.c` inserts every announced sequence
/// into its sequence tree) and each sending process can yield between
/// fragments, so sequences from concurrent senders interleave freely on
/// one connection. 1024 matches the bound the DREAM peer streaming
/// decoder applies to the same wire shape.
const MAX_OPEN_FRAGMENT_SEQS: usize = 1024;

/// Maximum aggregate bytes retained across all in-progress fragment
/// reassembly buffers of one connection.
///
/// This bounds the codec's total reassembly custody independent of how the
/// bytes are split across sequences, and therefore also bounds the size of
/// a single reassembled message. Like [`MAX_FRAME_LEN`], this is a
/// correctness bound: a peer's fragmented message must fit under it in
/// total. Exceeding the budget at header admission or during continuation
/// append is a fatal [`DistError::FrameLengthExceedsCap`].
const MAX_FRAGMENT_SEQ_TOTAL_BYTES: usize = MAX_FRAME_LEN;

/// In-progress fragment reassembly buffer.
///
/// Created when a `DIST_FRAG_HEADER` (`'E'`) arrives; grown by each
/// `DIST_FRAG_CONT` (`'F'`); completed when the final fragment
/// (`frag_id == 1`) is received.
///
/// The `body` accumulates control and payload bytes across all fragments.
/// The first (FRAG_HEADER) frame's atom-cache header is parsed immediately
/// so its cache updates are visible to later independent frames; `body`
/// starts at the control term that follows that header. Each FRAG_CONT
/// appends continuation payload bytes.
///
/// `expected_frag_id` tracks the descending fragment counter OTP enforces:
/// the FRAG_HEADER carries `frag_id == N` (the total fragment count); each
/// subsequent FRAG_CONT must carry exactly the next value down (`N-1`, then
/// `N-2`, ... ending at `1`). A continuation whose `frag_id` does not match
/// the expected counter -- out of order or a duplicate -- is a fatal data
/// error, matching OTP's `dist.c` `seq->cnt != ede.data->frag_id` check
/// (`erts/emulator/beam/dist.c:2155-2157`, which routes to `data_error` ->
/// `erts_kill_dist_connection`).
#[derive(Debug)]
struct FragmentBuffer {
    /// Accumulated control and payload bytes.
    body: Vec<u8>,
    /// Per-message atom translation table parsed from the FRAG_HEADER.
    attab: Vec<Atom>,
    /// The `frag_id` the next FRAG_CONT for this sequence must carry.
    ///
    /// Set to `N - 1` when the FRAG_HEADER (`frag_id == N`) is buffered, then
    /// decremented after each accepted continuation, mirroring OTP's
    /// `seq->cnt`.
    expected_frag_id: u64,
}

/// What a single inbound fragment frame resolves to once order has been
/// checked against the per-sequence [`FragmentBuffer`].
///
/// Keeps the borrow-checker happy: order validation needs a mutable borrow of
/// `fragment_bufs`, while completing a sequence needs `decode_reassembled`
/// (another `&mut self`). Resolving the action first, then acting on it,
/// separates the two borrows.
enum FragOutcome {
    /// The fragment was accepted and buffered; the sequence is not yet
    /// complete, so no event is emitted.
    Buffered,
    /// This was the final fragment: decode the reassembled body.
    Decode { body: Vec<u8>, attab: Vec<Atom> },
    /// A fatal ordering violation -- surface a `BadFrame` and fail the
    /// connection, matching OTP's `data_error` path.
    Fatal(DistError),
}

/// One inbound fragment frame as resolved by the frame classifier.
///
/// `payload` carries the classifier's validated body extent: the bytes
/// after the tag and the `seq_id`/`frag_id` fields, which start at a
/// different offset for the bare-tag shape (tag(1) + 8 + 8) than for the
/// canonical version-prefixed shape (VERSION_MAGIC(1) + tag(1) + 8 + 8).
/// Reassembly consumes this extent instead of re-deriving it, so the two
/// accepted wire shapes cannot drift apart.
struct FragmentFrameParts<'a> {
    seq_id: u64,
    frag_id: u64,
    is_header: bool,
    /// Atom-cache header + terms for a header frame; raw continuation
    /// payload for a continuation frame.
    payload: &'a [u8],
}

/// What the frame classifier resolved one frame body to.
///
/// `'a` borrows from the input frame bytes; `'c` borrows from the atom
/// cache's per-message translation table.
enum ParsedFrame<'a, 'c> {
    /// A `DIST_FRAG_HEADER` / `DIST_FRAG_CONT` frame. Reassembled when
    /// `DFLAG_FRAGMENTS` is negotiated; surfaced as an informational
    /// [`DistEvent::FragmentFrame`] otherwise.
    Fragment(FragmentFrameParts<'a>),
    /// A control/payload frame body ready for term decoding.
    Control {
        /// Bytes holding the control tuple (and optional payload term),
        /// after any ETF version byte.
        after_version: &'a [u8],
        /// Per-message atom translation table (empty on the `'p'` path).
        attab: &'c [Atom],
        /// Whether the payload term is preceded by an ETF version byte.
        has_version_prefix: bool,
    },
}

/// Why an established distribution connection went down.
///
/// Mirrors OTP's `net_kernel` `nodedown_reason` vocabulary (the post-handshake
/// subset a dist link can actually produce), so a caller familiar with
/// `net_kernel:monitor_nodes/2`'s `nodedown_reason` recognises these directly.
/// Carried by [`DistEvent::Closed`]. Handshake-phase closure has its own,
/// transport-shaped [`CloseReason`](crate::CloseReason) -- this type is for an
/// already-established link going down.
#[derive(Debug, Clone)]
pub enum NodeDownReason {
    /// The connection was closed: the peer sent EOF, the transport failed
    /// (reset / broken pipe), or a post-handshake frame failed to decode and
    /// the socket had to be torn down. OTP folds all of these into one reason;
    /// this variant carries that coarse cause only, never the underlying
    /// typed error (adapter-specific delivery: see [`DistEvent::Closed`]).
    /// OTP `nodedown_reason`: `connection_closed`.
    ConnectionClosed,
    /// No inbound traffic -- not even a keepalive tick -- arrived within
    /// `net_ticktime`; the peer is presumed dead.
    /// OTP `nodedown_reason`: `net_tick_timeout`.
    NetTickTimeout,
    /// Sending a keepalive tick to the peer failed (the transport write
    /// errored). OTP `nodedown_reason`: `{send_net_tick_failed, Error}` (a
    /// 2-tuple in OTP; this variant carries the typed cause matching the OTP
    /// wire shape).
    ///
    /// The typed cause rides on the variant payload at event-emission time,
    /// so a caller does not need a second `poll` to learn why the channel
    /// went down. `Arc` permits `Clone` on the enum.
    SendNetTickFailed {
        /// The typed transport error that prevented the tick from being sent.
        source: std::sync::Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
}

impl NodeDownReason {
    /// Construct a `SendNetTickFailed` reason for tests and mock adapters
    /// where no real transport error is available.
    ///
    /// Production code should always supply the real typed source from the
    /// transport write failure. Enable the `test-helpers` feature of
    /// downstream integration tests (or just use `cfg(test)` within the same crate) to
    /// access this constructor in downstream test code.
    #[cfg(any(test, feature = "test-helpers"))]
    pub fn send_net_tick_failed_for_test(msg: impl Into<String>) -> Self {
        use std::fmt;

        #[derive(Debug)]
        struct StaticMsg(String);
        impl fmt::Display for StaticMsg {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl std::error::Error for StaticMsg {}

        Self::SendNetTickFailed {
            source: std::sync::Arc::new(StaticMsg(msg.into())),
        }
    }
}

impl PartialEq for NodeDownReason {
    /// Variant-level equality: two `NodeDownReason` values are equal iff they
    /// are the same variant. The `SendNetTickFailed` source is excluded from
    /// comparison because `Arc<dyn Error>` does not implement `PartialEq`.
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::ConnectionClosed, Self::ConnectionClosed)
                | (Self::NetTickTimeout, Self::NetTickTimeout)
                | (
                    Self::SendNetTickFailed { .. },
                    Self::SendNetTickFailed { .. }
                )
        )
    }
}

impl Eq for NodeDownReason {}

impl std::hash::Hash for NodeDownReason {
    /// Variant-level hash, consistent with the variant-level `PartialEq`.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
    }
}

/// Events emitted by [`Connection::feed_bytes`].
#[derive(Debug)]
pub enum DistEvent {
    /// A successfully-parsed distribution control message.
    ///
    /// [`DistMessage`] is boxed so that the cheap variants (`Tick`,
    /// `BadFrame`, `Closed`) remain stack-small.
    /// The `SpawnRequest` variant alone is ~400 bytes, which triggered
    /// `clippy::large_enum_variant` without boxing.
    Message(Box<DistMessage>),

    /// A keepalive tick frame (4 bytes of zero).
    ///
    /// The adapter resets its inbound-tick deadline; the state machine
    /// itself owns no clock. Reference: `dist_util.erl` tick convention.
    Tick,

    /// A frame that could not be decoded.
    ///
    /// The state machine transitions to a failed state; the adapter must
    /// close the socket.
    BadFrame {
        /// The typed decode error.
        source: DistError,
    },

    /// The dist channel has closed.
    ///
    /// Emitted at most once per connection lifetime, at the moment
    /// closure is detected (peer EOF, dead-peer timeout, decode failure
    /// requiring socket shutdown). After this event, the adapter
    /// returns errors on further `send`/`poll` calls; callers should
    /// stop using the connection.
    ///
    /// The companion `Rpc` state machine handles this event by calling
    /// `Rpc::on_disconnect()` internally, so generic `drive_pending`-
    /// style loops that feed every `DistEvent` to `Rpc::on_event` and
    /// then check `Rpc::poll(pending_id)` will see `Status::Unknown` for
    /// any in-flight call -- the natural signal for "peer went down."
    /// Callers that drive the wire directly without `Rpc` can match on
    /// this variant themselves.
    ///
    /// `reason` carries the OTP-`nodedown_reason`-faithful coarse cause at
    /// event-emission time, so a caller no longer needs a second `poll` to
    /// learn *why* the channel went down. The reason here mirrors the coarse
    /// vocabulary OTP itself reports via `net_kernel:monitor_nodes`. The
    /// event itself never carries the typed transport error (`io::Error` /
    /// [`DistError`]); how that error is delivered depends on the adapter:
    /// the blocking driver emits this event and then reports a generic
    /// closed error on later polls, while the Tokio TCP and TLS adapters
    /// return the read error from the poll that detected the closure.
    Closed {
        /// Why the channel went down. See [`NodeDownReason`].
        reason: NodeDownReason,
    },

    /// A distribution fragmentation frame (`'E'` DIST_FRAG_HEADER or `'F'`
    /// DIST_FRAG_CONT) arrived without `DFLAG_FRAGMENTS` having been negotiated.
    ///
    /// OTP only sends fragmented messages when `DFLAG_FRAGMENTS` was negotiated
    /// during the handshake (`erts/emulator/beam/dist.h:DFLAG_FRAGMENTS = 0x800000`).
    /// When the flag *is* negotiated -- the default since erly v0.1 -- the
    /// reassembler at `feed_bytes` consumes these frames internally and the
    /// reconstructed message surfaces as [`DistEvent::Message`] instead; this
    /// variant never fires on the negotiated path. It exists as a safety valve:
    /// if a non-standard peer sends a fragment frame anyway (e.g. after a
    /// caller cleared `DFLAG_FRAGMENTS`), we skip it gracefully rather than
    /// failing the connection with a protocol error.
    ///
    /// OTP wire format reference:
    /// - `DIST_FRAG_HEADER` (`'E'`, 69): `VERSION_MAGIC + 'E' + seq_id(8) + frag_id(8) + atom_cache_header + terms`
    /// - `DIST_FRAG_CONT` (`'F'`, 70): `VERSION_MAGIC + 'F' + seq_id(8) + frag_id(8) + terms`
    ///
    /// `seq_id` identifies the message being fragmented; `frag_id` counts down
    /// from N (total fragment count) to 1 (last fragment). Reassembly: buffer
    /// per-`seq_id`; reassemble the atom-cache header from the `FRAG_HEADER`
    /// and concatenate payload bytes in descending `frag_id` order; decode when
    /// `frag_id == 1` (last fragment).
    ///
    /// `erts/emulator/beam/external.h`: `DIST_FRAG_HEADER = 'E'`, `DIST_FRAG_CONT = 'F'`.
    /// `erts/emulator/beam/dist.h`: `ERTS_DIST_FRAGMENT_SIZE = 64 * 1024` (production).
    /// `erts/emulator/beam/external.c`: `erts_encode_ext_dist_header_fragment` builds the `'F'` frame.
    FragmentFrame {
        /// The sequence identifier for this fragmented message.
        seq_id: u64,
        /// The fragment counter (N..=1, counting down; 1 = last fragment).
        frag_id: u64,
        /// `true` for `DIST_FRAG_HEADER` (`'E'`), `false` for `DIST_FRAG_CONT` (`'F'`).
        is_header: bool,
    },
}

/// The post-handshake distribution connection state machine.
///
/// Construct via [`crate::Handshake::into_connection`] after the
/// handshake completes. Feed incoming bytes with
/// [`Connection::feed_bytes`]; encode outbound messages with
/// [`Connection::send`]; emit keepalive ticks with
/// [`Connection::send_tick`].
///
/// The 4-byte big-endian length prefix for post-handshake frames (per
/// `erl_dist_protocol.md` message-protocol section) is consumed inside
/// `feed_bytes`.
pub struct Connection {
    /// Exact ownership qualification for prepared outbound frames.
    prepared_frame_owner: Arc<PreparedFrameOwner>,
    /// Partial-frame accumulator. Reused across `feed_bytes` calls to
    /// avoid per-call allocation.
    buffer: Vec<u8>,
    /// The capability flags negotiated during the handshake.
    negotiated_flags: DFlags,
    /// The local node's creation value (for encoding outbound identities).
    local_creation: u32,
    /// The peer node's creation value (for validating inbound identities).
    peer_creation: u32,
    /// Set to `true` when a fatal decode error has been seen. Subsequent
    /// `feed_bytes` calls return immediately.
    failed: bool,
    /// Per-connection bidirectional atom cache.
    /// Populated only when `DFLAG_DIST_HDR_ATOM_CACHE` is in the
    /// negotiated flag set; `None` when the flag is absent.
    atom_cache: Option<AtomCache>,
    /// Optional caller hook observing every decoded / encoded frame.
    /// `None` (the default) is zero-cost; set via [`Connection::set_traffic_observer`].
    observer: Option<Arc<dyn TrafficObserver>>,
    /// Monotonically-increasing outbound sequence-id counter.
    ///
    /// Each fragmented message gets a unique `seq_id`. A u64 counter since erly
    /// is not always running inside a BEAM process (OTP recommends the sender
    /// PID). The receiver only needs uniqueness within a live connection.
    seq_id_counter: u64,
    /// In-progress inbound fragment reassembly buffers, keyed by seq_id.
    ///
    /// Populated on FRAG_HEADER arrival; cleared when `frag_id == 1`
    /// (last fragment) completes the sequence. Only active when
    /// `DFLAG_FRAGMENTS` is negotiated. Count and total retained bytes are
    /// bounded by [`MAX_OPEN_FRAGMENT_SEQS`] and
    /// [`MAX_FRAGMENT_SEQ_TOTAL_BYTES`]; the whole map is retired at every
    /// terminal transition.
    fragment_bufs: HashMap<u64, FragmentBuffer>,
    /// Total bytes currently retained across `fragment_bufs`.
    ///
    /// Maintained incrementally so the aggregate budget can be enforced
    /// without walking the map.
    fragment_bytes_total: usize,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `TrafficObserver` is not `Debug` (it is caller-supplied); show only
        // whether one is registered.
        f.debug_struct("Connection")
            .field("buffer_len", &self.buffer.len())
            .field("negotiated_flags", &self.negotiated_flags)
            .field("local_creation", &self.local_creation)
            .field("peer_creation", &self.peer_creation)
            .field("failed", &self.failed)
            .field("atom_cache", &self.atom_cache)
            .field("observer", &self.observer.is_some())
            .field("seq_id_counter", &self.seq_id_counter)
            .field("fragment_bufs_len", &self.fragment_bufs.len())
            .field("fragment_bytes_total", &self.fragment_bytes_total)
            .finish()
    }
}

impl Connection {
    /// Construct a `Connection` from the negotiated handshake state.
    ///
    /// Called by [`crate::Handshake::into_connection`] and by
    /// [`Connection::establish`]; not part of the public API by itself.
    pub(crate) fn from_handshake(
        negotiated_flags: DFlags,
        local_creation: u32,
        peer_creation: u32,
    ) -> Self {
        let atom_cache = if negotiated_flags.contains(DFlag::DistHdrAtomCache) {
            Some(AtomCache::default())
        } else {
            None
        };
        Self {
            prepared_frame_owner: Arc::new(PreparedFrameOwner),
            buffer: Vec::new(),
            negotiated_flags,
            local_creation,
            peer_creation,
            failed: false,
            atom_cache,
            observer: None,
            seq_id_counter: 1,
            fragment_bufs: HashMap::new(),
            fragment_bytes_total: 0,
        }
    }

    /// Register a [`TrafficObserver`] to observe every frame this connection
    /// decodes (`feed_bytes`) or encodes (`send`), with the raw wire bytes.
    ///
    /// Replaces any previously-set observer. Intended for diagnostic tooling
    /// (conversation recorders, protocol tracers); the observer owns its own
    /// buffering. Observation is zero-cost when no observer is set.
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>) {
        self.observer = Some(observer);
    }

    /// Remove any registered [`TrafficObserver`].
    pub fn clear_traffic_observer(&mut self) {
        self.observer = None;
    }

    /// Whether any fragmented distribution message is still awaiting
    /// continuation frames (`DIST_FRAG_CONT`).
    #[cfg(feature = "quic")]
    pub(crate) fn has_incomplete_fragments(&self) -> bool {
        !self.fragment_bufs.is_empty()
    }

    /// Frame one already encoded send without walking or flattening its ETF terms.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
    pub fn prepare_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure> {
        crate::prepared::prepare_dist_send(
            self.negotiated_flags,
            Arc::clone(&self.prepared_frame_owner),
            send,
        )
    }

    /// Frame one spawn request whose options and arguments are already encoded.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
    pub fn prepare_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure> {
        crate::prepared::prepare_dist_spawn_request(
            self.negotiated_flags,
            Arc::clone(&self.prepared_frame_owner),
            request,
        )
    }

    /// Frame one spawn reply before its connection relationship state is
    /// published.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
    pub fn prepare_preencoded_spawn_reply(
        &self,
        reply: crate::PreparedDistSpawnReply,
    ) -> Result<PreparedDistFrame, crate::PreparedDistSpawnReplyFailure> {
        crate::prepared::prepare_dist_spawn_reply(
            self.negotiated_flags,
            Arc::clone(&self.prepared_frame_owner),
            reply,
        )
    }

    /// Compute the exact combined ETF token-plus-payload allowance for one
    /// prepared send under this negotiated connection.
    ///
    /// The scalar control prefix width is independent of the trace token; the
    /// token's own encoded length is budgeted by the caller alongside this value.
    #[doc(hidden)]
    pub fn prepared_send_term_budget(
        &self,
        from: &crate::Pid,
        target: &crate::PreparedDistSendTarget,
    ) -> Result<usize, crate::PreparedDistSendFailureKind> {
        crate::prepared::prepared_dist_send_term_budget(self.negotiated_flags, from, target)
    }

    /// Compute the exact combined ETF options, token, and arguments allowance for one
    /// prepared spawn request under this negotiated connection.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)] // The fields are the op-29 wire tuple.
    pub fn prepared_spawn_request_term_budget(
        &self,
        request_id: &crate::Ref,
        from: &crate::Pid,
        group_leader: &crate::Pid,
        module: &crate::Atom,
        function: &crate::Atom,
        arity: u32,
    ) -> Result<usize, crate::PreparedDistSpawnRequestFailureKind> {
        crate::prepared::prepared_dist_spawn_request_term_budget(
            self.negotiated_flags,
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
        )
    }

    /// Compute the exact optional token allowance after this spawn reply's fields.
    #[doc(hidden)]
    pub fn prepared_spawn_reply_term_budget(
        &self,
        reply: &crate::PreparedDistSpawnReply,
    ) -> Result<usize, crate::PreparedDistSpawnReplyFailureKind> {
        crate::prepared::prepared_dist_spawn_reply_term_budget(self.negotiated_flags, reply)
    }

    /// Whether `frame` was prepared by this exact negotiated connection.
    #[doc(hidden)]
    pub fn owns_prepared_frame(&self, frame: &PreparedDistFrame) -> bool {
        frame.belongs_to(&self.prepared_frame_owner)
    }

    /// Notify the traffic observer after a prepared frame is admitted.
    #[doc(hidden)]
    pub fn observe_prepared_outbound(&self, frame: &PreparedDistFrame) {
        if let Some(observer) = &self.observer {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                observer.on_outbound_prepared(frame);
            }));
        }
    }

    /// Construct a [`Connection`] from externally negotiated handshake values.
    ///
    /// For adapter crates that drive the distribution handshake manually (for
    /// example the `ok_simultaneous` acceptor path), this constructor produces
    /// the post-handshake state machine from the values exchanged on the wire
    /// without requiring the [`crate::Handshake`] state machine to be replayed.
    ///
    /// `negotiated_flags` is the bitwise intersection of the local and peer
    /// advertised flags. `local_creation` and `peer_creation` are the creation
    /// values exchanged in the `send_name` / `send_challenge` frames.
    pub fn establish(negotiated_flags: DFlags, local_creation: u32, peer_creation: u32) -> Self {
        Self::from_handshake(negotiated_flags, local_creation, peer_creation)
    }

    /// Feed bytes from the socket into the post-handshake state machine.
    ///
    /// Parses one or more 4-byte-prefixed distribution frames per call
    /// per `erl_dist_protocol.md`. Emits a [`DistEvent::Message`] per
    /// parsed control message, [`DistEvent::Tick`] for keepalive frames,
    /// [`DistEvent::FragmentFrame`] for `DIST_FRAG_HEADER`/`DIST_FRAG_CONT`
    /// frames when `DFLAG_FRAGMENTS` was *not* negotiated (non-fatal: the
    /// frame is skipped; the connection stays alive; when the flag *is*
    /// negotiated the reassembler consumes these frames internally and the
    /// reconstructed message surfaces as a [`DistEvent::Message`] instead),
    /// and [`DistEvent::BadFrame`] for decode errors (fatal). Unknown or
    /// obsolete opcodes (including the pre-OTP-26 `DOP_UNLINK`) surface as
    /// a fatal `BadFrame { source: DistError::BadOp }`, matching OTP's
    /// `goto invalid_message` -> `erts_kill_dist_connection`.
    ///
    /// # Memory contracts
    ///
    /// The `bytes` batch is copied into the retained accumulator before
    /// frames are examined, so peak memory per call is the retained
    /// incomplete-frame suffix plus the caller's batch. The retained
    /// length never exceeds 4 bytes plus the largest accepted frame body
    /// (64 MiB): a declared frame length above that cap is rejected before
    /// its body is buffered, and complete frames are consumed and
    /// compacted before returning. In-progress fragment reassembly is
    /// bounded separately: the total retained across all in-flight
    /// sequences cannot exceed the same 64 MiB, so a fragmented message
    /// larger than 64 MiB in total fails with `FrameLengthExceedsCap`,
    /// and at most 1024 sequences may be open at once. All of it is
    /// released at the first fatal error.
    ///
    /// EOF / socket closure is the adapter's concern, not the state
    /// machine's: an empty `bytes` slice is a no-op here.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<DistEvent> {
        if self.failed {
            return vec![];
        }

        // Keep the accumulator local while parsing so frame bodies can borrow
        // directly from it while the rest of the connection state is mutated.
        // A cursor advances across complete frames; the unread suffix is
        // compacted once before returning instead of shifting it after every
        // frame.
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut consumed = 0;

        loop {
            // Need 4 bytes for length prefix.
            let unread = &buffer[consumed..];
            if unread.len() < 4 {
                break;
            }

            let len_u32 = u32::from_be_bytes([unread[0], unread[1], unread[2], unread[3]]);

            if len_u32 == 0 {
                // Tick frame: 4 bytes of zero.
                if let Some(obs) = &self.observer {
                    obs.on_inbound(&unread[..4], &DistEvent::Tick);
                }
                events.push(DistEvent::Tick);
                consumed += 4;
                continue;
            }

            // Guard against runaway allocation: reject frames that exceed the cap
            // before touching the rest of the buffer.  `usize::try_from` is
            // infallible for `u32` on every 32- and 64-bit target (a `u32`
            // always fits a 32-bit `usize`); the `Err` arm covers only
            // hypothetical narrower targets, and the cap match is the real
            // policy check.
            let len = match usize::try_from(len_u32) {
                Ok(n) if n <= MAX_FRAME_LEN => n,
                Ok(n) => {
                    let err = DistError::FrameLengthExceedsCap {
                        declared: n,
                        cap: MAX_FRAME_LEN,
                    };
                    self.enter_failed_state();
                    events.push(DistEvent::BadFrame { source: err });
                    return events;
                }
                Err(_) => {
                    let err = DistError::FrameLengthExceedsCap {
                        declared: len_u32 as usize,
                        cap: MAX_FRAME_LEN,
                    };
                    self.enter_failed_state();
                    events.push(DistEvent::BadFrame { source: err });
                    return events;
                }
            };

            if unread.len() < 4 + len {
                // Not enough bytes yet; wait for more.
                break;
            }

            let frame_end = consumed + 4 + len;
            let frame = &buffer[consumed..frame_end];
            let body = &frame[4..];

            match parse_dist_frame(body, self.atom_cache.as_mut()) {
                Ok(ParsedFrame::Fragment(parts)) => {
                    // Fragment frame body layout (after the 4-byte length prefix):
                    //   FRAG_HEADER ('E'): VERSION_MAGIC(1) + 'E'(1) + seq_id(8) + frag_id(8) + atom_cache_hdr..ctrl..payload
                    //   FRAG_CONT   ('F'): VERSION_MAGIC(1) + 'F'(1) + seq_id(8) + frag_id(8) + payload_bytes
                    //
                    // The FRAG_HEADER tag replaces the `[131, 'D']` prefix of a
                    // non-fragmented frame: its payload starts directly at
                    // `NumberOfAtomCacheRefs` (external.c:440-460, 978-995). The
                    // classifier resolved that extent per accepted wire shape;
                    // reassembly consumes `parts.payload` as-is.
                    if !self.negotiated_flags.contains(DFlag::Fragments) {
                        // Not negotiated: skip gracefully with an informational
                        // event rather than failing the connection (a non-standard
                        // peer that ignores the negotiated flag set is logged,
                        // not torn down).
                        let evt = DistEvent::FragmentFrame {
                            seq_id: parts.seq_id,
                            frag_id: parts.frag_id,
                            is_header: parts.is_header,
                        };
                        if let Some(obs) = &self.observer {
                            obs.on_inbound(frame, &evt);
                        }
                        events.push(evt);
                        consumed = frame_end;
                        continue;
                    }

                    // Resolve the action this fragment frame implies, surfacing
                    // OTP's fatal ordering violations as `BadFraming`. OTP routes
                    // every one of these through `data_error` ->
                    // `erts_kill_dist_connection` (dist.c:2120-2169), so each is a
                    // fatal connection error, never a silent drop. Admission
                    // checks run before the atom cache or any fragment storage
                    // is touched.
                    let outcome = if parts.is_header {
                        // OTP's fragment counter counts down N..=1; a header with
                        // frag_id == 0 has no successor state and no wire meaning.
                        // Reject it before any custody is taken: the successor
                        // arithmetic below requires a positive counter.
                        if parts.frag_id == 0 {
                            FragOutcome::Fatal(DistError::BadFraming {
                                reason: "DIST_FRAG_HEADER fragment counter is zero \
                                         (must count down from N >= 1)",
                            })
                        } else if self.fragment_bufs.contains_key(&parts.seq_id) {
                            // OTP: `dist_seq_rbt_lookup_insert` returns non-NULL
                            // for an in-flight seq_id -> data_error
                            // (dist.c:2122). A second FRAG_HEADER while the prior
                            // sequence is still reassembling is fatal and must not
                            // mutate the atom cache.
                            FragOutcome::Fatal(DistError::BadFraming {
                                reason: "duplicate DIST_FRAG_HEADER for an in-flight sequence",
                            })
                        } else if self.fragment_bufs.len() >= MAX_OPEN_FRAGMENT_SEQS {
                            FragOutcome::Fatal(DistError::BadFraming {
                                reason: "too many in-flight fragment sequences",
                            })
                        } else if self
                            .fragment_bytes_total
                            .checked_add(parts.payload.len())
                            .is_none_or(|total| total > MAX_FRAGMENT_SEQ_TOTAL_BYTES)
                        {
                            FragOutcome::Fatal(DistError::FrameLengthExceedsCap {
                                declared: self
                                    .fragment_bytes_total
                                    .saturating_add(parts.payload.len()),
                                cap: MAX_FRAGMENT_SEQ_TOTAL_BYTES,
                            })
                        } else {
                            match parse_dist_header_body(parts.payload, self.atom_cache.as_mut()) {
                                Err(e) => FragOutcome::Fatal(e),
                                Ok((payload_start, attab)) => {
                                    let payload = payload_start.to_vec();
                                    if parts.frag_id == 1 {
                                        // frag_id == N == 1: the header is also the only
                                        // (last) fragment. Decode the body directly,
                                        // leaving the slot vacant.
                                        FragOutcome::Decode {
                                            body: payload,
                                            attab: attab.to_vec(),
                                        }
                                    } else {
                                        // frag_id == N > 1: buffer and await
                                        // N-1, N-2, ... 1.
                                        self.fragment_bytes_total += payload.len();
                                        self.fragment_bufs.insert(
                                            parts.seq_id,
                                            FragmentBuffer {
                                                body: payload,
                                                attab: attab.to_vec(),
                                                expected_frag_id: parts.frag_id - 1,
                                            },
                                        );
                                        FragOutcome::Buffered
                                    }
                                }
                            }
                        }
                    } else {
                        // Continuation fragment.
                        match self.fragment_bufs.get_mut(&parts.seq_id) {
                            // OTP: `dist_seq_rbt_lookup` returns NULL -> data_error
                            // (dist.c:2148-2149). A FRAG_CONT with no prior
                            // FRAG_HEADER is fatal, not a silent incomplete-message
                            // drop.
                            None => FragOutcome::Fatal(DistError::BadFraming {
                                reason: "DIST_FRAG_CONT with no prior DIST_FRAG_HEADER",
                            }),
                            // OTP: `seq->cnt != ede.data->frag_id` -> data_error
                            // (dist.c:2155-2157). Out-of-order or duplicate
                            // continuation is fatal. The expected counter is
                            // always >= 1 here, so a zero frag_id never matches.
                            Some(buf) if parts.frag_id != buf.expected_frag_id => {
                                FragOutcome::Fatal(DistError::BadFraming {
                                    reason: "DIST_FRAG_CONT out of order \
                                             (frag_id does not match expected next)",
                                })
                            }
                            Some(buf) => {
                                if self
                                    .fragment_bytes_total
                                    .checked_add(parts.payload.len())
                                    .is_none_or(|total| total > MAX_FRAGMENT_SEQ_TOTAL_BYTES)
                                {
                                    FragOutcome::Fatal(DistError::FrameLengthExceedsCap {
                                        declared: self
                                            .fragment_bytes_total
                                            .saturating_add(parts.payload.len()),
                                        cap: MAX_FRAGMENT_SEQ_TOTAL_BYTES,
                                    })
                                } else {
                                    buf.body.extend_from_slice(parts.payload);
                                    self.fragment_bytes_total += parts.payload.len();
                                    buf.expected_frag_id -= 1;
                                    if parts.frag_id == 1 {
                                        // Last fragment: hand the reassembled body off
                                        // to decode. `remove` cannot fail -- we just
                                        // matched `Some`.
                                        let buf = self.fragment_bufs.remove(&parts.seq_id).unwrap();
                                        self.fragment_bytes_total -= buf.body.len();
                                        FragOutcome::Decode {
                                            body: buf.body,
                                            attab: buf.attab,
                                        }
                                    } else {
                                        FragOutcome::Buffered
                                    }
                                }
                            }
                        }
                    };

                    match outcome {
                        FragOutcome::Buffered => {}
                        FragOutcome::Decode { body, attab } => {
                            match self.decode_reassembled(body, attab) {
                                Ok(evt) => {
                                    if let Some(obs) = &self.observer {
                                        obs.on_inbound(frame, &evt);
                                    }
                                    events.push(evt);
                                }
                                Err(e) => {
                                    let bad = DistEvent::BadFrame { source: e };
                                    // A fatal decode retires every in-flight
                                    // fragment buffer: OTP tears the whole
                                    // connection down, so no partial state
                                    // survives the transition.
                                    self.enter_failed_state();
                                    // The codec state is settled before the
                                    // observer runs: the documented contract
                                    // lets an observer panic propagate to the
                                    // caller, and this ordering guarantees the
                                    // connection it unwinds out of is already
                                    // in its terminal failed state.
                                    if let Some(obs) = &self.observer {
                                        obs.on_inbound(frame, &bad);
                                    }
                                    events.push(bad);
                                    return events;
                                }
                            }
                        }
                        FragOutcome::Fatal(e) => {
                            let bad = DistEvent::BadFrame { source: e };
                            self.enter_failed_state();
                            // Settled state before the diagnostic; see the
                            // decode-error arm above.
                            if let Some(obs) = &self.observer {
                                obs.on_inbound(frame, &bad);
                            }
                            events.push(bad);
                            return events;
                        }
                    }
                }
                Ok(ParsedFrame::Control {
                    after_version,
                    attab,
                    has_version_prefix,
                }) => match decode_control_frame(after_version, attab, has_version_prefix) {
                    Ok(evt) => {
                        if let Some(obs) = &self.observer {
                            obs.on_inbound(frame, &evt);
                        }
                        events.push(evt);
                    }
                    Err(e) => {
                        let bad = DistEvent::BadFrame { source: e };
                        self.enter_failed_state();
                        // Settled state before the diagnostic; see the
                        // fragment decode-error arm above.
                        if let Some(obs) = &self.observer {
                            obs.on_inbound(frame, &bad);
                        }
                        events.push(bad);
                        return events;
                    }
                },
                Err(e) => {
                    let bad = DistEvent::BadFrame { source: e };
                    self.enter_failed_state();
                    // Settled state before the diagnostic; see the
                    // fragment decode-error arm above.
                    if let Some(obs) = &self.observer {
                        obs.on_inbound(frame, &bad);
                    }
                    events.push(bad);
                    return events;
                }
            }

            consumed = frame_end;
        }

        if consumed == buffer.len() {
            buffer.clear();
        } else if consumed != 0 {
            let remaining = buffer.len() - consumed;
            buffer.copy_within(consumed.., 0);
            buffer.truncate(remaining);
        }
        self.buffer = buffer;
        events
    }

    /// Encode a typed control message into a length-prefixed frame.
    ///
    /// When `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated the frame uses the
    /// `'D'` distribution-header path: atoms are assigned cache slots and
    /// replaced with `ATOM_CACHE_REF` (tag 82) in the encoded body.
    ///
    /// When the flag is not negotiated the frame uses the `'p'`
    /// PASS_THROUGH path, matching what real OTP nodes emit per
    /// `erts/emulator/beam/external.c:407-411`.
    ///
    /// New outbound atom-cache teachings are applied only after the frame
    /// passes its framing checks: a rejected frame leaves the cache
    /// untouched, so it never advertises atoms the peer did not receive.
    ///
    /// Encoding remains available after a receive-side fatal error: this
    /// method checks only message capabilities against the negotiated
    /// flags, not the failed state. Transport adapters retire the whole
    /// session on closure instead, so a standalone caller that observed
    /// [`DistEvent::BadFrame`] / [`DistEvent::Closed`] decides for itself
    /// whether encoded output is still worth writing; it is well-formed
    /// but the peer may be gone.
    ///
    /// Returns `Err(DistError)` if the message cannot be encoded given
    /// the negotiated flags.
    pub fn send(&mut self, msg: DistMessage) -> Result<Vec<u8>, DistError> {
        // Guard: check that the message's required dflag was negotiated.
        if let Some(required) = msg.required_dflag()
            && !self.negotiated_flags.contains(required)
        {
            return Err(DistError::FeatureNotNegotiated { flag: required });
        }

        // Clone the message for the observer only when one is registered; the
        // clone exists solely to feed `on_outbound` alongside the encoded
        // frame below.
        let observed_msg = self.observer.as_ref().map(|_| msg.clone());

        let (control_tuple, payload) = encode_dist_message(msg);
        if !self.negotiated_flags.contains(DFlag::NativeRecords)
            && (term_contains_native_record(&control_tuple)
                || payload.as_ref().is_some_and(term_contains_native_record))
        {
            return Err(DistError::FeatureNotNegotiated {
                flag: DFlag::NativeRecords,
            });
        }

        let out = if self.atom_cache.is_some() {
            // Atom-cache path: collect unique atoms from control + payload,
            // emit the distribution header, and encode the body with O(1)
            // ATOM_CACHE_REF substitution using `cache`'s reusable tables.
            // The encoder only stages new teachings; they are applied below
            // once the frame is admitted.
            let mut out = vec![0; 4];
            encode_outbound_message_into(
                &control_tuple,
                payload.as_ref(),
                self.atom_cache
                    .as_mut()
                    .expect("atom-cache path checked above"),
                &mut out,
            );

            // Fragment if negotiated and body exceeds the threshold.
            //
            // Constraint (erl_ext_dist.md §Fragments): the atom-cache header AND
            // the control tuple MUST both fit in the first fragment. Our 64 KiB
            // fragment size is large enough that this is always satisfied for
            // realistic control tuples (which are at most a few hundred bytes).
            let body_len = out.len() - 4;
            let framed =
                if self.negotiated_flags.contains(DFlag::Fragments) && body_len > FRAGMENT_SIZE {
                    self.encode_fragmented(&out[4..])
                } else {
                    match u32::try_from(body_len) {
                        Ok(len) => {
                            out[..4].copy_from_slice(&len.to_be_bytes());
                            Ok(out)
                        }
                        Err(_) => Err(DistError::FrameTooLarge { len: body_len }),
                    }
                };
            let cache = self
                .atom_cache
                .as_mut()
                .expect("atom-cache path checked above");
            match framed {
                Ok(bytes) => {
                    cache.commit_pending_outbound();
                    bytes
                }
                Err(e) => {
                    cache.discard_pending_outbound();
                    return Err(e);
                }
            }
        } else {
            // Pass-through path: no atom cache.
            // Body: ['p', 131, ...control..., (131, ...payload...)]
            //
            // Per `erts/emulator/beam/external.c:407-411` real OTP nodes emit
            // the `'p'` PASS_THROUGH header when neither atom cache nor
            // fragments are negotiated. The decoder side (`feed_bytes`) accepts
            // both shapes for forward-compat; the encoder always emits `'p'`
            // on the no-cache path.
            let mut out = vec![0; 4];
            out.push(TAG_PASSTHROUGH);
            out.push(ETF_VERSION);
            encode_term(&control_tuple, &mut out);
            if let Some(ref payload) = payload {
                out.push(ETF_VERSION);
                encode_term(payload, &mut out);
            }

            let body_len = out.len() - 4;
            let len =
                u32::try_from(body_len).map_err(|_| DistError::FrameTooLarge { len: body_len })?;
            out[..4].copy_from_slice(&len.to_be_bytes());
            out
        };

        if let (Some(obs), Some(m)) = (self.observer.as_ref(), observed_msg.as_ref()) {
            obs.on_outbound(&out, m);
        }
        Ok(out)
    }

    /// Split `body` (assembled atom-cache-path distribution frame body, without
    /// the 4-byte length prefix) into one buffer of concatenated
    /// length-prefixed fragment frames.
    ///
    /// `body` arrives prefixed with the non-fragmented distribution-header tag
    /// from `encode_dist_header_into`: `[VERSION_MAGIC(131), DIST_HEADER('D'=68),
    /// NumberOfAtomCacheRefs, ...]`. In OTP's fragmented framing the START
    /// fragment's `DIST_FRAG_HEADER('E')` tag *replaces* both the `VERSION_MAGIC`
    /// and the `DIST_HEADER('D')` tag -- the `'E'` and `'D'` branches are
    /// mutually exclusive (`external.c:456` vs `:458`), and the
    /// `NumberOfAtomCacheRefs` byte follows the 8-byte FragmentId DIRECTLY
    /// (`external.c:440-460`). So we strip the leading 2-byte `[131, 'D']`
    /// prefix off `body` before chunking; emitting it verbatim would nest a
    /// spurious `131 'D'` after the frag header, which C BEAM rejects as a
    /// "corrupted distribution header" (`erts_kill_dist_connection`).
    ///
    /// Wire format per `erts/doc/guides/erl_ext_dist.md` §Fragments (the
    /// "Distribution Header for fragmented messages" tables):
    ///
    /// FRAG_HEADER (`'E'`): `len(4) + VERSION_MAGIC + 'E' + seq_id(8BE) + frag_id=N(8BE) + payload[0..chunk]`
    /// FRAG_CONT (`'F'`):   `len(4) + VERSION_MAGIC + 'F' + seq_id(8BE) + frag_id(8BE)   + payload[chunk..]`
    ///
    /// where `payload` is `body` minus its `[131, 'D']` prefix -- i.e. the
    /// atom-cache header (`NumberOfAtomCacheRefs`, flags, refs), the control
    /// term, and the message term. The atom-cache header and control term must
    /// fit entirely in the START fragment (`erl_ext_dist.md` §Fragments: "The
    /// entire atom cache and control message has to be part of the starting
    /// fragment."); only the message payload may straddle fragment boundaries.
    /// Our 64 KiB `FRAGMENT_SIZE` always satisfies this for realistic control
    /// tuples.
    ///
    /// `frag_id` starts at N (total fragment count) and counts down to 1.
    /// `seq_id` is taken from `self.seq_id_counter` (monotonically incrementing).
    ///
    /// OTP reference: `erts/emulator/beam/external.c:440-460`
    /// (`erts_encode_ext_dist_header_setup` -- the START frag header replacing
    /// the dist-header tag) and `external.c:465-479`
    /// (`erts_encode_ext_dist_header_fragment` -- the continuation header).
    /// Header size: `dist.h:211 ERTS_DIST_FRAGMENT_HEADER_SIZE (1+1+8+8)`.
    fn encode_fragmented(&mut self, body: &[u8]) -> Result<Vec<u8>, DistError> {
        // VERSION_MAGIC(1) + tag(1) + seq_id(8) + frag_id(8) = 18 bytes overhead
        // per fragment (dist.h:211 ERTS_DIST_FRAGMENT_HEADER_SIZE).
        const FRAG_HDR_OVERHEAD: usize = 18;

        // Strip the non-fragmented `[VERSION_MAGIC, DIST_HEADER]` prefix: the
        // FRAG_HEADER tag carries the version magic and replaces the dist-header
        // tag (external.c:456-460).
        debug_assert!(
            body.len() >= 2 && body[0] == ETF_VERSION && body[1] == TAG_DIST_HEADER,
            "encode_fragmented expects an atom-cache-path body prefixed with \
             [VERSION_MAGIC, DIST_HEADER]; caller (send) guarantees this on the \
             atom-cache path",
        );
        let payload = &body[2..];

        let seq_id = self.seq_id_counter;
        self.seq_id_counter = self.seq_id_counter.wrapping_add(1);
        if self.seq_id_counter == 0 {
            self.seq_id_counter = 1;
        }

        let n_frags = payload.len().div_ceil(FRAGMENT_SIZE);
        let n_frags_u64 =
            u64::try_from(n_frags).map_err(|_| DistError::FrameTooLarge { len: payload.len() })?;

        let frame_overhead = 4 + FRAG_HDR_OVERHEAD;
        let output_len = n_frags
            .checked_mul(frame_overhead)
            .and_then(|overhead| payload.len().checked_add(overhead))
            .ok_or(DistError::FrameTooLarge { len: payload.len() })?;
        let mut out = Vec::with_capacity(output_len);

        for (idx, chunk) in payload.chunks(FRAGMENT_SIZE).enumerate() {
            let is_first = idx == 0;
            let frag_id = n_frags_u64 - idx as u64; // N, N-1, ..., 1
            let tag = if is_first {
                TAG_FRAG_HEADER
            } else {
                TAG_FRAG_CONT
            };

            let frag_body_len = FRAG_HDR_OVERHEAD + chunk.len();
            let len = u32::try_from(frag_body_len)
                .map_err(|_| DistError::FrameTooLarge { len: frag_body_len })?;

            out.extend_from_slice(&len.to_be_bytes());
            out.push(ETF_VERSION);
            out.push(tag);
            out.extend_from_slice(&seq_id.to_be_bytes());
            out.extend_from_slice(&frag_id.to_be_bytes());
            out.extend_from_slice(chunk);
        }

        Ok(out)
    }

    /// Decode a fully-reassembled fragmented message body.
    ///
    /// `body` is the concatenation of the FRAG_HEADER frame's control term
    /// and first payload chunk followed by every FRAG_CONT frame's raw
    /// payload bytes. The FRAG_HEADER atom-cache header is parsed as soon as
    /// the first fragment arrives, because it updates the connection cache
    /// immediately and later independent frames may refer to those entries
    /// before the fragmented message completes.
    ///
    /// Per OTP's fragmented framing the `DIST_FRAG_HEADER('E')` tag *replaces*
    /// the `VERSION_MAGIC` + `DIST_HEADER('D')` prefix of a non-fragmented
    /// frame: the `NumberOfAtomCacheRefs` byte follows the 8-byte FragmentId
    /// directly (`external.c:440-460`, decoded at `external.c:978-995` where the
    /// frag-header parse does `ep += 16` past seq/frag, `ep += 2` past
    /// magic/tag, then reads `no_atoms`). This method receives the bytes after
    /// that atom-cache header because the header is parsed immediately when
    /// the `DIST_FRAG_HEADER` frame arrives.
    ///
    /// OTP reference: `erts/doc/guides/erl_ext_dist.md` §Fragments -- "The
    /// starting distribution header is very similar to a non-fragmented
    /// distribution header" (the difference being the `'E'`/seq/frag header in
    /// place of the `'D'` tag); `external.c:961-995` (the frag-header /
    /// frag-cont decode paths).
    fn decode_reassembled(
        &mut self,
        body: Vec<u8>,
        attab: Vec<Atom>,
    ) -> Result<DistEvent, DistError> {
        if body.is_empty() {
            return Err(DistError::BadFraming {
                reason: "reassembled fragment body is empty (missing control tuple)",
            });
        }

        // Per the OTP ETF spec: distribution-header path omits the ETF
        // version byte (131) from the terms that follow. Fragment path matches.
        let (control_term, remainder) = if attab.is_empty() {
            decode_term(&body).map_err(|e| DistError::EtfDecode { source: e })?
        } else {
            decode_term_resolving_cache_refs(&body, &attab)
                .map_err(|e| DistError::EtfDecode { source: e })?
        };

        let elements = match &control_term {
            Term::Tuple(elems) => elems,
            _ => {
                return Err(DistError::BadFraming {
                    reason: "distribution control message is not a tuple",
                });
            }
        };

        if elements.is_empty() {
            return Err(DistError::BadFraming {
                reason: "distribution control tuple is empty",
            });
        }

        let op = extract_op_u8(&elements[0])?;
        dispatch_op(op, elements, remainder, &attab, false)
    }

    /// Emit a keepalive tick frame.
    ///
    /// Returns 4 bytes of zero (the tick convention from
    /// `dist_util.erl`). The adapter's timer wheel calls this on its
    /// tick interval; the state machine itself owns no clock.
    ///
    /// Encoding remains available after a receive-side failure: this
    /// method never consults the failed state. Whether the session should
    /// still send anything after the peer's channel died is the adapter's
    /// decision (transport adapters close on [`DistEvent::Closed`] /
    /// [`DistEvent::BadFrame`] and stop driving both directions).
    pub fn send_tick(&mut self) -> [u8; 4] {
        let frame = [0u8, 0, 0, 0];
        if let Some(obs) = &self.observer {
            obs.on_outbound_tick(&frame);
        }
        frame
    }

    /// Returns `true` if the connection has transitioned to a failed
    /// state due to a fatal decode error.
    ///
    /// Once failed, [`Connection::feed_bytes`] returns immediately
    /// with no events. The adapter must close the socket.
    pub fn is_failed(&self) -> bool {
        self.failed
    }

    /// Enter the terminal failed state and retire every codec-owned
    /// in-flight resource.
    ///
    /// Fragment reassembly storage is bound to the connection, not to the
    /// offending sequence: once the connection is dead, no partial state
    /// survives until the codec owner is dropped.
    fn enter_failed_state(&mut self) {
        self.failed = true;
        self.fragment_bufs.clear();
        self.fragment_bytes_total = 0;
    }

    /// Returns the capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// Returns the local node's creation value.
    pub fn local_creation(&self) -> u32 {
        self.local_creation
    }

    /// Returns the peer node's creation value.
    pub fn peer_creation(&self) -> u32 {
        self.peer_creation
    }

    /// Returns a snapshot of the atom-cache statistics for this connection.
    ///
    /// Returns `None` when `DFLAG_DIST_HDR_ATOM_CACHE` was not negotiated
    /// (i.e. the connection is using the `'p'` pass-through path).
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        self.atom_cache.as_ref().map(|c| c.stats())
    }
}

// ---------------------------------------------------------------------------
// Frame parser (private)
// ---------------------------------------------------------------------------

/// Shared implementation for the `'D'` distribution-header body parse.
///
/// `hdr_body` points at the N byte (first byte of the atom-cache header
/// section, i.e. everything after the `'D'` tag byte in the frame).
/// Returns `(payload_start, attab)` on success.
fn parse_dist_header_body<'a, 'c>(
    hdr_body: &'a [u8],
    cache: Option<&'c mut AtomCache>,
) -> Result<(&'a [u8], &'c [erly_symbols::Atom]), DistError> {
    if hdr_body.is_empty() {
        return Err(DistError::BadFraming {
            reason: "distribution header body is empty (missing N byte)",
        });
    }
    let n = hdr_body[0] as usize;
    if n == 0 {
        // Zero-entry: body starts immediately after the N byte.
        return Ok((&hdr_body[1..], &[]));
    }
    // Non-zero atoms require the cache.
    let cache = match cache {
        Some(c) => c,
        None => {
            return Err(DistError::UnsupportedDistributionHeader {
                reason: "peer sent atom-cache entries but DFLAG_DIST_HDR_ATOM_CACHE was not negotiated",
            });
        }
    };
    let (attab_atoms, consumed) =
        decode_dist_header_into(hdr_body, cache).map_err(|e| DistError::AtomCache { source: e })?;
    let rest = &hdr_body[consumed..];
    Ok((rest, attab_atoms))
}

/// Extract `(seq_id, frag_id)` from the bytes immediately following the tag byte
/// in a fragment frame.
///
/// Both fields are 64-bit big-endian values per OTP
/// `erts/emulator/beam/external.c:erts_encode_ext_dist_header_fragment`.
///
/// Returns `Err(DistError::BadFraming)` when fewer than 16 bytes are available;
/// a truncated fragment frame is a protocol error (fabricating ids from missing
/// bytes would be silent corruption).
fn frag_ids_from_body(after_tag: &[u8]) -> Result<(u64, u64), DistError> {
    if after_tag.len() >= 16 {
        let seq = u64::from_be_bytes(after_tag[0..8].try_into().unwrap_or([0u8; 8]));
        let frag = u64::from_be_bytes(after_tag[8..16].try_into().unwrap_or([0u8; 8]));
        Ok((seq, frag))
    } else {
        Err(DistError::BadFraming {
            reason: "fragment frame truncated: fewer than 16 bytes after tag (need seq_id + frag_id)",
        })
    }
}

/// Parse one distribution frame body into a [`ParsedFrame`].
///
/// `body` is the bytes after the 4-byte length prefix; the tick case
/// (len == 0) is handled by the caller.
///
/// `cache` is the per-connection atom cache, present when
/// `DFLAG_DIST_HDR_ATOM_CACHE` was negotiated.
///
/// ## Wire format at `body[0]`
///
/// OTP encodes distribution frames in two shapes:
///
/// - Pass-through (`'p'`):   `['p', 131, ctrl_term, (131, payload_term)]`
/// - Atom-cache (`'D'`):     `[131, 'D', N, flags, refs, ctrl_term, (payload_term)]`
///
/// In the atom-cache path the version byte (131) is omitted before ctrl_term
/// and payload_term; the OTP ETF spec states: "when a distribution header is
/// used, the first byte containing the version number (131) is omitted from
/// the terms that follow the distribution header."
///
/// The pass-through path puts `'p'` at position 0.
/// The atom-cache path puts `131` (VERSION_MAGIC) at position 0 and `'D'` at 1.
///
/// This function also accepts:
/// - `'D'` at position 0 directly (legacy "D0" shape used in tests and
///   some non-OTP implementations): a zero atom count is handled inline;
///   a non-zero count routes through the normal atom-cache header parser,
///   so that path's `DFLAG_DIST_HDR_ATOM_CACHE` requirement still applies.
///
/// Fragment frames (`'E'` / `'F'`) are accepted in both the bare-tag and
/// the version-prefixed shape and are returned as [`ParsedFrame::Fragment`]
/// carrying the validated `seq_id` / `frag_id` pair and the body extent that
/// follows them, which differs between the two shapes.
///
/// Any other first byte, including 131 followed by neither `'D'` nor a
/// fragment tag, is a protocol error and surfaces as
/// [`DistError::UnknownTag`].
///
/// Reference: `erts/emulator/beam/dist.c`, `erts/doc/guides/erl_dist_protocol.md`.
fn parse_dist_frame<'a, 'c>(
    body: &'a [u8],
    cache: Option<&'c mut AtomCache>,
) -> Result<ParsedFrame<'a, 'c>, DistError> {
    if body.is_empty() {
        return Err(DistError::BadFraming {
            reason: "distribution frame body is empty",
        });
    }

    // `attab` holds the per-message atom translation table when the 'D'
    // atom-cache path is active.  Empty for the 'p' pass-through path.
    //
    // `has_version_prefix`: true when the payload bytes start with an ETF
    // version byte (131) that must be stripped before term decoding.
    //
    // Per the OTP ETF spec: "when a distribution header is used, the first
    // byte containing the version number (131) is omitted from the terms that
    // follow the distribution header."  This applies to the native OTP 'D'
    // path (`ETF_VERSION + TAG_DIST_HEADER`).  The 'p' pass-through path and
    // the legacy bare-131 path both retain the version byte.
    let (after_version_body, attab, has_version_prefix) = match body[0] {
        TAG_PASSTHROUGH => {
            // 'p' legacy pass-through: skip the tag; body[1] is the 131 prefix.
            (&body[1..], &[][..], true)
        }
        ETF_VERSION if body.len() >= 2 && body[1] == TAG_DIST_HEADER => {
            // OTP's native atom-cache format: [131, 'D', N, flags, refs, terms...].
            // Per the OTP spec the control term is NOT preceded by a version byte.
            let (rest, tab) = parse_dist_header_body(&body[2..], cache)?;
            (rest, tab, false)
        }
        TAG_DIST_HEADER => {
            // Legacy `'D'` at position 0 (no preceding 131).  A zero atom
            // count is handled inline; a non-zero count routes through the
            // normal atom-cache header parser, so it needs a cache exactly
            // like the version-prefixed shape does.
            if body.len() < 2 {
                return Err(DistError::BadFraming {
                    reason: "distribution header truncated (need at least 2 bytes)",
                });
            }
            let n = body[1] as usize;
            let (rest, tab) = if n == 0 {
                (&body[2..], &[][..])
            } else {
                // Non-zero atoms in legacy D0 style: route through normal path.
                parse_dist_header_body(&body[1..], cache)?
            };
            (rest, tab, false)
        }
        TAG_FRAG_HEADER | TAG_FRAG_CONT => {
            // A bare fragment tag (no preceding VERSION_MAGIC). Non-OTP
            // wire shape; see the ETF_VERSION + FRAG arm below for the
            // canonical OTP shape.
            // body[0] = tag; body[1..9] = seq_id; body[9..17] = frag_id;
            // body[17..] = payload
            let (seq_id, frag_id) = frag_ids_from_body(&body[1..])?;
            return Ok(ParsedFrame::Fragment(FragmentFrameParts {
                seq_id,
                frag_id,
                is_header: body[0] == TAG_FRAG_HEADER,
                payload: &body[FRAG_TAG_EXTENT..],
            }));
        }
        ETF_VERSION
            if body.len() >= 2 && (body[1] == TAG_FRAG_HEADER || body[1] == TAG_FRAG_CONT) =>
        {
            // OTP's canonical fragment frame shape:
            //   [VERSION_MAGIC(131), tag('E'/'F'), seq_id(8BE), frag_id(8BE), ...]
            //
            // When DFLAG_FRAGMENTS is negotiated (the v0.1 default) the
            // reassembly arm in feed_bytes consumes these frames and emits
            // a Message event with the rebuilt body; control only reaches
            // the skip path when the flag was cleared by the caller or
            // never negotiated.  The frame is classified here rather than
            // failing the connection with UnknownTag so a non-standard peer
            // that ignores the negotiated flag set is logged, not torn down.
            //
            // OTP wire format: erts/emulator/beam/external.c:465-479
            //   erts_encode_ext_dist_header_fragment: *ep++ = VERSION_MAGIC;
            //   *ep++ = DIST_FRAG_CONT; put_int64(from, ep) [seq_id];
            //   put_int64(fragment, ep) [frag_id].
            // erts/emulator/beam/dist.h:211: ERTS_DIST_FRAGMENT_HEADER_SIZE
            //   = 1 + 1 + 8 + 8 (magic, header, seq id, frag id).
            // body[0] = VERSION_MAGIC, body[1] = tag,
            // body[2..10] = seq_id, body[10..18] = frag_id, body[18..] = payload
            let (seq_id, frag_id) = frag_ids_from_body(&body[2..])?;
            return Ok(ParsedFrame::Fragment(FragmentFrameParts {
                seq_id,
                frag_id,
                is_header: body[1] == TAG_FRAG_HEADER,
                payload: &body[FRAG_TAG_EXTENT_WITH_VERSION..],
            }));
        }
        ETF_VERSION => {
            // 131 at byte 0 without 'D' at byte 1 (and not a fragment tag)
            // is not a valid OTP distribution frame.  The authoritative
            // shapes are 'p' (PASS_THROUGH) and [131, 'D', ...] (OTP
            // native atom-cache path); bare ETF without a distribution
            // header has no OTP authority.
            // Reference: erts/emulator/beam/dist.c, erl_dist_protocol.md.
            return Err(DistError::UnknownTag { tag: body[0] });
        }
        other => {
            return Err(DistError::UnknownTag { tag: other });
        }
    };

    // Strip the ETF version byte (131) when the path includes one.
    // The native 'D' atom-cache path omits this byte per the OTP ETF spec.
    let after_version: &[u8] = if has_version_prefix {
        if after_version_body.is_empty() {
            return Err(DistError::BadFraming {
                reason: "missing ETF version byte before control tuple",
            });
        }
        if after_version_body[0] != ETF_VERSION {
            return Err(DistError::BadFraming {
                reason: "expected ETF version byte (131) before control tuple",
            });
        }
        &after_version_body[1..]
    } else {
        after_version_body
    };

    Ok(ParsedFrame::Control {
        after_version,
        attab,
        has_version_prefix,
    })
}

/// Decode a [`ParsedFrame::Control`] body into a [`DistEvent`].
///
/// `after_version` holds the control tuple (and optional payload term)
/// after any ETF version byte. When an attab is present, the resolving
/// decoder is used so ATOM_CACHE_REF bytes (both top-level and inside
/// compound terms like Pid.node) are replaced inline with concrete atoms.
fn decode_control_frame(
    after_version: &[u8],
    attab: &[Atom],
    has_version_prefix: bool,
) -> Result<DistEvent, DistError> {
    // Decode the control tuple.
    let (control_term, remainder) = if attab.is_empty() {
        decode_term(after_version).map_err(|e| DistError::EtfDecode { source: e })?
    } else {
        decode_term_resolving_cache_refs(after_version, attab)
            .map_err(|e| DistError::EtfDecode { source: e })?
    };

    let elements = match &control_term {
        Term::Tuple(elems) => elems,
        _ => {
            return Err(DistError::BadFraming {
                reason: "distribution control message is not a tuple",
            });
        }
    };

    if elements.is_empty() {
        return Err(DistError::BadFraming {
            reason: "distribution control tuple is empty",
        });
    }

    // Extract the opcode from element 0.
    let op = extract_op_u8(&elements[0])?;

    // Dispatch on opcode, passing attab and version-prefix flag for payload resolution.
    dispatch_op(op, elements, remainder, attab, has_version_prefix)
}

/// Extract an opcode byte from a Term that should be a small integer.
fn extract_op_u8(term: &Term) -> Result<u8, DistError> {
    match term {
        Term::SmallInteger(v) => Ok(*v),
        Term::Integer(v) if *v >= 0 && *v <= 255 => Ok(*v as u8),
        _ => Err(DistError::BadFraming {
            reason: "control tuple op is not a small integer",
        }),
    }
}

/// Extract a Pid from a Term.
fn extract_pid(term: &Term) -> Result<Pid, DistError> {
    match term {
        Term::Pid(p) => Ok(p.clone()),
        _ => Err(DistError::IdentityKindMismatch {
            expected: IdentityKind::Pid,
        }),
    }
}

/// Extract a Ref from a Term.
fn extract_ref(term: &Term) -> Result<Ref, DistError> {
    match term {
        Term::Reference(r) => Ok(r.clone()),
        _ => Err(DistError::IdentityKindMismatch {
            expected: IdentityKind::Reference,
        }),
    }
}

/// Extract an Atom from a Term.
fn extract_atom(term: &Term) -> Result<Atom, DistError> {
    match term {
        Term::Atom(a) => Ok(a.clone()),
        _ => Err(DistError::IdentityKindMismatch {
            expected: IdentityKind::Atom,
        }),
    }
}

/// Extract a MonitorTarget (Pid or Atom) from a Term.
fn extract_monitor_target(term: &Term) -> Result<MonitorTarget, DistError> {
    match term {
        Term::Pid(p) => Ok(MonitorTarget::Pid(p.clone())),
        Term::Atom(a) => Ok(MonitorTarget::Name(a.clone())),
        _ => Err(DistError::BadFraming {
            reason: "expected Pid or Atom for MonitorTarget in control tuple",
        }),
    }
}

/// Extract a u64 from a Term.
///
/// Used for integer-typed fields in control tuples (unlink id, spawn-reply
/// flags). OTP encodes large u64 values as `SMALL_BIG_EXT` little-endian
/// digits; small values fit in `SmallInteger` or `Integer`.
fn extract_u64(term: &Term) -> Result<u64, DistError> {
    match term {
        Term::SmallInteger(v) => Ok(*v as u64),
        Term::Integer(v) => {
            if *v >= 0 {
                Ok(*v as u64)
            } else {
                Err(DistError::BadFraming {
                    reason: "value is a negative integer",
                })
            }
        }
        Term::BigInt(b) => {
            use erly_etf::Sign;
            if b.sign == Sign::Negative {
                return Err(DistError::BadFraming {
                    reason: "value is a negative bigint",
                });
            }
            if b.digits.len() > 8 {
                return Err(DistError::BadFraming {
                    reason: "value bigint exceeds u64 range",
                });
            }
            // digits are little-endian base-256.
            let mut val: u64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                val |= (byte as u64) << (i * 8);
            }
            Ok(val)
        }
        _ => Err(DistError::BadFraming {
            reason: "value is not a small integer or integer or small big",
        }),
    }
}

/// Extract the least-significant byte of a non-negative integer term.
///
/// OTP documents that the Flags field of `DOP_ALTACT_SIG_SEND` "may be a
/// bignum of arbitrary size; only the least significant byte is meaningful"
/// (dist.c:2602). Negative values are a protocol error.
fn extract_flag_byte(term: &Term) -> Result<u8, DistError> {
    match term {
        Term::SmallInteger(v) => Ok(*v),
        Term::Integer(v) => {
            if *v >= 0 {
                Ok((*v & 0xff) as u8)
            } else {
                Err(DistError::BadFraming {
                    reason: "ALTACT_SIG_SEND Flags is a negative integer",
                })
            }
        }
        Term::BigInt(b) => {
            use erly_etf::Sign;
            if b.sign == Sign::Negative {
                return Err(DistError::BadFraming {
                    reason: "ALTACT_SIG_SEND Flags is a negative bignum",
                });
            }
            // digits are little-endian base-256; LSB is digits[0].
            Ok(b.digits.first().copied().unwrap_or(0))
        }
        _ => Err(DistError::BadFraming {
            reason: "ALTACT_SIG_SEND Flags is not an integer",
        }),
    }
}

/// Decode the optional payload term from the remainder after the control tuple.
///
/// When `has_version_prefix` is true the payload is prefixed with ETF version
/// magic (131) which is stripped before decoding.  The native OTP 'D'
/// atom-cache path omits the version byte (per the OTP ETF spec); the 'p'
/// pass-through path includes it.
///
/// When `attab` is non-empty, uses the resolving decoder to expand
/// `ATOM_CACHE_REF` bytes (including inside compound terms) inline.
///
/// The decoded term need not consume the whole remainder: OTP's shared
/// decoder likewise decodes one term and advances its cursor without an
/// extent check (`erts_decode_dist_ext`, `external.c:1273-1309`), so bytes
/// left over inside the length-delimited frame are ignored rather than
/// treated as a framing violation.
fn decode_payload(
    remainder: &[u8],
    attab: &[erly_symbols::Atom],
    has_version_prefix: bool,
) -> Result<Term, DistError> {
    if remainder.is_empty() {
        return Err(DistError::BadFraming {
            reason: "expected payload after control tuple but remainder is empty",
        });
    }
    let term_bytes: &[u8] = if has_version_prefix {
        if remainder[0] != ETF_VERSION {
            return Err(DistError::BadFraming {
                reason: "expected ETF version byte (131) before payload term",
            });
        }
        &remainder[1..]
    } else {
        remainder
    };
    let (term, _) = if attab.is_empty() {
        decode_term(term_bytes).map_err(|e| DistError::EtfDecode { source: e })?
    } else {
        decode_term_resolving_cache_refs(term_bytes, attab)
            .map_err(|e| DistError::EtfDecode { source: e })?
    };
    Ok(term)
}

/// Check arity and return BadControlTupleArity if it doesn't match.
fn check_arity(op: u8, elements: &[Term], expected: usize) -> Result<(), DistError> {
    if elements.len() != expected {
        return Err(DistError::BadControlTupleArity {
            op,
            expected,
            got: elements.len(),
        });
    }
    Ok(())
}

/// Dispatch on opcode, parsing the control tuple elements into a DistMessage.
///
/// Control-only opcodes (LINK, GROUP_LEADER, EXIT and friends) intentionally
/// leave the post-control-tuple remainder unvalidated: OTP decodes the
/// control tuple and message terms without checking that the frame's byte
/// extent is fully consumed (`erts_decode_dist_ext`,
/// `external.c:1273-1309`), and this decoder matches that contract. Bytes
/// beyond the decoded terms are ignored.
fn dispatch_op(
    op: u8,
    elements: &[Term],
    remainder: &[u8],
    attab: &[erly_symbols::Atom],
    has_version_prefix: bool,
) -> Result<DistEvent, DistError> {
    match op {
        // Op 1: LINK -- {1, FromPid, ToPid}
        1 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            Ok(DistEvent::Message(Box::new(DistMessage::Link { from, to })))
        }

        // Op 2: SEND -- {2, Unused, ToPid} + payload
        // Op 12: SEND_TT -- {12, Unused, ToPid, Token} + payload
        //
        // elements[1] is the Unused sentinel.  OTP's dist.c:2532-2534 asserts
        // (debug-only) that this position is `am_Empty` (the empty atom `''`).
        // We surface non-am_Empty values as a typed error to catch protocol
        // drift early -- silently accepting an unexpected shape here is the
        // fabrication antipattern.
        //
        // REG_SEND (ops 6/16) is deliberately excluded: dist.c:2472 documents
        // that the cookie position in REG_SEND is intentionally not validated.
        2 | 12 => {
            let expected_arity = if op == 2 { 3 } else { 4 };
            check_arity(op, elements, expected_arity)?;
            // Validate that elements[1] is am_Empty (the empty atom '').
            match &elements[1] {
                Term::Atom(a) if a.as_str() == "" => {}
                other => {
                    return Err(DistError::SendUnusedNotEmpty {
                        op,
                        got: describe_term(other),
                    });
                }
            }
            let to = extract_pid(&elements[2])?;
            let trace_token = if op == 12 {
                Some(elements[3].clone())
            } else {
                None
            };
            let message = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::Send {
                to,
                message,
                trace_token,
            })))
        }

        // Op 3: EXIT -- {3, FromPid, ToPid, Reason}
        // Op 13: EXIT_TT -- {13, FromPid, ToPid, TraceToken, Reason}
        // Per erl_dist_protocol.md: the _TT form inserts TraceToken BEFORE
        // Reason (not after), unlike most other _TT opcodes which append.
        3 | 13 => {
            let expected_arity = if op == 3 { 4 } else { 5 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let (trace_token, reason) = if op == 13 {
                (Some(elements[3].clone()), elements[4].clone())
            } else {
                (None, elements[3].clone())
            };
            Ok(DistEvent::Message(Box::new(DistMessage::Exit {
                from,
                to,
                reason,
                trace_token,
            })))
        }

        // Op 6: REG_SEND -- {6, FromPid, Unused, ToName} + payload
        // Op 16: REG_SEND_TT -- {16, FromPid, Unused, ToName, Token} + payload
        //
        // elements[2] is the Unused (cookie) position.  Unlike SEND (ops 2/12),
        // this field is intentionally NOT validated: OTP dist.c:2472 explicitly
        // documents "There is intentionally no testing of the cookie" here.
        // We follow OTP's lead and leave it unvalidated.
        6 | 16 => {
            let expected_arity = if op == 6 { 4 } else { 5 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            // elements[2] is Unused (cookie); intentionally not validated per dist.c:2472.
            let to_name = extract_atom(&elements[3])?;
            let trace_token = if op == 16 {
                Some(elements[4].clone())
            } else {
                None
            };
            let message = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::RegSend {
                from,
                to_name,
                message,
                trace_token,
            })))
        }

        // Op 7: GROUP_LEADER -- {7, FromPid, ToPid}
        7 => {
            check_arity(op, elements, 3)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            Ok(DistEvent::Message(Box::new(DistMessage::GroupLeader {
                from,
                to,
            })))
        }

        // Op 8: EXIT2 -- {8, FromPid, ToPid, Reason}
        // Op 18: EXIT2_TT -- {18, FromPid, ToPid, TraceToken, Reason}
        // Per erl_dist_protocol.md: the _TT form inserts TraceToken BEFORE
        // Reason (not after), unlike most other _TT opcodes which append.
        8 | 18 => {
            let expected_arity = if op == 8 { 4 } else { 5 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let (trace_token, reason) = if op == 18 {
                (Some(elements[3].clone()), elements[4].clone())
            } else {
                (None, elements[3].clone())
            };
            Ok(DistEvent::Message(Box::new(DistMessage::Exit2 {
                from,
                to,
                reason,
                trace_token,
            })))
        }

        // Op 19: MONITOR_P -- {19, FromPid, ToProc, Ref}
        19 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_monitor_target(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            Ok(DistEvent::Message(Box::new(DistMessage::MonitorP {
                from,
                to,
                ref_,
            })))
        }

        // Op 20: DEMONITOR_P -- {20, FromPid, ToProc, Ref}
        20 => {
            check_arity(op, elements, 4)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_monitor_target(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            Ok(DistEvent::Message(Box::new(DistMessage::DemonitorP {
                from,
                to,
                ref_,
            })))
        }

        // Op 21: MONITOR_P_EXIT -- {21, FromProc, ToPid, Ref, Reason}
        21 => {
            check_arity(op, elements, 5)?;
            let from = extract_monitor_target(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            let reason = elements[4].clone();
            Ok(DistEvent::Message(Box::new(DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            })))
        }

        // Op 22: SEND_SENDER -- {22, FromPid, ToPid} + payload
        // Op 23: SEND_SENDER_TT -- {23, FromPid, ToPid, Token} + payload
        22 | 23 => {
            let expected_arity = if op == 22 { 3 } else { 4 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let trace_token = if op == 23 {
                Some(elements[3].clone())
            } else {
                None
            };
            let message = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::SendSender {
                from,
                to,
                message,
                trace_token,
            })))
        }

        // Op 24: PAYLOAD_EXIT -- {24, FromPid, ToPid} + reason payload
        // Op 25: PAYLOAD_EXIT_TT -- {25, FromPid, ToPid, Token} + reason payload
        24 | 25 => {
            let expected_arity = if op == 24 { 3 } else { 4 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let trace_token = if op == 25 {
                Some(elements[3].clone())
            } else {
                None
            };
            let reason = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::PayloadExit {
                from,
                to,
                reason,
                trace_token,
            })))
        }

        // Op 26: PAYLOAD_EXIT2 -- {26, FromPid, ToPid} + reason payload
        // Op 27: PAYLOAD_EXIT2_TT -- {27, FromPid, ToPid, Token} + reason payload
        26 | 27 => {
            let expected_arity = if op == 26 { 3 } else { 4 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let trace_token = if op == 27 {
                Some(elements[3].clone())
            } else {
                None
            };
            let reason = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::PayloadExit2 {
                from,
                to,
                reason,
                trace_token,
            })))
        }

        // Op 28: PAYLOAD_MONITOR_P_EXIT -- {28, FromProc, ToPid, Ref} + reason payload
        28 => {
            check_arity(op, elements, 4)?;
            let from = extract_monitor_target(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let ref_ = extract_ref(&elements[3])?;
            let reason = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(
                DistMessage::PayloadMonitorPExit {
                    from,
                    to,
                    ref_,
                    reason,
                },
            )))
        }

        // Op 29: SPAWN_REQUEST -- {29, Ref, From, GL, {Mod, Fun, Arity}, Opts} + ArgList
        // Op 30: SPAWN_REQUEST_TT -- same + Token in the control tuple
        // Reference: erts/emulator/beam/dist.c spawn-request receive path.
        29 | 30 => {
            let expected_arity = if op == 29 { 6 } else { 7 };
            check_arity(op, elements, expected_arity)?;
            let request_id = extract_ref(&elements[1])?;
            let from = extract_pid(&elements[2])?;
            let group_leader = extract_pid(&elements[3])?;
            // Element 4 is {Mod, Fun, Arity} tuple.
            let (module, function, arity) = extract_mfa(&elements[4])?;
            let options = decode_spawn_opts(&elements[5]);
            let trace_token = if op == 30 {
                Some(elements[6].clone())
            } else {
                None
            };
            let arg_list = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::SpawnRequest {
                request_id,
                from,
                group_leader,
                module,
                function,
                arity,
                arg_list,
                options,
                trace_token,
            })))
        }

        // Op 31: SPAWN_REPLY -- {31, Ref, To, Flags, Result} (no payload)
        // Op 32: SPAWN_REPLY_TT -- {32, Ref, To, Flags, Result, Token} (no payload)
        // Reference: erts/emulator/beam/dist.c spawn-reply receive path.
        31 | 32 => {
            let expected_arity = if op == 31 { 5 } else { 6 };
            check_arity(op, elements, expected_arity)?;
            let request_id = extract_ref(&elements[1])?;
            let to = extract_pid(&elements[2])?;
            let raw_flags = extract_u64(&elements[3])?;
            let flags = SpawnReplyFlags::from_raw(raw_flags);
            let result = match &elements[4] {
                Term::Pid(p) => SpawnResult::Spawned(p.clone()),
                Term::Atom(a) => SpawnResult::Error(a.clone()),
                _ => {
                    return Err(DistError::BadFraming {
                        reason: "SpawnReply result must be Pid or Atom",
                    });
                }
            };
            let trace_token = if op == 32 {
                Some(elements[5].clone())
            } else {
                None
            };
            Ok(DistEvent::Message(Box::new(DistMessage::SpawnReply {
                request_id,
                to,
                flags,
                result,
                trace_token,
            })))
        }

        // Op 33: ALIAS_SEND -- {33, FromPid, AliasRef} + payload
        // Op 34: ALIAS_SEND_TT -- {34, FromPid, AliasRef, Token} + payload
        // Reference: erts/emulator/beam/dist.c:1675-1681 (emit) and
        // dist.c:2555-2576 (receive).
        33 | 34 => {
            let expected_arity = if op == 33 { 3 } else { 4 };
            check_arity(op, elements, expected_arity)?;
            let from = extract_pid(&elements[1])?;
            let alias = extract_ref(&elements[2])?;
            let trace_token = if op == 34 {
                Some(elements[3].clone())
            } else {
                None
            };
            let message = decode_payload(remainder, attab, has_version_prefix)?;
            Ok(DistEvent::Message(Box::new(DistMessage::AliasSend {
                from,
                alias,
                message,
                trace_token,
            })))
        }

        // Op 35: UNLINK_ID -- {35, Id, FromPid, ToPid}
        35 => {
            check_arity(op, elements, 4)?;
            let id = extract_u64(&elements[1])?;
            let from = extract_pid(&elements[2])?;
            let to = extract_pid(&elements[3])?;
            Ok(DistEvent::Message(Box::new(DistMessage::UnlinkId {
                id,
                from,
                to,
            })))
        }

        // Op 36: UNLINK_ID_ACK -- {36, Id, FromPid, ToPid}
        36 => {
            check_arity(op, elements, 4)?;
            let id = extract_u64(&elements[1])?;
            let from = extract_pid(&elements[2])?;
            let to = extract_pid(&elements[3])?;
            Ok(DistEvent::Message(Box::new(DistMessage::UnlinkIdAck {
                id,
                from,
                to,
            })))
        }

        // Op 37: ALTACT_SIG_SEND
        // Wire shape: {37, Flags, From, To} (4-tuple) or
        //             {37, Flags, From, To, Token} (5-tuple when TOKEN flag set).
        // Followed by a payload term (message or exit reason).
        //
        // OTP explicitly notes the tuple may be extended in future versions,
        // so we require >= 4 elements rather than an exact arity.
        // Reference: erts/emulator/beam/dist.c:2579 (decode), dist.c:1646 (encode),
        // dist.h:182 (op), dist.h:188-192 (flag bits).
        37 => {
            if elements.len() < 4 {
                return Err(DistError::BadFraming {
                    reason: "ALTACT_SIG_SEND control tuple has fewer than 4 elements",
                });
            }
            let flags = extract_flag_byte(&elements[1])?;
            let from = extract_pid(&elements[2])?;

            // Flag bit definitions (low byte):
            //   0x01 PRIO  -- priority message
            //   0x02 TOKEN -- trace token present (5-tuple)
            //   0x04 ALIAS -- To is a reference (process alias)
            //   0x08 NAME  -- To is an atom (registered name)
            //   0x10 EXIT  -- exit signal (payload is exit reason)
            let flag_alias = flags & 0x04 != 0;
            let flag_name = flags & 0x08 != 0;
            let flag_token = flags & 0x02 != 0;
            let is_exit = flags & 0x10 != 0;
            let prio = flags & 0x01 != 0;

            // ALIAS and NAME are mutually exclusive; OTP does `goto invalid_message`
            // if both are set (dist.c:2649-2651). Surface a typed error per
            // resilience rules: do NOT coerce or fabricate.
            if flag_alias && flag_name {
                return Err(DistError::BadFraming {
                    reason: "ALTACT_SIG_SEND has both ALIAS and NAME flags set (invalid per OTP)",
                });
            }

            let to = if flag_alias {
                AltactTarget::Alias(extract_ref(&elements[3])?)
            } else if flag_name {
                AltactTarget::Name(extract_atom(&elements[3])?)
            } else {
                AltactTarget::Pid(extract_pid(&elements[3])?)
            };

            let trace_token = if flag_token {
                if elements.len() < 5 {
                    return Err(DistError::BadFraming {
                        reason: "ALTACT_SIG_SEND TOKEN flag set but control tuple has fewer than 5 elements",
                    });
                }
                Some(elements[4].clone())
            } else {
                None
            };

            let payload = decode_payload(remainder, attab, has_version_prefix)?;

            Ok(DistEvent::Message(Box::new(DistMessage::AltactSigSend {
                from,
                to,
                is_exit,
                prio,
                payload,
                trace_token,
            })))
        }

        // Totally unknown op (not in OTP's enum dop).
        other => Err(DistError::BadOp { op: other }),
    }
}

// ---------------------------------------------------------------------------
// Message encoder (private)
// ---------------------------------------------------------------------------

/// Encode a [`DistMessage`] into a `(control_tuple, Option<payload>)` pair.
///
/// The caller wraps these in the distribution header and length prefix.
fn encode_dist_message(msg: DistMessage) -> (Term, Option<Term>) {
    match msg {
        // Op 1: LINK -- {1, FromPid, ToPid}
        DistMessage::Link { from, to } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(1), Term::Pid(from), Term::Pid(to)]);
            (tuple, None)
        }

        // Op 2/12: SEND / SEND_TT -- {op, am_Empty, ToPid[, Token]} + payload
        //
        // OTP uses `am_Empty` (the empty atom `''`) for the Unused sentinel
        // field in DOP_SEND / DOP_SEND_TT.  See dist.c:1692 where OTP sets
        // `sender_id = am_Empty` for the DOP_SEND path.  NIL_EXT (tag 106,
        // the empty list) is the wrong encoding; OTP asserts `tuple[2] ==
        // am_Empty` on receive (dist.c:2534).
        DistMessage::Send {
            to,
            message,
            trace_token,
        } => {
            let am_empty =
                Term::Atom(erly_symbols::Atom::from_utf8(b"").expect("empty atom is valid"));
            let fields = match trace_token {
                Some(token) => vec![Term::SmallInteger(12), am_empty, Term::Pid(to), token],
                None => vec![Term::SmallInteger(2), am_empty, Term::Pid(to)],
            };
            (Term::Tuple(fields), Some(message))
        }

        // Op 3:  EXIT     -- {3,  FromPid, ToPid, Reason}
        // Op 13: EXIT_TT  -- {13, FromPid, ToPid, TraceToken, Reason}
        // Per erl_dist_protocol.md: TraceToken precedes Reason (unlike most
        // other _TT opcodes which append the token).
        DistMessage::Exit {
            from,
            to,
            reason,
            trace_token,
        } => {
            let fields = match trace_token {
                Some(token) => vec![
                    Term::SmallInteger(13),
                    Term::Pid(from),
                    Term::Pid(to),
                    token,
                    reason,
                ],
                None => vec![
                    Term::SmallInteger(3),
                    Term::Pid(from),
                    Term::Pid(to),
                    reason,
                ],
            };
            (Term::Tuple(fields), None)
        }

        // Op 6/16: REG_SEND / REG_SEND_TT -- {op, FromPid, am_Empty, ToName[, Token]} + payload
        //
        // OTP uses `am_Empty` for the Cookie sentinel field in DOP_REG_SEND /
        // DOP_REG_SEND_TT.  See dist.c:1672-1673 `TUPLE4(..., am_Empty, remote)`.
        DistMessage::RegSend {
            from,
            to_name,
            message,
            trace_token,
        } => {
            let am_empty =
                Term::Atom(erly_symbols::Atom::from_utf8(b"").expect("empty atom is valid"));
            let fields = match trace_token {
                Some(token) => vec![
                    Term::SmallInteger(16),
                    Term::Pid(from),
                    am_empty,
                    Term::Atom(to_name),
                    token,
                ],
                None => vec![
                    Term::SmallInteger(6),
                    Term::Pid(from),
                    am_empty,
                    Term::Atom(to_name),
                ],
            };
            (Term::Tuple(fields), Some(message))
        }

        // Op 7: GROUP_LEADER -- {7, FromPid, ToPid}
        DistMessage::GroupLeader { from, to } => {
            let tuple = Term::Tuple(vec![Term::SmallInteger(7), Term::Pid(from), Term::Pid(to)]);
            (tuple, None)
        }

        // Op 8:  EXIT2    -- {8,  FromPid, ToPid, Reason}
        // Op 18: EXIT2_TT -- {18, FromPid, ToPid, TraceToken, Reason}
        // Per erl_dist_protocol.md: TraceToken precedes Reason (unlike most
        // other _TT opcodes which append the token).
        DistMessage::Exit2 {
            from,
            to,
            reason,
            trace_token,
        } => {
            let fields = match trace_token {
                Some(token) => vec![
                    Term::SmallInteger(18),
                    Term::Pid(from),
                    Term::Pid(to),
                    token,
                    reason,
                ],
                None => vec![
                    Term::SmallInteger(8),
                    Term::Pid(from),
                    Term::Pid(to),
                    reason,
                ],
            };
            (Term::Tuple(fields), None)
        }

        // Op 19: MONITOR_P -- {19, FromPid, ToProc, Ref}
        DistMessage::MonitorP { from, to, ref_ } => {
            let to_term = monitor_target_to_term(to);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(19),
                Term::Pid(from),
                to_term,
                Term::Reference(ref_),
            ]);
            (tuple, None)
        }

        // Op 20: DEMONITOR_P -- {20, FromPid, ToProc, Ref}
        DistMessage::DemonitorP { from, to, ref_ } => {
            let to_term = monitor_target_to_term(to);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(20),
                Term::Pid(from),
                to_term,
                Term::Reference(ref_),
            ]);
            (tuple, None)
        }

        // Op 21: MONITOR_P_EXIT -- {21, FromProc, ToPid, Ref, Reason}
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from_term = monitor_target_to_term(from);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(21),
                from_term,
                Term::Pid(to),
                Term::Reference(ref_),
                reason,
            ]);
            (tuple, None)
        }

        // Op 22/23: SEND_SENDER / SEND_SENDER_TT -- {op, FromPid, ToPid[, Token]} + payload
        DistMessage::SendSender {
            from,
            to,
            message,
            trace_token,
        } => {
            let op = if trace_token.is_some() { 23u8 } else { 22u8 };
            let mut fields = vec![Term::SmallInteger(op), Term::Pid(from), Term::Pid(to)];
            if let Some(token) = trace_token {
                fields.push(token);
            }
            (Term::Tuple(fields), Some(message))
        }

        // Op 24/25: PAYLOAD_EXIT / PAYLOAD_EXIT_TT -- {op, FromPid, ToPid[, Token]} + reason
        DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        } => {
            let op = if trace_token.is_some() { 25u8 } else { 24u8 };
            let mut fields = vec![Term::SmallInteger(op), Term::Pid(from), Term::Pid(to)];
            if let Some(token) = trace_token {
                fields.push(token);
            }
            (Term::Tuple(fields), Some(reason))
        }

        // Op 26/27: PAYLOAD_EXIT2 / PAYLOAD_EXIT2_TT -- {op, FromPid, ToPid[, Token]} + reason
        DistMessage::PayloadExit2 {
            from,
            to,
            reason,
            trace_token,
        } => {
            let op = if trace_token.is_some() { 27u8 } else { 26u8 };
            let mut fields = vec![Term::SmallInteger(op), Term::Pid(from), Term::Pid(to)];
            if let Some(token) = trace_token {
                fields.push(token);
            }
            (Term::Tuple(fields), Some(reason))
        }

        // Op 28: PAYLOAD_MONITOR_P_EXIT -- {28, FromProc, ToPid, Ref} + reason payload
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from_term = monitor_target_to_term(from);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(28),
                from_term,
                Term::Pid(to),
                Term::Reference(ref_),
            ]);
            (tuple, Some(reason))
        }

        // Op 33/34: ALIAS_SEND / ALIAS_SEND_TT -- {op, FromPid, AliasRef[, Token]} + payload
        DistMessage::AliasSend {
            from,
            alias,
            message,
            trace_token,
        } => {
            let fields = match trace_token {
                Some(token) => vec![
                    Term::SmallInteger(34),
                    Term::Pid(from),
                    Term::Reference(alias),
                    token,
                ],
                None => vec![
                    Term::SmallInteger(33),
                    Term::Pid(from),
                    Term::Reference(alias),
                ],
            };
            (Term::Tuple(fields), Some(message))
        }

        // Op 29/30: SPAWN_REQUEST / SPAWN_REQUEST_TT
        // {29, Ref, From, GL, {Mod, Fun, Arity}, Opts} + ArgList
        // {30, ...same..., Token} + ArgList
        DistMessage::SpawnRequest {
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
            arg_list,
            options,
            trace_token,
        } => {
            let op = if trace_token.is_some() { 30u8 } else { 29u8 };
            let mfa = Term::Tuple(vec![
                Term::Atom(module),
                Term::Atom(function),
                encode_u64_as_term(arity as u64),
            ]);
            let opts_list = encode_spawn_opts(options);
            let mut fields = vec![
                Term::SmallInteger(op),
                Term::Reference(request_id),
                Term::Pid(from),
                Term::Pid(group_leader),
                mfa,
                opts_list,
            ];
            if let Some(token) = trace_token {
                fields.push(token);
            }
            (Term::Tuple(fields), Some(arg_list))
        }

        // Op 31/32: SPAWN_REPLY / SPAWN_REPLY_TT  (no payload)
        // {31, Ref, To, Flags, Result}
        // {32, Ref, To, Flags, Result, Token}
        DistMessage::SpawnReply {
            request_id,
            to,
            flags,
            result,
            trace_token,
        } => {
            let op = if trace_token.is_some() { 32u8 } else { 31u8 };
            let result_term = match result {
                SpawnResult::Spawned(pid) => Term::Pid(pid),
                SpawnResult::Error(atom) => Term::Atom(atom),
            };
            let flags_term = encode_u64_as_term(flags.to_raw());
            let mut fields = vec![
                Term::SmallInteger(op),
                Term::Reference(request_id),
                Term::Pid(to),
                flags_term,
                result_term,
            ];
            if let Some(token) = trace_token {
                fields.push(token);
            }
            (Term::Tuple(fields), None)
        }

        // Op 35: UNLINK_ID -- {35, Id, FromPid, ToPid}
        DistMessage::UnlinkId { id, from, to } => {
            let id_term = encode_u64_as_term(id);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(35),
                id_term,
                Term::Pid(from),
                Term::Pid(to),
            ]);
            (tuple, None)
        }

        // Op 36: UNLINK_ID_ACK -- {36, Id, FromPid, ToPid}
        DistMessage::UnlinkIdAck { id, from, to } => {
            let id_term = encode_u64_as_term(id);
            let tuple = Term::Tuple(vec![
                Term::SmallInteger(36),
                id_term,
                Term::Pid(from),
                Term::Pid(to),
            ]);
            (tuple, None)
        }

        // Op 37: ALTACT_SIG_SEND
        // Wire shape: {37, Flags, From, To} or {37, Flags, From, To, Token}
        // followed by the payload term.
        //
        // Flag bits (low byte):
        //   0x01 PRIO  -- priority message
        //   0x02 TOKEN -- trace token present (5-tuple)
        //   0x04 ALIAS -- To is a reference
        //   0x08 NAME  -- To is an atom
        //   0x10 EXIT  -- exit signal
        DistMessage::AltactSigSend {
            from,
            to,
            is_exit,
            prio,
            payload,
            trace_token,
        } => {
            let mut flags: u8 = 0;
            if prio {
                flags |= 0x01;
            }
            if trace_token.is_some() {
                flags |= 0x02;
            }
            if matches!(to, AltactTarget::Alias(_)) {
                flags |= 0x04;
            }
            if matches!(to, AltactTarget::Name(_)) {
                flags |= 0x08;
            }
            if is_exit {
                flags |= 0x10;
            }

            let to_term = match to {
                AltactTarget::Pid(p) => Term::Pid(p),
                AltactTarget::Alias(r) => Term::Reference(r),
                AltactTarget::Name(a) => Term::Atom(a),
            };

            let mut fields = vec![
                Term::SmallInteger(37),
                Term::SmallInteger(flags),
                Term::Pid(from),
                to_term,
            ];
            if let Some(token) = trace_token {
                fields.push(token);
            }
            (Term::Tuple(fields), Some(payload))
        }
    }
}

fn term_contains_native_record(term: &Term) -> bool {
    if matches!(term, Term::NativeRecord(_)) {
        return true;
    }
    if native_record_scan_leaf(term) {
        return false;
    }

    let Some(mut active) = begin_native_record_scan(term) else {
        return false;
    };
    let mut parents = Vec::new();

    loop {
        if let Some(child) = active.next_child() {
            if matches!(child, Term::NativeRecord(_)) {
                return true;
            }
            if !native_record_scan_leaf(child)
                && let Some(child_frame) = begin_native_record_scan(child)
            {
                parents.push(active);
                active = child_frame;
            }
        } else if let Some(parent) = parents.pop() {
            active = parent;
        } else {
            return false;
        }
    }
}

enum NativeRecordScanFrame<'a> {
    Tuple {
        elements: &'a [Term],
        next: usize,
    },
    List {
        elements: &'a [Term],
        tail: &'a Term,
        next: usize,
        tail_visited: bool,
    },
    Map {
        pairs: &'a [(Term, Term)],
        next: usize,
        visit_value: bool,
    },
    NewFun {
        free_vars: &'a [Term],
        next: usize,
    },
}

impl<'a> NativeRecordScanFrame<'a> {
    fn next_child(&mut self) -> Option<&'a Term> {
        match self {
            Self::Tuple { elements, next } => {
                let child = elements.get(*next)?;
                *next += 1;
                Some(child)
            }
            Self::List {
                elements,
                tail,
                next,
                tail_visited,
            } => {
                if let Some(child) = elements.get(*next) {
                    *next += 1;
                    return Some(child);
                }
                if !*tail_visited {
                    *tail_visited = true;
                    return Some(*tail);
                }
                None
            }
            Self::Map {
                pairs,
                next,
                visit_value,
            } => {
                let pair = pairs.get(*next)?;
                if *visit_value {
                    *visit_value = false;
                    *next += 1;
                    Some(&pair.1)
                } else {
                    *visit_value = true;
                    Some(&pair.0)
                }
            }
            Self::NewFun { free_vars, next } => {
                let child = free_vars.get(*next)?;
                *next += 1;
                Some(child)
            }
        }
    }
}

#[inline]
fn native_record_scan_leaf(term: &Term) -> bool {
    !matches!(
        term,
        Term::Tuple(_) | Term::List { .. } | Term::Map(_) | Term::NativeRecord(_) | Term::NewFun(_)
    )
}

fn begin_native_record_scan(term: &Term) -> Option<NativeRecordScanFrame<'_>> {
    // Each frame starts at its first compound child: the leaves before it
    // cannot hold a native record, so the traversal skips them.
    let first_compound = |terms: &[Term]| terms.iter().position(|t| !native_record_scan_leaf(t));
    match term {
        Term::Tuple(elements) => {
            first_compound(elements).map(|next| NativeRecordScanFrame::Tuple { elements, next })
        }
        Term::List { elements, tail } => first_compound(elements)
            .or_else(|| (!native_record_scan_leaf(tail)).then_some(elements.len()))
            .map(|next| NativeRecordScanFrame::List {
                elements,
                tail,
                next,
                tail_visited: false,
            }),
        Term::Map(pairs) => pairs
            .iter()
            .position(|(key, value)| {
                !native_record_scan_leaf(key) || !native_record_scan_leaf(value)
            })
            .map(|next| NativeRecordScanFrame::Map {
                pairs,
                next,
                visit_value: false,
            }),
        Term::NewFun(fun) => {
            first_compound(&fun.free_vars).map(|next| NativeRecordScanFrame::NewFun {
                free_vars: &fun.free_vars,
                next,
            })
        }
        Term::NativeRecord(_) => unreachable!("native records are detected before traversal"),
        _ => unreachable!("leaf terms are handled before compound traversal"),
    }
}

/// Convert a [`MonitorTarget`] to a [`Term`].
fn monitor_target_to_term(target: MonitorTarget) -> Term {
    match target {
        MonitorTarget::Pid(p) => Term::Pid(p),
        MonitorTarget::Name(a) => Term::Atom(a),
    }
}

/// Extract a `{Module, Function, Arity}` MFA tuple from a term.
///
/// Arity is typed as `u32`.  `encode_u64_as_term(arity as u64)` produces
/// `BigInt` for values in `i32::MAX+1..=u32::MAX`, so this decoder handles
/// that shape to keep encode/decode symmetric.
fn extract_mfa(term: &Term) -> Result<(Atom, Atom, u32), DistError> {
    match term {
        Term::Tuple(elems) if elems.len() == 3 => {
            let module = extract_atom(&elems[0])?;
            let function = extract_atom(&elems[1])?;
            let arity = match &elems[2] {
                Term::SmallInteger(v) => *v as u32,
                Term::Integer(v) if *v >= 0 => *v as u32,
                Term::BigInt(b) => {
                    use erly_etf::Sign;
                    if b.sign == Sign::Negative {
                        return Err(DistError::BadFraming {
                            reason: "MFA arity is negative",
                        });
                    }
                    // digits are little-endian base-256; u32 fits in 4 bytes.
                    if b.digits.len() > 4 {
                        return Err(DistError::BadFraming {
                            reason: "MFA arity exceeds u32 range",
                        });
                    }
                    let mut val: u32 = 0;
                    for (i, &byte) in b.digits.iter().enumerate() {
                        val |= (byte as u32) << (i * 8);
                    }
                    val
                }
                _ => {
                    return Err(DistError::BadFraming {
                        reason: "MFA arity is not a non-negative integer",
                    });
                }
            };
            Ok((module, function, arity))
        }
        _ => Err(DistError::BadFraming {
            reason: "MFA field must be a 3-tuple {Module, Function, Arity}",
        }),
    }
}

/// Decode the `Opts` field of a `SPAWN_REQUEST`.
///
/// Infallible. Each element is either a bare atom (`link`, `monitor`) or a
/// 2-tuple `{Key, Value}`; shapes this decoder does not model are preserved
/// as `SpawnOption::Other`. Consecutive `LIST_EXT` segments form one proper
/// list when their final tail is `nil`; only a final non-list tail, or an
/// `Opts` field that is not a list at all, is carried on `SpawnOptList`.
///
/// This mirrors where OTP draws the line. `erts_parse_spawn_opts`
/// (`erts/emulator/beam/erl_process.c:12222`) returns `-1` for an option it
/// does not accept and `1` for a non-`nil` tail
/// (`erl_process.c:12425-12427`); the `while (is_list(ap))` loop simply does
/// not run for a non-list `Opts`, so that reaches the same `return 1`.
/// `dist.c:2931-2935` turns every non-zero return into a `spawn_reply`
/// carrying `badopt` and keeps the connection -- `1` being the only positive
/// value the parser can produce, its `if (opts_error > 1) goto
/// invalid_message` guard is unreachable. Failing the decode here would kill
/// a connection OTP keeps alive.
fn decode_spawn_opts(term: &Term) -> SpawnOptList {
    SpawnOptList::from_tail_ref(Vec::new(), term)
}

/// Encode a `SpawnOptList` back into the ETF term the decoder saw.
fn encode_spawn_opts(opts: SpawnOptList) -> Term {
    let (options, improper_tail) = opts.into_parts();
    if options.is_empty() {
        // An improper list with no elements *is* its tail; ETF has no
        // zero-element `LIST_EXT` shape to put one in.
        return improper_tail.unwrap_or(Term::Nil);
    }
    let elements: Vec<Term> = options.into_iter().map(encode_one_spawn_opt).collect();
    Term::List {
        elements,
        tail: Box::new(improper_tail.unwrap_or(Term::Nil)),
    }
}

pub(crate) fn encode_spawn_opts_borrowed(
    opts: &SpawnOptList,
    output: &mut Vec<u8>,
) -> Result<(), std::num::TryFromIntError> {
    let (options, tail) = opts.parts();
    let length = u32::try_from(options.len())?;
    if length != 0 {
        output.push(108); // LIST_EXT
        output.extend_from_slice(&length.to_be_bytes());
        for option in options {
            // The existing serializer owns every recognized option shape.
            // Only those scalar variants are cloned; arbitrary Other graphs
            // stay under their original decoded-message retry owner.
            match option {
                SpawnOption::Other(term) => erly_etf::encode_term(term, output),
                option => erly_etf::encode_term(&encode_one_spawn_opt(option.clone()), output),
            }
        }
    }
    erly_etf::encode_term(tail.unwrap_or(&Term::Nil), output);
    Ok(())
}

fn encode_one_spawn_opt(opt: SpawnOption) -> Term {
    match opt {
        SpawnOption::Link => Term::Atom(Atom::from_utf8(b"link").expect("static")),
        SpawnOption::Monitor => Term::Atom(Atom::from_utf8(b"monitor").expect("static")),
        SpawnOption::Priority(p) => Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"priority").expect("static")),
            Term::Atom(p),
        ]),
        SpawnOption::MaxHeapSize(n) => Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"max_heap_size").expect("static")),
            encode_u64_as_term(n),
        ]),
        SpawnOption::Other(t) => t,
    }
}

// ---------------------------------------------------------------------------
// Adapter trait
// ---------------------------------------------------------------------------

/// Waker handle for interrupting a blocked [`Adapter::poll`] call.
///
/// Returned by [`Adapter::waker`]. Implementors hold a write-end reference
/// (typically an `Arc<OwnedFd>` over an eventfd or socketpair) that can be
/// cheaply cloned across threads.
///
/// # Contract
///
/// - **Idempotent and coalescing**: multiple `wake()` calls before the next
///   `poll` coalesce. Lost wakeups are not allowed; spurious wakeups are.
/// - **Level-triggered**: the underlying pipe / eventfd is level-triggered.
///   A `poll` that drains the pipe immediately re-arms on the next wake.
/// - **Drop safety**: `wake()` after the adapter has been dropped silently
///   no-ops. The trait does not surface this as an error.
/// - **Object-safe**: no associated types or generic methods; can be
///   boxed as `Box<dyn AdapterWaker + Send + Sync>` when type erasure is
///   needed across heterogeneous adapter types.
pub trait AdapterWaker: Send + Sync {
    /// Interrupt the next or in-progress `poll` on the corresponding adapter.
    ///
    /// Idempotent: multiple consecutive calls before a `poll` drain have no
    /// additional effect beyond the first. The adapter's `poll` returns
    /// promptly with whatever events arrived concurrently (possibly empty).
    fn wake(&self);
}

/// Synchronous, blocking I/O adapter for the distribution state machine.
///
/// Wraps a live transport (TCP socket, TLS stream, test mock, etc.) and
/// drives the post-handshake [`Connection`] state machine. Concrete
/// implementations live in the optional I/O adapter modules:
/// `crate::blocking::DistConnection` (plaintext TCP) and
/// `crate::blocking::tls::TlsDistConnection` (rustls). Test mocks
/// (e.g. `dreamvm_test_support::otp_harness::mock::MockAdapter`) implement the trait
/// directly so unit tests do not need real sockets.
///
/// # Closure contract
///
/// When an adapter's underlying transport closes (peer EOF, missed-tick
/// timeout, socket I/O error, post-handshake decode failure), the adapter
/// MUST emit [`DistEvent::Closed`] exactly once before returning errors on
/// further `send`/`poll` calls. The companion `Rpc` state machine's
/// `on_event` handles `Closed` by calling `Rpc::on_disconnect()` internally,
/// so generic `drive_pending`-style loops surface the closure as
/// `Status::Unknown` without needing per-adapter closure detection. Adapters
/// that do not honour this contract leak the peer-drop signal into the
/// generic `Adapter(_)` error variant of their callers.
pub trait Adapter {
    /// Errors this adapter can produce.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Concrete waker type for this adapter.
    ///
    /// `Send + Sync + Clone` so callers can hand wakers to other threads
    /// cheaply. The `Clone` bound allows the pool coordinator, worker
    /// thread, and caller code to each hold an independent waker handle
    /// without additional heap allocation (the concrete impl shares the
    /// write-end fd via `Arc`).
    ///
    /// Callers who need type erasure can box manually:
    /// `let boxed: Box<dyn AdapterWaker + Send + Sync> = Box::new(adapter.waker());`
    type Waker: AdapterWaker + Send + Sync + Clone + 'static;

    /// Encode and send a distribution message.
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;

    /// Receive available events, blocking for at most `timeout`.
    fn poll(&mut self, timeout: std::time::Duration) -> Result<Vec<DistEvent>, Self::Error>;

    /// Return a handle that can interrupt the next (or in-progress) `poll`.
    ///
    /// Cheap to call repeatedly; the returned waker is `Clone`. The caller
    /// may hold multiple clones and call `wake()` from any thread.
    fn waker(&self) -> Self::Waker;

    /// The capability flags negotiated for this connection at handshake time.
    ///
    /// Drivers use this protocol fact to enable only capabilities agreed with
    /// the peer. In particular, [`DFlag::Spawn`] gates the `erpc`
    /// (`spawn_request`) family.
    fn negotiated_flags(&self) -> DFlags;
}

/// Encode a `u64` as the canonical ETF integer term.
///
/// OTP uses `SMALL_INTEGER_EXT` for 0-255, `INTEGER_EXT` for i32 range,
/// and `SMALL_BIG_EXT` for larger values. For u64 values that exceed i32
/// range we emit `SMALL_BIG_EXT` with little-endian digits.
fn encode_u64_as_term(v: u64) -> Term {
    if v <= 255 {
        Term::SmallInteger(v as u8)
    } else if v <= i32::MAX as u64 {
        Term::Integer(v as i32)
    } else {
        // Encode as BigInt (SMALL_BIG_EXT), little-endian digits.
        use erly_etf::{BigInt, Sign};
        let mut digits = Vec::with_capacity(8);
        let mut remaining = v;
        while remaining > 0 {
            digits.push((remaining & 0xff) as u8);
            remaining >>= 8;
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}
