#![forbid(unsafe_code)]

//! Streaming Erlang distribution wire engine (`core_dist`).
//!
//! Bridges `erly-dist` (`DFlags`, `NodeDownReason`) and `NodeIdentityTable`
//! (`dreamvm_core_word::erly_bridge`) directly onto `dreamvm_core_heap::etf_wire`
//! (`OutAtomCache`, `InAtomCache`, `DIST_HEADER (68)`, `FragmentFramer`,
//! `FragmentReassembler`, `DetachedEtfSlab`) and `dreamvm_core_actor::PidSlotDirectory`
//! (`SignalEnvelope`, `DetachedTerm`, `ProcessSlab`) with **zero `erly_etf::Term` AST**
//! allocations.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use dreamvm_core_actor::DetachedSeqTraceToken;
use dreamvm_core_actor::kernel::{
    DetachedTerm, PidSlotDirectory, ProcBinVec, ProcessSlab, SignalEnvelope, alloc_kernel_ref_id,
};
use dreamvm_core_heap::etf_wire::{
    CompletedDistFrame, DIST_FRAG_CONT_TAG, DIST_FRAG_HEADER_TAG, DIST_FRAGMENT_SIZE,
    DIST_HEADER_TAG, DetachedEtfSlab, ETF_VERSION_MAGIC, EXT_KIND_PID, EtfContext, EtfDecodeErr,
    EtfDecodeOpts, EtfEncodeErr, EtfEncodeOpts, ExportEntries, FragmentFramer, FragmentReassembler,
    LocalFunEncoder, MAX_ETF_BYTES, RawWordSource, ScalarPair, SharedExportStubMaker,
    TAG_INTEGER_EXT, TAG_LARGE_TUPLE_EXT, TAG_SMALL_INTEGER_EXT, TAG_SMALL_TUPLE_EXT, VmIdentity,
    decode_dist_body_to_detached, encode_etf_v131_with_funs,
};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_heap::region::{BinBacking, TurnRead, alloc_tracked_bin_box};
use dreamvm_core_word::{
    AtomTable, HDR_EXTERNAL_ID, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderSubtag, HeaderWord,
    NodeIdentityTable, NodeSlot, RawWord, SPACE_DETACHED, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS, TAG_OVERFLOW, TAG_TUPLE,
};
use erly_dist::{DFlag, DFlags, NodeDownReason};
use erly_symbols::NodeName;

use crate::stream_decode::{PreFilterDecision, StreamCompletedFrame, StreamFragTable};

// ============================================================================
// OTP Distribution Control Opcodes (`erts/emulator/beam/dist.h`)
// ============================================================================

/// `DOP_LINK` (1): `{1, FromPid, ToPid}`.
pub const DOP_LINK: u8 = 1;
/// `DOP_SEND` (2): `{2, Unused, ToPid}` + payload.
pub const DOP_SEND: u8 = 2;
/// `DOP_EXIT` (3): `{3, FromPid, ToPid, Reason}`.
pub const DOP_EXIT: u8 = 3;
/// `DOP_REG_SEND` (6): `{6, FromPid, Unused, ToName}` + payload.
pub const DOP_REG_SEND: u8 = 6;
/// `DOP_GROUP_LEADER` (7): `{7, LeaderPid, MemberPid}`.
pub const DOP_GROUP_LEADER: u8 = 7;
/// `DOP_EXIT2` (8): `{8, FromPid, ToPid, Reason}`.
pub const DOP_EXIT2: u8 = 8;
/// `DOP_SEND_TT` (12): `{12, Unused, ToPid, Token}` + payload.
pub const DOP_SEND_TT: u8 = 12;
/// `DOP_EXIT_TT` (13): `{13, FromPid, ToPid, TraceToken, Reason}`.
pub const DOP_EXIT_TT: u8 = 13;
/// `DOP_REG_SEND_TT` (16): `{16, FromPid, Unused, ToName, Token}` + payload.
pub const DOP_REG_SEND_TT: u8 = 16;
/// `DOP_EXIT2_TT` (18): `{18, FromPid, ToPid, TraceToken, Reason}`.
pub const DOP_EXIT2_TT: u8 = 18;
/// `DOP_MONITOR_P` (19): `{19, FromPid, ToProc, Ref}`.
pub const DOP_MONITOR_P: u8 = 19;
/// `DOP_DEMONITOR_P` (20): `{20, FromPid, ToProc, Ref}`.
pub const DOP_DEMONITOR_P: u8 = 20;
/// `DOP_MONITOR_P_EXIT` (21): `{21, FromProc, ToPid, Ref, Reason}`.
pub const DOP_MONITOR_P_EXIT: u8 = 21;
/// `DOP_SEND_SENDER` (22): `{22, FromPid, ToPid}` + payload.
pub const DOP_SEND_SENDER: u8 = 22;
/// `DOP_SEND_SENDER_TT` (23): `{23, FromPid, ToPid, Token}` + payload.
pub const DOP_SEND_SENDER_TT: u8 = 23;
/// `DOP_PAYLOAD_EXIT` (24): `{24, FromPid, ToPid}` + payload.
pub const DOP_PAYLOAD_EXIT: u8 = 24;
/// `DOP_PAYLOAD_EXIT_TT` (25): `{25, FromPid, ToPid, Token}` + payload.
pub const DOP_PAYLOAD_EXIT_TT: u8 = 25;
/// `DOP_PAYLOAD_EXIT2` (26): `{26, FromPid, ToPid}` + payload.
pub const DOP_PAYLOAD_EXIT2: u8 = 26;
/// `DOP_PAYLOAD_EXIT2_TT` (27): `{27, FromPid, ToPid, Token}` + payload.
pub const DOP_PAYLOAD_EXIT2_TT: u8 = 27;
/// `DOP_PAYLOAD_MONITOR_P_EXIT` (28): `{28, FromProc, ToPid, Ref}` + payload.
pub const DOP_PAYLOAD_MONITOR_P_EXIT: u8 = 28;
/// `DOP_SPAWN_REQUEST` (29): `{29, ReqRef, FromPid, GroupLeader, {Mod, Fun, Arity}, Opts}` + ArgList.
pub const DOP_SPAWN_REQUEST: u8 = 29;
/// A sequentially traced `DOP_SPAWN_REQUEST_TT`: the requester's token, which has
/// advanced once for the request and once for the argument list, and the request
/// as the receiver traces it, `{spawn_request, Ref, From, GroupLeader, MFA, Opts}`.
#[derive(Clone, Debug)]
pub struct InboundSpawnSeqTrace {
    /// The token the requester sent.
    pub token: DetachedSeqTraceToken,
    /// The traced request message.
    pub request: DetachedTerm,
}

/// `DOP_SPAWN_REQUEST_TT` (30): `{30, ReqRef, FromPid, GroupLeader, {Mod, Fun, Arity}, Opts, Token}` + ArgList.
pub const DOP_SPAWN_REQUEST_TT: u8 = 30;
/// `DOP_SPAWN_REPLY` (31): `{31, ReqRef, ToPid, Flags, Result}`.
pub const DOP_SPAWN_REPLY: u8 = 31;
/// `DOP_SPAWN_REPLY_TT` (32): `{32, ReqRef, ToPid, Flags, Result, Token}`.
pub const DOP_SPAWN_REPLY_TT: u8 = 32;
/// `DOP_ALIAS_SEND` (33): `{33, FromPid, AliasRef}` + payload.
pub const DOP_ALIAS_SEND: u8 = 33;
/// `DOP_ALIAS_SEND_TT` (34): `{34, FromPid, AliasRef, Token}` + payload.
pub const DOP_ALIAS_SEND_TT: u8 = 34;
/// `DOP_UNLINK_ID` (35): `{35, Id, FromPid, ToPid}`.
pub const DOP_UNLINK_ID: u8 = 35;
/// `DOP_UNLINK_ID_ACK` (36): `{36, Id, FromPid, ToPid}`.
pub const DOP_UNLINK_ID_ACK: u8 = 36;
/// `DOP_ALTACT_SIG_SEND` (37): `{37, Flags, FromPid, To[, Token]}` + payload.
pub const DOP_ALTACT_SIG_SEND: u8 = 37;

/// `ALTACT_SIG_SEND` priority bit (`ERTS_DOP_ALTACT_SIG_FLG_PRIO`).
pub const ALTACT_FLG_PRIO: u64 = 0x01;
/// `ALTACT_SIG_SEND` trace token bit (`ERTS_DOP_ALTACT_SIG_FLG_TOKEN`).
pub const ALTACT_FLG_TOKEN: u64 = 0x02;
/// `ALTACT_SIG_SEND` alias target bit (`ERTS_DOP_ALTACT_SIG_FLG_ALIAS`).
pub const ALTACT_FLG_ALIAS: u64 = 0x04;
/// `ALTACT_SIG_SEND` registered-name target bit (`ERTS_DOP_ALTACT_SIG_FLG_NAME`).
pub const ALTACT_FLG_NAME: u64 = 0x08;
/// `ALTACT_SIG_SEND` exit-signal bit (`ERTS_DOP_ALTACT_SIG_FLG_EXIT`).
pub const ALTACT_FLG_EXIT: u64 = 0x10;

/// Default aggregate byte ceiling across all concurrent in-flight `'E'`/`'F'` fragment streams on one peer (`64 MiB`).
pub const DEFAULT_MAX_PEER_FRAG_BYTES: usize = MAX_ETF_BYTES;

// ============================================================================
// Errors, Atom Bundle, Spawn Opts & Event Types
// ============================================================================

/// Pre-interned well-known atom IDs needed by [`CoreDistPeer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreDistAtoms {
    /// `""` (`am_Empty` unused cookie atom in `DOP_SEND` / `DOP_REG_SEND`)
    pub empty: u32,
    /// `"DOWN"`
    pub down: u32,
    /// `"process"`
    pub process: u32,
    /// `"ok"`
    pub ok: u32,
    /// `"error"`
    pub error: u32,
    /// `"badopt"`
    pub badopt: u32,
    /// `"noproc"`
    pub noproc: u32,
    /// `"noconnection"`
    pub noconnection: u32,
    /// `"normal"`
    pub normal: u32,
    /// `"kill"`
    pub kill: u32,
    /// `"link"`
    pub link: u32,
    /// `"monitor"`
    pub monitor: u32,
    /// `"priority"`
    pub priority: u32,
    /// `"max_heap_size"`
    pub max_heap_size: u32,
    /// `"spawn_reply"`
    pub spawn_reply: u32,
    /// `"low"`
    pub low: u32,
    /// `"high"`
    pub high: u32,
    /// `"max"`
    pub max: u32,
    /// `"badarg"`
    pub badarg: u32,
}

impl CoreDistAtoms {
    /// Interns all control-message atoms once in `atoms`.
    pub fn new(atoms: &AtomTable) -> Self {
        Self {
            empty: atoms.intern(""),
            down: atoms.intern("DOWN"),
            process: atoms.intern("process"),
            ok: atoms.intern("ok"),
            error: atoms.intern("error"),
            badopt: atoms.intern("badopt"),
            noproc: atoms.intern("noproc"),
            noconnection: atoms.intern("noconnection"),
            normal: atoms.intern("normal"),
            kill: atoms.intern("kill"),
            link: atoms.intern("link"),
            monitor: atoms.intern("monitor"),
            priority: atoms.intern("priority"),
            max_heap_size: atoms.intern("max_heap_size"),
            spawn_reply: atoms.intern("spawn_reply"),
            low: atoms.intern("low"),
            high: atoms.intern("high"),
            max: atoms.intern("max"),
            badarg: atoms.intern("badarg"),
        }
    }
}

/// Errors returned by [`CoreDistPeer`] encoding, framing, validation, and routing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreDistErr {
    /// ETF wire encoding failure.
    Encode(EtfEncodeErr),
    /// ETF wire decoding or fragment framing failure.
    Decode(EtfDecodeErr),
    /// Malformed control tuple arity, opcode, or identity field.
    InvalidControlTuple(&'static str),
    /// Unsupported distribution opcode.
    UnsupportedOpcode(u8),
    /// Required capability `DFlag` was not negotiated with the peer.
    MissingCapability(DFlag),
    /// Connection-bound source pid belonged to a different node than the peer.
    PeerSourceMismatch {
        /// Expected peer node name.
        expected: String,
        /// Actual node name found on wire.
        actual: String,
    },
    /// Unknown remote node slot in `NodeIdentityTable`.
    UnknownNodeSlot(u32),
    /// Local pid/ref expected by a control opcode was foreign or stale.
    NonLocalTarget,
}

impl core::fmt::Display for CoreDistErr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Encode(e) => write!(f, "distribution ETF encode error: {e:?}"),
            Self::Decode(e) => write!(f, "distribution ETF decode error: {e:?}"),
            Self::InvalidControlTuple(msg) => {
                write!(f, "invalid distribution control tuple: {msg}")
            }
            Self::UnsupportedOpcode(op) => write!(f, "unsupported distribution opcode {op}"),
            Self::MissingCapability(flag) => {
                write!(f, "peer lacks required capability flag {flag:?}")
            }
            Self::PeerSourceMismatch { expected, actual } => {
                write!(f, "peer source mismatch: expected {expected}, got {actual}")
            }
            Self::UnknownNodeSlot(slot) => write!(f, "unknown NodeSlot {slot}"),
            Self::NonLocalTarget => f.write_str("expected local target identity"),
        }
    }
}

impl std::error::Error for CoreDistErr {}

impl From<EtfEncodeErr> for CoreDistErr {
    fn from(value: EtfEncodeErr) -> Self {
        Self::Encode(value)
    }
}

impl From<EtfDecodeErr> for CoreDistErr {
    fn from(value: EtfDecodeErr) -> Self {
        Self::Decode(value)
    }
}

/// Target of a remote process monitor (`Pid` or `{RegName, PeerNode}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreMonitorTarget {
    /// Monitor a specific remote pid (`HDR_EXTERNAL_ID` word pair or `RawWord` on `DetachedEtfSlab`).
    Pid {
        /// `NodeSlot` of the target node.
        node_slot: NodeSlot,
        /// `(serial << 32) | id`.
        packed_id_serial: u64,
    },
    /// Monitor a registered name on the peer node.
    RegisteredName {
        /// Atom ID of the registered name.
        name_atom: u32,
    },
}

/// Remote reference identity carried in `DOP_MONITOR_P` / `DOP_SPAWN_REQUEST` /
/// `DOP_ALIAS_SEND`: up to five 32-bit ids, as OTP pid references (aliases) carry.
///
/// Equality and hashing ignore `len`: missing ids equal zero, as OTP compares
/// references (`erts/emulator/beam/utils.c` `ref_common`). `len` only keeps the
/// wire form the peer sent.
#[derive(Clone, Copy, Debug)]
pub struct RemoteWireRef {
    /// `NodeSlot` of the originating remote node.
    pub node_slot: NodeSlot,
    /// The reference ids `[id0, ..]`, zero beyond `len`.
    pub ids: [u32; 5],
    /// How many ids the reference carries on the wire (`1..=5`).
    pub len: u8,
}

impl RemoteWireRef {
    /// A three-id reference, the form OTP gives ordinary references.
    #[must_use]
    pub const fn new3(node_slot: NodeSlot, ids: [u32; 3]) -> Self {
        Self {
            node_slot,
            ids: [ids[0], ids[1], ids[2], 0, 0],
            len: 3,
        }
    }

    /// Reads an external reference object (header first) in either heap layout.
    #[must_use]
    pub fn from_words(words: &[RawWord]) -> Option<Self> {
        let (node_slot, ids, len) = dreamvm_core_word::erly_bridge::external_ref_parts(words)?;
        Some(Self {
            node_slot,
            ids,
            len: len as u8,
        })
    }
}

impl PartialEq for RemoteWireRef {
    fn eq(&self, other: &Self) -> bool {
        self.node_slot == other.node_slot && self.ids == other.ids
    }
}

impl Eq for RemoteWireRef {}

impl core::hash::Hash for RemoteWireRef {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.node_slot.hash(state);
        self.ids.hash(state);
    }
}

/// Decoded spawn options parsed iteratively from a `DOP_SPAWN_REQUEST` options list (`0` AST).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreSpawnOpts {
    /// Establish an initial link (`link`).
    pub link: bool,
    /// Establish an initial monitor (`monitor`).
    pub monitor: bool,
    /// `{scheduler, N}`; the receiver refuses `N` above its scheduler count with `badopt`.
    pub scheduler: Option<i64>,
    /// `{priority, P}` for the child.
    pub priority: dreamvm_core_actor::ProcessPriority,
    /// `{message_queue_data, off_heap}` for the child.
    pub off_heap_message_queue: bool,
    /// `{min_bin_vheap_size, N}`; `0` takes the system floor.
    pub min_bin_vheap_size: u64,
    /// `{fullsweep_after, N}`, saturating at the setting's limit.
    pub fullsweep_after: Option<u32>,
    /// Improper list tail or an option outside OTP's accepted set -> answer `badopt`
    /// (`erts_parse_spawn_opts`).
    pub badopt: bool,
}

/// Coordinator-visible events emitted while processing inbound frames on [`CoreDistPeer`].
#[derive(Debug)]
pub enum CoreDistEvent {
    /// A message or signal was delivered directly to a local `PidSlot`.
    Delivered {
        /// Distribution opcode that carried the signal.
        opcode: u8,
        /// Target local pid (`IMM_PID_TAG`) if resolved.
        target_pid: Option<RawWord>,
    },
    /// Target process was dead or unregistered; inbound message dropped (or `noproc` synthesized).
    TargetNotFound {
        /// Distribution opcode.
        opcode: u8,
    },
    /// `DOP_SPAWN_REQUEST` (29 / 30) received; arg list is carried zero-AST as a [`DetachedTerm`].
    SpawnRequest {
        /// Originating remote correlation reference.
        request_ref: RemoteWireRef,
        /// Requesting remote pid word (`packed = (serial << 32) | id`, `node_slot`).
        from_slot: NodeSlot,
        /// Packed `(serial << 32) | id` of `from`.
        from_id_serial: u64,
        /// Module atom ID.
        module_atom: u32,
        /// Function atom ID.
        function_atom: u32,
        /// Function arity.
        arity: u8,
        /// Parsed spawn options.
        opts: CoreSpawnOpts,
        /// Decoded argument list (`DetachedTerm`), boxed to keep this rare event small.
        arg_list: Box<DetachedTerm>,
        /// The requester's group leader, which the child runs under.
        group_leader: DetachedTerm,
        /// The requester's token for a `DOP_SPAWN_REQUEST_TT`.
        seq_trace: Option<Box<InboundSpawnSeqTrace>>,
    },
    /// `DOP_SPAWN_REPLY` (31 / 32) received. Delivery is conditional: when the
    /// requester's reply policy (`OutboundSpawnReplyMode`) accepts the
    /// outcome, `{ReplyTag, ReqRef, ok | error, Result}` is enqueued to the
    /// requester, with `ReplyTag` from the policy (default `spawn_reply`).
    SpawnReply {
        /// Request reference word1 (`mon_ref_id`).
        req_ref_id: u64,
        /// Local requester pid.
        to_pid: RawWord,
        /// Reply flags (`bit 0 = link_setup`, `bit 1 = monitor_setup`).
        flags: u64,
        /// Spawned remote pid `(node_slot, packed_id_serial)` or error atom.
        spawned_ok: bool,
    },
    /// `DOP_UNLINK_ID_ACK` (36) settled a pending outbound unlink.
    UnlinkAck {
        /// Unlink sequence identifier.
        unlink_id: u64,
        /// Local pid.
        local_pid: RawWord,
    },
}

/// Summary returned by [`CoreDistPeer::feed_wire_bytes`].
#[derive(Debug, Default)]
pub struct CoreDistPollSummary {
    /// Total wire bytes consumed from the current input slice.
    pub bytes_consumed: usize,
    /// Number of complete frames decoded.
    pub frames_decoded: usize,
    /// Number of keepalive heartbeat ticks (`len == 0`) observed.
    pub ticks_received: u64,
    /// Structured events emitted by non-trivial or coordinator-routed opcodes.
    pub events: Vec<CoreDistEvent>,
}

/// Summary returned by [`CoreDistPeer::on_nodedown`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoreNodeDownReport {
    /// Remote links torn down with `{'EXIT', RemotePid, noconnection}`.
    pub links_notified: usize,
    /// Outbound remote monitors torn down with `{'DOWN', Ref, process, Target, noconnection}`.
    pub monitors_notified: usize,
    /// Inbound remote monitors cleared.
    pub inbound_monitors_cleared: usize,
    /// Reason mapped via `erly_dist::NodeDownReason`.
    pub reason: Option<NodeDownReason>,
}

// ============================================================================
// 0-`sret`, 0-`panic_bounds_check` Hot Control-Tuple Probe
// ============================================================================

/// Zero-`sret`, zero-bounds-panic probe inspecting the control tuple prefix of a `DIST_HEADER` body.
///
/// Returns `ScalarPair { lo: opcode as u64, hi: packed }` where:
/// - `hi & 1 == 1` means valid control tuple header found (`0` = invalid/truncated)
/// - `hi & 2 == 2` means the opcode carries a trailing payload term (`has_payload = true`)
/// - `hi >> 8` carries the tuple arity (`0..=255`, or `>255` for large tuple).
#[inline(never)]
pub fn core_dist_ctrl_opcode_probe(body: &[u8]) -> ScalarPair {
    let Some((&tag, after_tag)) = body.split_first() else {
        return ScalarPair { lo: 0, hi: 0 };
    };
    let (arity, op_bytes) = match tag {
        TAG_SMALL_TUPLE_EXT => {
            let Some((&a, rest)) = after_tag.split_first() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            (u64::from(a), rest)
        }
        TAG_LARGE_TUPLE_EXT => {
            let Some((a_bytes, rest)) = after_tag.split_first_chunk::<4>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            (u64::from(u32::from_be_bytes(*a_bytes)), rest)
        }
        _ => return ScalarPair { lo: 0, hi: 0 },
    };
    if arity == 0 {
        return ScalarPair { lo: 0, hi: 0 };
    }
    let Some((&op_tag, op_val)) = op_bytes.split_first() else {
        return ScalarPair { lo: 0, hi: 0 };
    };
    let opcode: u32 = match op_tag {
        TAG_SMALL_INTEGER_EXT => {
            let Some(&v) = op_val.first() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            u32::from(v)
        }
        TAG_INTEGER_EXT => {
            let Some((v_bytes, _)) = op_val.split_first_chunk::<4>() else {
                return ScalarPair { lo: 0, hi: 0 };
            };
            let signed = i32::from_be_bytes(*v_bytes);
            if signed < 0 {
                return ScalarPair { lo: 0, hi: 0 };
            }
            signed as u32
        }
        _ => return ScalarPair { lo: 0, hi: 0 },
    };
    let has_payload = matches!(
        opcode as u8,
        DOP_SEND
            | DOP_REG_SEND
            | DOP_SEND_TT
            | DOP_REG_SEND_TT
            | DOP_SEND_SENDER
            | DOP_SEND_SENDER_TT
            | DOP_PAYLOAD_EXIT
            | DOP_PAYLOAD_EXIT_TT
            | DOP_PAYLOAD_EXIT2
            | DOP_PAYLOAD_EXIT2_TT
            | DOP_PAYLOAD_MONITOR_P_EXIT
            | DOP_SPAWN_REQUEST
            | DOP_SPAWN_REQUEST_TT
            | DOP_ALIAS_SEND
            | DOP_ALIAS_SEND_TT
            | DOP_ALTACT_SIG_SEND
    );
    let hi = (arity << 8) | (u64::from(has_payload) << 1) | 1;
    ScalarPair {
        lo: u64::from(opcode),
        hi,
    }
}

// ============================================================================
// Outbound 3-Lane Fair Frame Queue (`FairPeerTxQueue` / `PeerTxQueue`)
// ============================================================================

/// Logical sender identity preserving strict per-sender causal FIFO across
/// [`FairPeerTxQueue`]'s 3 lanes while allowing unrelated senders' `<= 64 KiB`
/// messages and signals to interleave between `'E'`/`'F'` fragments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SenderKey {
    /// Unattributed outbound frame (serialized in FIFO order with other `Anonymous` frames).
    #[default]
    Anonymous,
    /// Local process PID (`pid.0`).
    Pid(u64),
    /// Relayed `hub_tier` stream keyed by `(fnv1a64(src_node), sender_key)`.
    Routed {
        /// FNV-1a 64-bit hash of the originating node name.
        src_hash: u64,
        /// Originating sender key on the source node.
        sender_key: u64,
    },
}

/// Canonical alias for [`FairPeerTxQueue`].
pub type PeerTxQueue = FairPeerTxQueue;

/// One length-prefixed wire frame stored as its 4-byte BE header plus owned body
/// so fragmented sends never copy 64 KiB chunks a second time just to prepend the length.
struct WireFrame {
    hdr: [u8; 4],
    body: Vec<u8>,
    sender: SenderKey,
}

impl WireFrame {
    #[inline]
    fn wire_len(&self) -> usize {
        4 + self.body.len()
    }

    fn into_vec(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.wire_len());
        out.extend_from_slice(&self.hdr);
        out.extend_from_slice(&self.body);
        out
    }
}

struct ActiveFragStream {
    sender: SenderKey,
    cont_frames: VecDeque<WireFrame>,
    followups: VecDeque<Vec<WireFrame>>,
}

/// 3-lane fair outbound scheduler for one peer connection:
/// - **Lane 0 (`lane0_urgent`)**: `0x00000000` keepalive ticks.
/// - **Lane 1 (`lane1_small`)**: `<= 64 KiB` control/RPC frames (including `DOP_UNLINK_ID_ACK`,
///   queued on the unlinked process's [`SenderKey::Pid`] so it never overtakes an in-flight
///   multi-fragment `DOP_PAYLOAD_EXIT` from the same sender) and the initial `'E'`
///   (`DIST_FRAG_HEADER`) frame of newly admitted multi-fragment streams, emitted in exact
///   `OutAtomCache` commit order so small frames from other senders interleave ahead of
///   `'F'` continuation fragments (`<= 64 KiB` max head-of-line delay).
/// - **Lane 2 (`lane2_streams`)**: `> 64 KiB` `'F'` (`DIST_FRAG_CONT`) streams scheduled
///   round-robin (`1` fragment per quantum) while holding any follow-up messages from the
///   same [`SenderKey`] in `followups` to preserve 100% per-sender causal FIFO.
#[derive(Default)]
pub struct FairPeerTxQueue {
    lane0_urgent: VecDeque<WireFrame>,
    lane1_small: VecDeque<WireFrame>,
    lane2_streams: VecDeque<ActiveFragStream>,
    total_queued_bytes: usize,
}

impl FairPeerTxQueue {
    /// Creates an empty 3-lane outbound queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total queued length-prefixed wire bytes across all 3 lanes.
    pub fn queued_bytes(&self) -> usize {
        self.total_queued_bytes
    }

    /// Returns `true` when all 3 lanes are empty.
    pub fn is_empty(&self) -> bool {
        self.lane0_urgent.is_empty() && self.lane1_small.is_empty() && self.lane2_streams.is_empty()
    }

    /// Number of active multi-fragment continuation streams in Lane 2.
    #[must_use]
    pub fn active_stream_count(&self) -> usize {
        self.lane2_streams.len()
    }

    /// Returns `true` when `sender` currently has an in-flight multi-fragment stream in Lane 2,
    /// meaning any follow-up non-urgent message from `sender` must queue behind that stream
    /// (and therefore be encoded without mutating `OutAtomCache`).
    #[must_use]
    pub fn has_active_sender_stream(&self, sender: SenderKey) -> bool {
        self.lane2_streams.iter().any(|s| s.sender == sender)
    }

    /// Enqueues an urgent frame body into Lane 0 ahead of ordinary traffic.
    pub fn push_urgent_frame(&mut self, raw_frame_body: &[u8]) {
        let frame = WireFrame {
            hdr: (raw_frame_body.len() as u32).to_be_bytes(),
            body: raw_frame_body.to_vec(),
            sender: SenderKey::Anonymous,
        };
        self.total_queued_bytes = self.total_queued_bytes.saturating_add(frame.wire_len());
        self.lane0_urgent.push_back(frame);
    }

    /// Enqueues a raw 4-byte heartbeat tick (`[0, 0, 0, 0]`) into Lane 0 ahead of ordinary traffic.
    pub fn push_tick(&mut self) {
        self.total_queued_bytes = self.total_queued_bytes.saturating_add(4);
        self.lane0_urgent.push_back(WireFrame {
            hdr: FragmentFramer::encode_heartbeat_tick(),
            body: Vec::new(),
            sender: SenderKey::Anonymous,
        });
    }

    /// Enqueues a single pre-framed body (`[131, 'R'|'H', ...]`) attributed to `sender`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `raw_body.len() > u32::MAX`.
    pub fn push_raw_body_for_sender(
        &mut self,
        raw_body: Vec<u8>,
        urgent: bool,
        sender: SenderKey,
    ) -> Result<(), CoreDistErr> {
        self.push_dist_frames_for_sender(vec![raw_body], urgent, sender)
    }

    /// Enqueues `frames` (unattributed `SenderKey::Anonymous`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if a frame length exceeds `u32::MAX`.
    pub fn push_dist_frames(
        &mut self,
        frames: Vec<Vec<u8>>,
        urgent: bool,
    ) -> Result<(), CoreDistErr> {
        self.push_dist_frames_for_sender(frames, urgent, SenderKey::Anonymous)
    }

    /// Enqueues `frames` attributed to `sender` into the 3-lane scheduler:
    /// - `urgent && frames.len() == 1`: Lane 0 (`lane0_urgent`).
    /// - `sender` already active in Lane 2: appended to that sender's FIFO `followups`.
    /// - `frames.len() == 1`: Lane 1 (`lane1_small`).
    /// - `frames.len() >= 2`: `frames[0]` (`'E'` header) enters `lane1_small` in exact
    ///   `OutAtomCache` commit order, while `frames[1..]` (`'F'` continuations) enter
    ///   `lane2_streams` for `1`-fragment-per-quantum round-robin scheduling.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if a frame length exceeds `u32::MAX`.
    pub fn push_dist_frames_for_sender(
        &mut self,
        frames: Vec<Vec<u8>>,
        urgent: bool,
        sender: SenderKey,
    ) -> Result<(), CoreDistErr> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut wire_frames = Vec::with_capacity(frames.len());
        let mut added_bytes = 0usize;
        for body in frames {
            let len32 = u32::try_from(body.len())
                .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
            let wire = WireFrame {
                hdr: len32.to_be_bytes(),
                body,
                sender,
            };
            added_bytes = added_bytes.saturating_add(wire.wire_len());
            wire_frames.push(wire);
        }
        self.total_queued_bytes = self.total_queued_bytes.saturating_add(added_bytes);

        if urgent && wire_frames.len() == 1 {
            if let Some(w) = wire_frames.pop() {
                self.lane0_urgent.push_back(w);
            }
            return Ok(());
        }

        if let Some(active) = self.lane2_streams.iter_mut().find(|s| s.sender == sender) {
            active.followups.push_back(wire_frames);
            return Ok(());
        }

        self.admit_sender_frames(sender, wire_frames, VecDeque::new());
        Ok(())
    }

    fn admit_sender_frames(
        &mut self,
        sender: SenderKey,
        wire_frames: Vec<WireFrame>,
        mut followups: VecDeque<Vec<WireFrame>>,
    ) {
        let mut iter = wire_frames.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        self.lane1_small.push_back(first);
        let cont: VecDeque<WireFrame> = iter.collect();
        if !cont.is_empty() {
            self.lane2_streams.push_back(ActiveFragStream {
                sender,
                cont_frames: cont,
                followups,
            });
            return;
        }
        while let Some(next_msg) = followups.pop_front() {
            let mut next_iter = next_msg.into_iter();
            let Some(head) = next_iter.next() else {
                continue;
            };
            self.lane1_small.push_back(head);
            let next_cont: VecDeque<WireFrame> = next_iter.collect();
            if !next_cont.is_empty() {
                self.lane2_streams.push_back(ActiveFragStream {
                    sender,
                    cont_frames: next_cont,
                    followups,
                });
                return;
            }
        }
    }

    fn pop_next_internal(&mut self) -> Option<WireFrame> {
        if let Some(urgent) = self.lane0_urgent.pop_front() {
            return Some(urgent);
        }
        if let Some(small) = self.lane1_small.pop_front() {
            return Some(small);
        }
        let mut stream = self.lane2_streams.pop_front()?;
        let frame = stream.cont_frames.pop_front()?;
        if !stream.cont_frames.is_empty() {
            self.lane2_streams.push_back(stream);
        } else if let Some(first_followup) = stream.followups.pop_front() {
            self.admit_sender_frames(stream.sender, first_followup, stream.followups);
        }
        Some(frame)
    }

    /// Pops the next frame as `(be_len_header, body, sender)` without copying the body.
    pub fn pop_next_wire_parts_with_sender(&mut self) -> Option<([u8; 4], Vec<u8>, SenderKey)> {
        let frame = self.pop_next_internal()?;
        self.total_queued_bytes = self.total_queued_bytes.saturating_sub(frame.wire_len());
        Some((frame.hdr, frame.body, frame.sender))
    }

    /// Pops the next frame as `(be_len_header, body)` without copying the body.
    pub fn pop_next_wire_parts(&mut self) -> Option<([u8; 4], Vec<u8>)> {
        let (hdr, body, _) = self.pop_next_wire_parts_with_sender()?;
        Some((hdr, body))
    }

    /// Pops the next length-prefixed wire frame: strict lane priority (lane 0
    /// ticks, then lane 1 small frames, then lane 2), with lane 2 draining its
    /// active fragment streams round-robin.
    pub fn pop_next_wire_frame(&mut self) -> Option<Vec<u8>> {
        let frame = self.pop_next_internal()?;
        self.total_queued_bytes = self.total_queued_bytes.saturating_sub(frame.wire_len());
        Some(frame.into_vec())
    }

    /// Drains all currently queued wire frames in fair 3-lane interleaved order.
    pub fn drain_all_wire_bytes(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.total_queued_bytes);
        while let Some((hdr, body)) = self.pop_next_wire_parts() {
            out.extend_from_slice(&hdr);
            out.extend_from_slice(&body);
        }
        out
    }
}

// ============================================================================
// Per-Peer Relationship Bookkeeping & `CoreDistPeer` Engine
// ============================================================================

#[derive(Clone, Debug)]
struct LocalRemoteMonitor {
    watcher_pid: RawWord,
    mon_ref_id2: u32,
    target: CoreMonitorTarget,
    custom_tag: Option<DetachedTerm>,
}

/// Caller-side reply delivery mode for an outbound `DOP_SPAWN_REQUEST`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboundSpawnReplyMode {
    /// `{reply, yes}` (default): deliver both `ok` and `error` spawn replies.
    Yes,
    /// `{reply, no}`: suppress all `{spawn_reply, ...}` messages.
    No,
    /// `{reply, error_only}`: deliver `{spawn_reply, ..., error, Reason}` only (`erpc:call`).
    ErrorOnly,
    /// `{reply, success_only}`: deliver `{spawn_reply, ..., ok, Pid}` only.
    SuccessOnly,
}

#[derive(Clone, Debug)]
struct PendingOutboundSpawnReq {
    watcher_pid: RawWord,
    reply_mode: OutboundSpawnReplyMode,
    reply_tag: Option<DetachedTerm>,
    monitor_tag: Option<DetachedTerm>,
    /// The watcher ended the request's monitor before the reply named the child
    /// it would watch, so the reply must end it at the peer instead.
    demonitored: bool,
}

#[derive(Clone, Copy, Debug)]
struct DistInboundMonitor {
    remote_ref: RemoteWireRef,
    watcher_id_serial: u64,
    watcher_slot: NodeSlot,
    target_pid: RawWord,
    target_name: Option<u32>,
    local_mon_tag: u64,
}

/// Zero-AST per-peer distribution engine combining `FragmentFramer` (`OutAtomCache`),
/// `FragmentReassembler` (`InAtomCache`), ordered `FairPeerTxQueue`, and remote
/// link/monitor state machines directly over [`PidSlotDirectory`].
pub struct CoreDistPeer {
    /// Local node identity snapshot.
    pub local_id: VmIdentity,
    /// Remote peer node name.
    pub peer_node: String,
    /// Remote peer creation counter.
    pub peer_creation: u32,
    /// Interned `NodeSlot` for `(peer_node, peer_creation)`.
    pub peer_slot: NodeSlot,
    /// Negotiated `erly_dist::DFlags` bitmask.
    pub negotiated_dflags: DFlags,
    /// Pre-interned distribution atom IDs.
    pub atoms_id: CoreDistAtoms,
    /// Single-pass `OutAtomCache` + `64 KiB` `DFLAG_FRAGMENTS` encoder.
    pub framer: FragmentFramer,
    /// Incremental `InAtomCache` + `DFLAG_FRAGMENTS` reassembler (used for `in_cache`, `ticks_received`, and link-fault raw frame extraction).
    pub reassembler: FragmentReassembler,
    /// Chunk-resumable zero-AST `'D'`/`'E'`/`'F'` decoder streaming straight into `SPACE_DETACHED` `DetachedEtfSlab`.
    pub stream_table: StreamFragTable<CoreDistEvent>,
    /// Outbound 3-lane fair wire queue: strict priority lane 0 -> lane 1 ->
    /// lane 2, with lane 2's active fragment streams taking round-robin turns.
    pub tx_queue: FairPeerTxQueue,
    /// Reject unknown atoms on inbound `DIST_HEADER` / payload terms when `true`.
    pub safe_mode: bool,
    /// Emit `NumberOfAtomCacheRefs = 0` on all outbound frames when `true` (used by `hub_tier`
    /// virtual routed peers whose frames may traverse distinct `Core` relays per sender PID).
    pub disable_out_atom_cache: bool,
    /// The VM's export table: a received external fun makes its export stub there, as
    /// OTP's distribution decode does (`erts_export_get_or_make_stub`).
    pub export_stubs: Option<SharedExportStubMaker>,
    /// Aggregate byte ceiling across all concurrent in-flight `'E'`/`'F'` fragment streams on this peer.
    pub max_peer_frag_bytes: usize,
    /// Partial inbound TCP/TLS frame tail buffer.
    rx_tail: Vec<u8>,
    /// Tracked in-flight reassembly bytes per `seq_id` enforcing `max_peer_frag_bytes`.
    inflight_seq_bytes: HashMap<u64, usize>,
    /// Active `(local_pid.0, remote_slot, remote_id_serial)` links with `peer_node`.
    dist_links: Vec<(u64, NodeSlot, u64)>,
    /// Pending outbound `DOP_UNLINK_ID` operations: `(local_pid.0, remote_id_serial) -> unlink_id`.
    pending_unlinks: HashMap<(u64, u64), u64>,
    /// Active outbound monitors created locally targeting `peer_node`: `mon_ref_id -> entry`.
    local_monitors: HashMap<u64, LocalRemoteMonitor>,
    /// Outbound monitors the peer ended (`DOWN` or nodedown) since the owner last
    /// took them with [`Self::take_retired_monitors`].
    retired_monitors: Vec<u64>,
    /// Pending outbound `DOP_SPAWN_REQUEST` caller policies: `req_ref_id -> entry`.
    pending_spawn_reqs: HashMap<u64, PendingOutboundSpawnReq>,
    /// Active inbound monitors created by `peer_node` targeting local processes.
    dist_monitors: Vec<DistInboundMonitor>,
    /// Counter for internal `SignalEnvelope::Monitor` tags assigned to inbound remote monitors.
    next_inbound_mon_tag: u64,
}

impl CoreDistPeer {
    /// Constructs a new distribution peer engine with default `64 KiB` fragment size.
    pub fn new(
        local_id: VmIdentity,
        peer_node: &str,
        peer_creation: u32,
        negotiated_dflags: DFlags,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Self {
        Self::with_fragment_size(
            local_id,
            peer_node,
            peer_creation,
            negotiated_dflags,
            DIST_FRAGMENT_SIZE,
            atoms,
            nodes,
        )
    }

    /// Constructs a peer engine with a custom fragment size (clamped to `>= 256` bytes).
    pub fn with_fragment_size(
        local_id: VmIdentity,
        peer_node: &str,
        peer_creation: u32,
        negotiated_dflags: DFlags,
        fragment_size: usize,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Self {
        let peer_slot = nodes.intern(peer_node, peer_creation);
        let atoms_id = CoreDistAtoms::new(atoms);
        Self {
            local_id,
            peer_node: peer_node.to_owned(),
            peer_creation,
            peer_slot,
            negotiated_dflags,
            atoms_id,
            framer: FragmentFramer::with_fragment_size(fragment_size),
            reassembler: FragmentReassembler::new(),
            stream_table: StreamFragTable::new(DEFAULT_MAX_PEER_FRAG_BYTES),
            tx_queue: FairPeerTxQueue::new(),
            safe_mode: false,
            disable_out_atom_cache: false,
            export_stubs: None,
            max_peer_frag_bytes: DEFAULT_MAX_PEER_FRAG_BYTES,
            rx_tail: Vec::new(),
            inflight_seq_bytes: HashMap::new(),
            dist_links: Vec::new(),
            pending_unlinks: HashMap::new(),
            local_monitors: HashMap::new(),
            retired_monitors: Vec::new(),
            pending_spawn_reqs: HashMap::new(),
            dist_monitors: Vec::new(),
            next_inbound_mon_tag: 1,
        }
    }

    /// Returns total bytes currently buffered across in-flight `'E'`/`'F'` fragment sequences.
    pub fn inflight_fragment_bytes(&self) -> usize {
        self.stream_table
            .inflight_bytes()
            .saturating_add(self.inflight_seq_bytes.values().sum())
    }

    /// Returns total number of active in-flight `'E'`/`'F'` fragment sequences.
    pub fn inflight_fragment_streams(&self) -> usize {
        self.stream_table
            .inflight_count()
            .saturating_add(self.reassembler.inflight_count())
    }

    /// Returns the number of tracked active remote links.
    pub fn active_link_count(&self) -> usize {
        self.dist_links.len()
    }

    /// Returns the number of tracked outbound remote monitors.
    pub fn active_local_monitor_count(&self) -> usize {
        self.local_monitors.len()
    }

    /// Takes the outbound monitors this peer ended on its own (`DOWN`
    /// received, or nodedown) since the last call, for whoever indexes monitors
    /// by reference.
    pub fn take_retired_monitors(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.retired_monitors)
    }

    /// Returns the number of tracked inbound remote monitors.
    pub fn active_inbound_monitor_count(&self) -> usize {
        self.dist_monitors.len()
    }

    /// Immediate `RawWord` naming this peer node as a message sender or monitor
    /// observer; links name the exact remote pid (`RemoteLink`).
    #[inline]
    pub fn peer_link_word(&self, atoms: &AtomTable) -> RawWord {
        RawWord::atom(atoms.intern(&self.peer_node))
    }

    #[inline]
    fn ctx<'a>(&'a self, atoms: &'a AtomTable, nodes: &'a NodeIdentityTable) -> EtfContext<'a> {
        EtfContext {
            atoms,
            nodes,
            local_id: &self.local_id,
            cold_table: None,
        }
    }

    /// Queues a `0x00000000` keepalive tick into Lane 0.
    pub fn queue_heartbeat_tick(&mut self) {
        self.tx_queue.push_tick();
    }

    /// Pops the next frame as `(be_len_header, body, sender)` without copying the body.
    pub fn pop_next_wire_parts_with_sender(&mut self) -> Option<([u8; 4], Vec<u8>, SenderKey)> {
        self.tx_queue.pop_next_wire_parts_with_sender()
    }

    /// Pops the next frame as `(be_len_header, body)` without copying the body.
    pub fn pop_next_wire_parts(&mut self) -> Option<([u8; 4], Vec<u8>)> {
        self.tx_queue.pop_next_wire_parts()
    }

    /// Pops the next length-prefixed wire frame: strict lane priority (lane 0
    /// ticks, then lane 1 small frames, then lane 2), with lane 2 draining its
    /// active fragment streams round-robin.
    pub fn pop_next_wire_frame(&mut self) -> Option<Vec<u8>> {
        self.tx_queue.pop_next_wire_frame()
    }

    /// Drains all currently queued wire bytes in fair interleaved order.
    pub fn drain_wire_bytes(&mut self) -> Vec<u8> {
        self.tx_queue.drain_all_wire_bytes()
    }

    #[inline]
    fn upsert_dist_link(
        &mut self,
        local_pid_raw: u64,
        remote_slot: NodeSlot,
        remote_id_serial: u64,
    ) {
        if let Some(existing) = self
            .dist_links
            .iter_mut()
            .find(|(lp, _, rser)| *lp == local_pid_raw && *rser == remote_id_serial)
        {
            existing.1 = remote_slot;
        } else {
            self.dist_links
                .push((local_pid_raw, remote_slot, remote_id_serial));
        }
    }

    // ========================================================================
    // Outbound Control & Message Encoders (Zero AST!)
    // ========================================================================

    /// Queues `DOP_LINK (1)`: `{1, FromLocalPid, ToRemotePid}` and records the link locally.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF framing or encoding fails.
    pub fn send_dop_link(
        &mut self,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut slab = DetachedEtfSlab::new();
        let remote_w = alloc_external_pid_into_slab(&mut slab, to_slot, remote_id_serial);
        let ctrl = alloc_slab_tuple(
            &mut slab,
            &[
                RawWord::small(i64::from(DOP_LINK)),
                from_local_pid,
                remote_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &slab,
            ctrl,
            false,
            SenderKey::Pid(from_local_pid.0),
            atoms,
            nodes,
        )?;
        self.upsert_dist_link(from_local_pid.0, to_slot, remote_id_serial);
        // `link/1` during an unlink in progress makes the link active again, so the
        // pending unlink's acknowledgement no longer removes it
        // (`erl_proc_sig_queue.c`, `ERTS_SIG_Q_OP_UNLINK_ACK` matches `unlinking`).
        self.pending_unlinks
            .remove(&(from_local_pid.0, remote_id_serial));
        Ok(())
    }

    /// Queues `DOP_LINK (1)` where `to_remote_pid` lives on `remote_src` (`TurnRead` / `DetachedEtfSlab`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `to_remote_pid` is not an external pid or encoding fails.
    pub fn send_dop_link_from_src(
        &mut self,
        from_local_pid: RawWord,
        remote_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let (remote_slot, remote_id_serial) = read_external_pid_parts(remote_src, to_remote_pid)?;
        let mut slab = DetachedEtfSlab::new();
        let remote_w = copy_word_into_slab(remote_src, to_remote_pid, &mut slab)?;
        let ctrl = alloc_slab_tuple(
            &mut slab,
            &[
                RawWord::small(i64::from(DOP_LINK)),
                from_local_pid,
                remote_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &slab,
            ctrl,
            false,
            SenderKey::Pid(from_local_pid.0),
            atoms,
            nodes,
        )?;
        self.upsert_dist_link(from_local_pid.0, remote_slot, remote_id_serial);
        // `link/1` during an unlink in progress makes the link active again, so the
        // pending unlink's acknowledgement no longer removes it
        // (`erl_proc_sig_queue.c`, `ERTS_SIG_Q_OP_UNLINK_ACK` matches `unlinking`).
        self.pending_unlinks
            .remove(&(from_local_pid.0, remote_id_serial));
        Ok(())
    }

    /// Queues `DOP_UNLINK_ID (35)`: `{35, Id, FromLocalPid, ToRemotePid}`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `DFlag::UnlinkId` is missing, `to_remote_pid` is invalid, or encoding fails.
    pub fn send_dop_unlink_id(
        &mut self,
        unlink_id: u64,
        from_local_pid: RawWord,
        remote_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::UnlinkId) {
            return Err(CoreDistErr::MissingCapability(DFlag::UnlinkId));
        }
        let (_, remote_id_serial) = read_external_pid_parts(remote_src, to_remote_pid)?;
        let mut slab = DetachedEtfSlab::new();
        let id_w = alloc_u64_into_slab(&mut slab, unlink_id);
        let remote_w = copy_word_into_slab(remote_src, to_remote_pid, &mut slab)?;
        let ctrl = alloc_slab_tuple(
            &mut slab,
            &[
                RawWord::small(i64::from(DOP_UNLINK_ID)),
                id_w,
                from_local_pid,
                remote_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &slab,
            ctrl,
            false,
            SenderKey::Pid(from_local_pid.0),
            atoms,
            nodes,
        )?;
        self.pending_unlinks
            .insert((from_local_pid.0, remote_id_serial), unlink_id);
        Ok(())
    }

    /// Queues `DOP_UNLINK_ID_ACK (36)` on `SenderKey::Pid(from_local_pid.0)`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if encoding fails.
    pub fn send_dop_unlink_id_ack(
        &mut self,
        unlink_id: u64,
        from_local_pid: RawWord,
        remote_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut slab = DetachedEtfSlab::new();
        let id_w = alloc_u64_into_slab(&mut slab, unlink_id);
        let remote_w = copy_word_into_slab(remote_src, to_remote_pid, &mut slab)?;
        let ctrl = alloc_slab_tuple(
            &mut slab,
            &[
                RawWord::small(i64::from(DOP_UNLINK_ID_ACK)),
                id_w,
                from_local_pid,
                remote_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &slab,
            ctrl,
            false,
            SenderKey::Pid(from_local_pid.0),
            atoms,
            nodes,
        )
    }

    /// Queues `DOP_SEND (2)` or `DOP_SEND_TT (12)` directly from `payload_src` (zero AST;
    /// zero payload copy when the payload is an immediate word, while a boxed
    /// payload is copied into a detached slab for encoding).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_send(
        &mut self,
        payload_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        payload: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let to_w = copy_word_into_slab(payload_src, to_remote_pid, &mut ctrl_slab)?;
        let empty_cookie = RawWord::atom(self.atoms_id.empty);
        let ctrl = if let Some(tok) = trace_token {
            let tok_w = copy_word_into_slab(payload_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SEND_TT)),
                    empty_cookie,
                    to_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[RawWord::small(i64::from(DOP_SEND)), empty_cookie, to_w],
            )
        };
        self.encode_ctrl_and_payload(&ctrl_slab, ctrl, payload_src, payload, atoms, nodes)
    }

    /// Queues `DOP_REG_SEND (6)` or `DOP_REG_SEND_TT (16)` directly from `payload_src`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_reg_send(
        &mut self,
        payload_src: &impl RawWordSource,
        from_local_pid: RawWord,
        to_name_atom: u32,
        payload: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let from_pid = if from_local_pid.is_nil() {
            RawWord::pid(0, 0)
        } else {
            from_local_pid
        };
        let mut ctrl_slab = DetachedEtfSlab::new();
        let empty_cookie = RawWord::atom(self.atoms_id.empty);
        let ctrl = if let Some(tok) = trace_token {
            let tok_w = copy_word_into_slab(payload_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_REG_SEND_TT)),
                    from_pid,
                    empty_cookie,
                    RawWord::atom(to_name_atom),
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_REG_SEND)),
                    from_pid,
                    empty_cookie,
                    RawWord::atom(to_name_atom),
                ],
            )
        };
        self.encode_ctrl_and_payload_for_sender(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_pid.0),
            payload_src,
            payload,
            atoms,
            nodes,
        )
    }

    /// [`TurnRead`] variant of [`Self::send_dop_reg_send`] that encodes
    /// `payload_read` in place on the merged-view paths of the shared
    /// `encode_ctrl_and_turn_read` encoder (zero payload copy, no intermediate
    /// payload slab); a payload read that misses those conditions, such as one
    /// with both `SPACE_YOUNG` and `SPACE_DETACHED` populated, falls back to
    /// copying the control and payload into a fresh slab.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_reg_send_turn_read(
        &mut self,
        payload_read: &TurnRead<'_, '_>,
        from_local_pid: RawWord,
        to_name_atom: u32,
        payload: RawWord,
        trace_token: Option<(&TurnRead<'_, '_>, RawWord)>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let from_pid = if from_local_pid.is_nil() {
            RawWord::pid(0, 0)
        } else {
            from_local_pid
        };
        let mut ctrl_slab = DetachedEtfSlab::new();
        let empty_cookie = RawWord::atom(self.atoms_id.empty);
        let ctrl = if let Some((tok_src, tok)) = trace_token {
            let tok_w = copy_word_into_slab(tok_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_REG_SEND_TT)),
                    from_pid,
                    empty_cookie,
                    RawWord::atom(to_name_atom),
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_REG_SEND)),
                    from_pid,
                    empty_cookie,
                    RawWord::atom(to_name_atom),
                ],
            )
        };
        self.encode_ctrl_and_turn_read(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_pid.0),
            payload_read,
            payload,
            atoms,
            nodes,
        )
    }

    /// Queues `DOP_GROUP_LEADER (7)`: `{7, LeaderPid, MemberPid}` for
    /// `erlang:group_leader(Leader, MemberOnPeer)`. The sender key keeps it in
    /// order with every other signal `from_local_pid` sends the peer.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_group_leader_turn_read(
        &mut self,
        from_local_pid: RawWord,
        leader_read: &TurnRead<'_, '_>,
        leader: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let leader_w = copy_word_into_slab(leader_read, leader, &mut ctrl_slab)?;
        let member_w = alloc_external_pid_into_slab(&mut ctrl_slab, to_slot, remote_id_serial);
        let ctrl = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::small(i64::from(DOP_GROUP_LEADER)),
                leader_w,
                member_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &ctrl_slab,
            ctrl,
            false,
            SenderKey::Pid(from_local_pid.0),
            atoms,
            nodes,
        )
    }

    /// Queues `DOP_EXIT (3)` / `DOP_EXIT_TT (13)` or `DOP_PAYLOAD_EXIT (24)` / `25`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_exit(
        &mut self,
        from_local_pid: RawWord,
        remote_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        trace_token: Option<(&TurnRead<'_, '_>, RawWord)>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let from_local_pid = copy_word_into_slab(remote_src, from_local_pid, &mut ctrl_slab)?;
        let to_w = copy_word_into_slab(remote_src, to_remote_pid, &mut ctrl_slab)?;
        let sender = from_local_pid
            .as_pid()
            .map_or(SenderKey::Anonymous, |_| SenderKey::Pid(from_local_pid.0));
        if self.negotiated_dflags.contains(DFlag::ExitPayload) {
            let ctrl = if let Some((tok_src, tok)) = trace_token {
                let tok_w = copy_word_into_slab(tok_src, tok, &mut ctrl_slab)?;
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_PAYLOAD_EXIT_TT)),
                        from_local_pid,
                        to_w,
                        tok_w,
                    ],
                )
            } else {
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_PAYLOAD_EXIT)),
                        from_local_pid,
                        to_w,
                    ],
                )
            };
            self.encode_ctrl_and_payload_for_sender(
                &ctrl_slab, ctrl, sender, reason_src, reason, atoms, nodes,
            )
        } else {
            let reason_w = copy_word_into_slab(reason_src, reason, &mut ctrl_slab)?;
            let ctrl = if let Some((tok_src, tok)) = trace_token {
                let tok_w = copy_word_into_slab(tok_src, tok, &mut ctrl_slab)?;
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_EXIT_TT)),
                        from_local_pid,
                        to_w,
                        tok_w,
                        reason_w,
                    ],
                )
            } else {
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_EXIT)),
                        from_local_pid,
                        to_w,
                        reason_w,
                    ],
                )
            };
            self.encode_ctrl_only_for_sender(&ctrl_slab, ctrl, false, sender, atoms, nodes)
        }
    }

    /// Queues `DOP_EXIT2 (8)` or `DOP_PAYLOAD_EXIT2 (26)` when `DFlag::ExitPayload` is set.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_exit2(
        &mut self,
        from_local_pid: RawWord,
        remote_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        self.send_dop_exit2_traced(
            from_local_pid,
            remote_src,
            to_remote_pid,
            reason_src,
            reason,
            None,
            atoms,
            nodes,
        )
    }

    /// Queues `DOP_EXIT2 (8)` / `DOP_EXIT2_TT (18)` or `DOP_PAYLOAD_EXIT2 (26)` / `27`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_exit2_traced(
        &mut self,
        from_local_pid: RawWord,
        remote_src: &impl RawWordSource,
        to_remote_pid: RawWord,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let to_w = copy_word_into_slab(remote_src, to_remote_pid, &mut ctrl_slab)?;
        let sender = SenderKey::Pid(from_local_pid.0);
        if self.negotiated_dflags.contains(DFlag::ExitPayload) {
            let ctrl = if let Some(tok) = trace_token {
                let tok_w = copy_word_into_slab(reason_src, tok, &mut ctrl_slab)?;
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_PAYLOAD_EXIT2_TT)),
                        from_local_pid,
                        to_w,
                        tok_w,
                    ],
                )
            } else {
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_PAYLOAD_EXIT2)),
                        from_local_pid,
                        to_w,
                    ],
                )
            };
            self.encode_ctrl_and_payload_for_sender(
                &ctrl_slab, ctrl, sender, reason_src, reason, atoms, nodes,
            )
        } else {
            let reason_w = copy_word_into_slab(reason_src, reason, &mut ctrl_slab)?;
            let ctrl = if let Some(tok) = trace_token {
                let tok_w = copy_word_into_slab(reason_src, tok, &mut ctrl_slab)?;
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_EXIT2_TT)),
                        from_local_pid,
                        to_w,
                        tok_w,
                        reason_w,
                    ],
                )
            } else {
                alloc_slab_tuple(
                    &mut ctrl_slab,
                    &[
                        RawWord::small(i64::from(DOP_EXIT2)),
                        from_local_pid,
                        to_w,
                        reason_w,
                    ],
                )
            };
            self.encode_ctrl_only_for_sender(&ctrl_slab, ctrl, false, sender, atoms, nodes)
        }
    }

    /// Queues `DOP_MONITOR_P (19)`: `{19, WatcherLocalPid, TargetProc, LocalRef(mon_ref_id)}`
    /// and registers the outbound monitor for `nodedown` cleanup. Its `'DOWN'`
    /// message starts with `custom_tag` when one is given (`monitor/3`'s `{tag, Tag}`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_monitor_p(
        &mut self,
        watcher_local_pid: RawWord,
        target: CoreMonitorTarget,
        mon_ref_id: u64,
        custom_tag: Option<DetachedTerm>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let target_w = alloc_monitor_target_into_slab(&mut ctrl_slab, target);
        let ref_w = alloc_local_ref_into_slab(&mut ctrl_slab, mon_ref_id);
        let ctrl = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::small(i64::from(DOP_MONITOR_P)),
                watcher_local_pid,
                target_w,
                ref_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &ctrl_slab,
            ctrl,
            false,
            SenderKey::Pid(watcher_local_pid.0),
            atoms,
            nodes,
        )?;
        self.local_monitors.insert(
            mon_ref_id,
            LocalRemoteMonitor {
                watcher_pid: watcher_local_pid,
                mon_ref_id2: 0,
                target,
                custom_tag,
            },
        );
        Ok(())
    }

    /// Queues `DOP_DEMONITOR_P (20)` and removes `mon_ref_id` from `local_monitors`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_demonitor_p(
        &mut self,
        watcher_local_pid: RawWord,
        target: CoreMonitorTarget,
        mon_ref_id: u64,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let target_w = alloc_monitor_target_into_slab(&mut ctrl_slab, target);
        let ref_w = alloc_local_ref_into_slab(&mut ctrl_slab, mon_ref_id);
        let ctrl = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::small(i64::from(DOP_DEMONITOR_P)),
                watcher_local_pid,
                target_w,
                ref_w,
            ],
        );
        self.encode_ctrl_only_for_sender(
            &ctrl_slab,
            ctrl,
            false,
            SenderKey::Pid(watcher_local_pid.0),
            atoms,
            nodes,
        )?;
        self.local_monitors.remove(&mon_ref_id);
        Ok(())
    }

    /// Whether a link or an inbound monitor of `local_pid` is recorded with this
    /// peer, so that its exit has something to publish.
    pub(crate) fn has_exit_relations(&self, local_pid: RawWord) -> bool {
        self.dist_links.iter().any(|&(lp, _, _)| lp == local_pid.0)
            || self.dist_monitors.iter().any(|m| m.target_pid == local_pid)
    }

    /// Holds an inbound monitor of `target_pid` whose reference cannot be encoded, so
    /// that publishing the process's exit fails for it.
    #[cfg(test)]
    pub(crate) fn hold_unencodable_monitor(&mut self, target_pid: RawWord) {
        self.dist_monitors.push(DistInboundMonitor {
            remote_ref: RemoteWireRef {
                node_slot: self.peer_slot,
                ids: [1, 2, 3, 0, 0],
                len: 9,
            },
            watcher_id_serial: 5,
            watcher_slot: self.peer_slot,
            target_pid,
            target_name: None,
            local_mon_tag: 1,
        });
    }

    /// Queues `DOP_DEMONITOR_P (20)` for the outbound monitor `mon_ref_id` on
    /// the target this peer recorded for it: a remote spawn's monitor names its
    /// process only here. A spawn request still awaiting its reply has no target
    /// yet, so the reply ends the monitor when it names the child. A monitor that
    /// is not recorded (never created, or already ended) sends nothing.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_demonitor_ref(
        &mut self,
        watcher_local_pid: RawWord,
        mon_ref_id: u64,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let Some(target) = self.local_monitors.get(&mon_ref_id).map(|m| m.target) else {
            if let Some(pending) = self.pending_spawn_reqs.get_mut(&mon_ref_id) {
                pending.demonitored = true;
            }
            return Ok(());
        };
        self.send_dop_demonitor_p(watcher_local_pid, target, mon_ref_id, atoms, nodes)
    }

    /// Queues `DOP_MONITOR_P_EXIT (21)` (or `DOP_PAYLOAD_MONITOR_P_EXIT (28)` if negotiated),
    /// defaulting causal sender attribution to `from_proc` when `from_proc` is a local PID.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if the reference exceeds 5 words or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_monitor_p_exit(
        &mut self,
        from_proc: RawWord,
        watcher_slot: NodeSlot,
        watcher_id_serial: u64,
        remote_ref: RemoteWireRef,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let sender = from_proc
            .as_pid()
            .map_or(SenderKey::Anonymous, |_| SenderKey::Pid(from_proc.0));
        self.send_dop_monitor_p_exit_for_sender(
            from_proc,
            watcher_slot,
            watcher_id_serial,
            remote_ref,
            sender,
            reason_src,
            reason,
            atoms,
            nodes,
        )
    }

    /// Queues `DOP_MONITOR_P_EXIT (21)` (or `DOP_PAYLOAD_MONITOR_P_EXIT (28)` if negotiated)
    /// under an explicit causal `sender` key so `'DOWN'` frames from `{RegName, Node}`-monitored
    /// processes wait behind any in-flight `'F'` fragments sent by the dying PID.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if the reference exceeds 5 words or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_monitor_p_exit_for_sender(
        &mut self,
        from_proc: RawWord,
        watcher_slot: NodeSlot,
        watcher_id_serial: u64,
        remote_ref: RemoteWireRef,
        sender: SenderKey,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let from_proc = copy_word_into_slab(reason_src, from_proc, &mut ctrl_slab)?;
        let watcher_w =
            alloc_external_pid_into_slab(&mut ctrl_slab, watcher_slot, watcher_id_serial);
        let ref_w = alloc_external_ref_into_slab(&mut ctrl_slab, remote_ref)?;
        if self.negotiated_dflags.contains(DFlag::ExitPayload) {
            let ctrl = alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_PAYLOAD_MONITOR_P_EXIT)),
                    from_proc,
                    watcher_w,
                    ref_w,
                ],
            );
            self.encode_ctrl_and_payload_for_sender(
                &ctrl_slab, ctrl, sender, reason_src, reason, atoms, nodes,
            )
        } else {
            let reason_w = copy_word_into_slab(reason_src, reason, &mut ctrl_slab)?;
            let ctrl = alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_MONITOR_P_EXIT)),
                    from_proc,
                    watcher_w,
                    ref_w,
                    reason_w,
                ],
            );
            self.encode_ctrl_only_for_sender(&ctrl_slab, ctrl, false, sender, atoms, nodes)
        }
    }

    /// Queues `DOP_SPAWN_REQUEST (29)` or `DOP_SPAWN_REQUEST_TT (30)` (`DFLAG_SPAWN`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `DFlag::Spawn` is missing or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_spawn_request(
        &mut self,
        req_ref_id: u64,
        from_local_pid: RawWord,
        gl_src: &impl RawWordSource,
        group_leader: RawWord,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        opts_src: &impl RawWordSource,
        opts_list: RawWord,
        args_src: &impl RawWordSource,
        arg_list: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::Spawn) {
            return Err(CoreDistErr::MissingCapability(DFlag::Spawn));
        }
        let mut ctrl_slab = DetachedEtfSlab::new();
        let ref_w = alloc_local_ref_into_slab(&mut ctrl_slab, req_ref_id);
        let gl_w = copy_word_into_slab(gl_src, group_leader, &mut ctrl_slab)?;
        let mfa_w = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::atom(mod_atom),
                RawWord::atom(fun_atom),
                RawWord::small(i64::from(arity)),
            ],
        );
        let opts_w = copy_word_into_slab(opts_src, opts_list, &mut ctrl_slab)?;
        let ctrl = if let Some(tok) = trace_token {
            let tok_w = copy_word_into_slab(opts_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SPAWN_REQUEST_TT)),
                    ref_w,
                    from_local_pid,
                    gl_w,
                    mfa_w,
                    opts_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SPAWN_REQUEST)),
                    ref_w,
                    from_local_pid,
                    gl_w,
                    mfa_w,
                    opts_w,
                ],
            )
        };
        self.encode_ctrl_and_payload_for_sender(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_local_pid.0),
            args_src,
            arg_list,
            atoms,
            nodes,
        )
    }

    /// Zero-copy [`TurnRead`] variant of [`Self::send_dop_spawn_request`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `DFlag::Spawn` is missing or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_spawn_request_turn_read(
        &mut self,
        req_ref_id: u64,
        from_local_pid: RawWord,
        gl_src: &impl RawWordSource,
        group_leader: RawWord,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        opts_src: &impl RawWordSource,
        opts_list: RawWord,
        args_read: &TurnRead<'_, '_>,
        arg_list: RawWord,
        trace_token: Option<(&TurnRead<'_, '_>, RawWord)>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::Spawn) {
            return Err(CoreDistErr::MissingCapability(DFlag::Spawn));
        }
        let mut ctrl_slab = DetachedEtfSlab::new();
        let ref_w = alloc_local_ref_into_slab(&mut ctrl_slab, req_ref_id);
        let gl_w = copy_word_into_slab(gl_src, group_leader, &mut ctrl_slab)?;
        let mfa_w = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::atom(mod_atom),
                RawWord::atom(fun_atom),
                RawWord::small(i64::from(arity)),
            ],
        );
        let opts_w = copy_word_into_slab(opts_src, opts_list, &mut ctrl_slab)?;
        let ctrl = if let Some((tok_src, tok)) = trace_token {
            let tok_w = copy_word_into_slab(tok_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SPAWN_REQUEST_TT)),
                    ref_w,
                    from_local_pid,
                    gl_w,
                    mfa_w,
                    opts_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SPAWN_REQUEST)),
                    ref_w,
                    from_local_pid,
                    gl_w,
                    mfa_w,
                    opts_w,
                ],
            )
        };
        self.encode_ctrl_and_turn_read(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_local_pid.0),
            args_read,
            arg_list,
            atoms,
            nodes,
        )
    }

    /// Registers caller-local `{reply, ...}`, `{reply_tag, ...}`, and `{monitor, [{tag, ...}]}`
    /// policies for an outbound `DOP_SPAWN_REQUEST`.
    pub fn register_outbound_spawn_policy(
        &mut self,
        req_ref_id: u64,
        watcher_pid: RawWord,
        reply_mode: OutboundSpawnReplyMode,
        reply_tag: Option<DetachedTerm>,
        monitor_tag: Option<DetachedTerm>,
    ) {
        self.pending_spawn_reqs.insert(
            req_ref_id,
            PendingOutboundSpawnReq {
                watcher_pid,
                reply_mode,
                reply_tag,
                monitor_tag,
                demonitored: false,
            },
        );
    }

    /// Allocates an internal inbound monitor tag and records cross-node `link` (`flags & 1 != 0`)
    /// and `monitor` (`flags & 2 != 0`) entries on this peer for a newly spawned local process.
    ///
    /// Returns `Some(local_mon_tag)` when `flags & 2 != 0` so the caller can pass it in
    /// `PendingSpawn::initial_monitor`.
    pub fn register_inbound_spawn_relations(
        &mut self,
        remote_req_ref: RemoteWireRef,
        watcher_slot: NodeSlot,
        watcher_id_serial: u64,
        flags: u64,
        local_pid: RawWord,
    ) -> Option<u64> {
        if (flags & 1) != 0 {
            self.upsert_dist_link(local_pid.0, watcher_slot, watcher_id_serial);
        }
        if (flags & 2) != 0 {
            let mon_tag = self.next_inbound_mon_tag;
            self.next_inbound_mon_tag = self.next_inbound_mon_tag.wrapping_add(1).max(1);
            self.dist_monitors.push(DistInboundMonitor {
                remote_ref: remote_req_ref,
                watcher_id_serial,
                watcher_slot,
                target_pid: local_pid,
                target_name: None,
                local_mon_tag: mon_tag,
            });
            Some(mon_tag)
        } else {
            None
        }
    }

    /// Queues `DOP_SPAWN_REPLY (31)` or `DOP_SPAWN_REPLY_TT (32)` (`DFLAG_SPAWN`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `DFlag::Spawn` is missing or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_spawn_reply(
        &mut self,
        remote_req_ref: RemoteWireRef,
        to_slot: NodeSlot,
        to_id_serial: u64,
        flags: u64,
        result: Result<RawWord, u32>,
        trace_token: Option<&DetachedTerm>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::Spawn) {
            return Err(CoreDistErr::MissingCapability(DFlag::Spawn));
        }
        let mut ctrl_slab = DetachedEtfSlab::new();
        let ref_w = alloc_external_ref_into_slab(&mut ctrl_slab, remote_req_ref)?;
        let to_w = alloc_external_pid_into_slab(&mut ctrl_slab, to_slot, to_id_serial);
        let flags_w = alloc_u64_into_slab(&mut ctrl_slab, flags);
        let res_w = match result {
            Ok(pid) => pid,
            Err(err_atom) => RawWord::atom(err_atom),
        };
        let mut fields = vec![
            RawWord::small(i64::from(DOP_SPAWN_REPLY)),
            ref_w,
            to_w,
            flags_w,
            res_w,
        ];
        if let Some(token) = trace_token {
            let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
            let tok = token.materialize_into(&mut owner);
            let tok_w = owner
                .with_turn_read(tok, |read, bw| {
                    copy_word_into_slab(read, bw.raw(), &mut ctrl_slab)
                })
                .ok_or(CoreDistErr::InvalidControlTuple("spawn reply token"))??;
            fields[0] = RawWord::small(i64::from(DOP_SPAWN_REPLY_TT));
            fields.push(tok_w);
        }
        let ctrl = alloc_slab_tuple(&mut ctrl_slab, &fields);
        let sender = match result {
            Ok(pid) => SenderKey::Pid(pid.0),
            Err(_) => SenderKey::Anonymous,
        };
        self.encode_ctrl_only_for_sender(&ctrl_slab, ctrl, false, sender, atoms, nodes)
    }

    /// Queues an exit signal to a remote process alias: `DOP_ALTACT_SIG_SEND (37)`
    /// with the alias and exit flags and the reason as its payload
    /// (`erts_dsig_send_exit2`). A peer without `DFLAG_ALTACT_SIG` cannot take
    /// one, and OTP drops it then, as this does.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_altact_alias_exit(
        &mut self,
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::AltactSig) {
            return Ok(());
        }
        let mut ctrl_slab = DetachedEtfSlab::new();
        let alias_w = alloc_external_ref_into_slab(&mut ctrl_slab, remote_alias_ref)?;
        let flags = ALTACT_FLG_ALIAS | ALTACT_FLG_EXIT;
        let ctrl = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::small(i64::from(DOP_ALTACT_SIG_SEND)),
                RawWord::small(flags as i64),
                from_local_pid,
                alias_w,
            ],
        );
        self.encode_ctrl_and_payload_for_sender(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_local_pid.0),
            reason_src,
            reason,
            atoms,
            nodes,
        )
    }

    /// Zero-copy [`TurnRead`] variant of [`Self::send_dop_altact_alias_exit`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_altact_alias_exit_turn_read(
        &mut self,
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        reason_read: &TurnRead<'_, '_>,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::AltactSig) {
            return Ok(());
        }
        let mut ctrl_slab = DetachedEtfSlab::new();
        let alias_w = alloc_external_ref_into_slab(&mut ctrl_slab, remote_alias_ref)?;
        let flags = ALTACT_FLG_ALIAS | ALTACT_FLG_EXIT;
        let ctrl = alloc_slab_tuple(
            &mut ctrl_slab,
            &[
                RawWord::small(i64::from(DOP_ALTACT_SIG_SEND)),
                RawWord::small(flags as i64),
                from_local_pid,
                alias_w,
            ],
        );
        self.encode_ctrl_and_turn_read(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_local_pid.0),
            reason_read,
            reason,
            atoms,
            nodes,
        )
    }

    /// Zero-copy [`TurnRead`] variant of [`Self::send_dop_exit`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_exit_turn_read(
        &mut self,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        reason_read: &TurnRead<'_, '_>,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let sender = SenderKey::Pid(from_local_pid.0);
        let mut ctrl_slab = DetachedEtfSlab::new();
        let to_w = alloc_external_pid_into_slab(&mut ctrl_slab, to_slot, remote_id_serial);
        if self.negotiated_dflags.contains(DFlag::ExitPayload) {
            let ctrl = alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_PAYLOAD_EXIT)),
                    from_local_pid,
                    to_w,
                ],
            );
            self.encode_ctrl_and_turn_read(
                &ctrl_slab,
                ctrl,
                sender,
                reason_read,
                reason,
                atoms,
                nodes,
            )
        } else {
            let reason_w = copy_word_into_slab(reason_read, reason, &mut ctrl_slab)?;
            let ctrl = alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_EXIT)),
                    from_local_pid,
                    to_w,
                    reason_w,
                ],
            );
            self.encode_ctrl_only_for_sender(&ctrl_slab, ctrl, false, sender, atoms, nodes)
        }
    }

    /// Zero-copy [`TurnRead`] variant of [`Self::send_dop_exit2`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_exit2_turn_read(
        &mut self,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        reason_read: &TurnRead<'_, '_>,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let sender = SenderKey::Pid(from_local_pid.0);
        let mut ctrl_slab = DetachedEtfSlab::new();
        let to_w = alloc_external_pid_into_slab(&mut ctrl_slab, to_slot, remote_id_serial);
        if self.negotiated_dflags.contains(DFlag::ExitPayload) {
            let ctrl = alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_PAYLOAD_EXIT2)),
                    from_local_pid,
                    to_w,
                ],
            );
            self.encode_ctrl_and_turn_read(
                &ctrl_slab,
                ctrl,
                sender,
                reason_read,
                reason,
                atoms,
                nodes,
            )
        } else {
            let reason_w = copy_word_into_slab(reason_read, reason, &mut ctrl_slab)?;
            let ctrl = alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_EXIT2)),
                    from_local_pid,
                    to_w,
                    reason_w,
                ],
            );
            self.encode_ctrl_only_for_sender(&ctrl_slab, ctrl, false, sender, atoms, nodes)
        }
    }

    /// Queues `DOP_ALIAS_SEND (33)` or `DOP_ALIAS_SEND_TT (34)` (`DFLAG_ALIAS`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `DFlag::Alias` is missing or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_alias_send(
        &mut self,
        payload_src: &impl RawWordSource,
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        payload: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::Alias) {
            return Err(CoreDistErr::MissingCapability(DFlag::Alias));
        }
        let from_pid = if from_local_pid.is_nil() {
            RawWord::pid(0, 0)
        } else {
            from_local_pid
        };
        let mut ctrl_slab = DetachedEtfSlab::new();
        let alias_w = alloc_external_ref_into_slab(&mut ctrl_slab, remote_alias_ref)?;
        let ctrl = if let Some(tok) = trace_token {
            let tok_w = copy_word_into_slab(payload_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_ALIAS_SEND_TT)),
                    from_pid,
                    alias_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[RawWord::small(i64::from(DOP_ALIAS_SEND)), from_pid, alias_w],
            )
        };
        self.encode_ctrl_and_payload_for_sender(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_pid.0),
            payload_src,
            payload,
            atoms,
            nodes,
        )
    }

    /// Zero-copy [`TurnRead`] variant of [`Self::send_dop_alias_send`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if `DFlag::Alias` is missing or ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_alias_send_turn_read(
        &mut self,
        payload_read: &TurnRead<'_, '_>,
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        payload: RawWord,
        trace_token: Option<(&TurnRead<'_, '_>, RawWord)>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !self.negotiated_dflags.contains(DFlag::Alias) {
            return Err(CoreDistErr::MissingCapability(DFlag::Alias));
        }
        let from_pid = if from_local_pid.is_nil() {
            RawWord::pid(0, 0)
        } else {
            from_local_pid
        };
        let mut ctrl_slab = DetachedEtfSlab::new();
        let alias_w = alloc_external_ref_into_slab(&mut ctrl_slab, remote_alias_ref)?;
        let ctrl = if let Some((tok_src, tok)) = trace_token {
            let tok_w = copy_word_into_slab(tok_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_ALIAS_SEND_TT)),
                    from_pid,
                    alias_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[RawWord::small(i64::from(DOP_ALIAS_SEND)), from_pid, alias_w],
            )
        };
        self.encode_ctrl_and_turn_read(
            &ctrl_slab,
            ctrl,
            SenderKey::Pid(from_pid.0),
            payload_read,
            payload,
            atoms,
            nodes,
        )
    }

    /// Encodes `ctrl` (+ optional `payload`) as `'D'` or `'E'`/`'F'` frames with
    /// `NumberOfAtomCacheRefs = 0`, leaving `self.framer.out_cache` untouched.
    ///
    /// Used for Lane 0 urgent frames, same-sender follow-ups queued
    /// behind an active Lane 2 stream, and `hub_tier` routed `Worker -> Core -> Worker` frames.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn encode_uncached_dist_frames(
        &mut self,
        src: &impl RawWordSource,
        ctrl: RawWord,
        payload: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<Vec<Vec<u8>>, CoreDistErr> {
        let local_funs = self.framer.local_funs.clone();
        let resolve_fun = local_funs.as_deref().map(|f| f as &dyn LocalFunEncoder);
        let ctrl_v131 = encode_etf_v131_with_funs(
            src,
            ctrl,
            atoms,
            nodes,
            &self.local_id,
            EtfEncodeOpts::default(),
            resolve_fun,
        )?;
        let ctrl_body = ctrl_v131
            .get(1..)
            .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
        let ctrl_len = ctrl_body.len();
        let mut body = Vec::with_capacity(ctrl_len + 64);
        body.extend_from_slice(ctrl_body);
        if let Some(pay) = payload {
            let pay_v131 = encode_etf_v131_with_funs(
                src,
                pay,
                atoms,
                nodes,
                &self.local_id,
                EtfEncodeOpts::default(),
                resolve_fun,
            )?;
            let pay_body = pay_v131
                .get(1..)
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
            body.extend_from_slice(pay_body);
        }

        let frag_size = self.framer.fragment_size;
        if 3usize.saturating_add(body.len()) <= frag_size {
            let mut frame = Vec::with_capacity(3 + body.len());
            frame.push(ETF_VERSION_MAGIC);
            frame.push(DIST_HEADER_TAG);
            frame.push(0); // NumberOfAtomCacheRefs = 0
            frame.extend_from_slice(&body);
            return Ok(vec![frame]);
        }

        let seq_id = self.framer.next_seq_id;
        self.framer.next_seq_id = self.framer.next_seq_id.wrapping_add(1).max(1);
        const FRAG_HDR_OVERHEAD: usize = 18;
        let first_cap = frag_size
            .saturating_sub(FRAG_HDR_OVERHEAD + 1)
            .max(ctrl_len)
            .max(1);
        let cont_cap = frag_size.saturating_sub(FRAG_HDR_OVERHEAD).max(1);
        let first_split = body.len().min(first_cap);
        let (first_body, rest_body) = body
            .split_at_checked(first_split)
            .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
        let cont_count = rest_body.chunks(cont_cap).len();
        let total_frags = 1u64.saturating_add(cont_count as u64);

        let mut frames = Vec::with_capacity(1 + cont_count);
        let mut first_frame = Vec::with_capacity(FRAG_HDR_OVERHEAD + 1 + first_body.len());
        first_frame.push(ETF_VERSION_MAGIC);
        first_frame.push(DIST_FRAG_HEADER_TAG);
        first_frame.extend_from_slice(&seq_id.to_be_bytes());
        first_frame.extend_from_slice(&total_frags.to_be_bytes());
        first_frame.push(0); // NumberOfAtomCacheRefs = 0
        first_frame.extend_from_slice(first_body);
        frames.push(first_frame);

        let mut frag_id = total_frags.saturating_sub(1);
        for chunk in rest_body.chunks(cont_cap) {
            let mut cont = Vec::with_capacity(FRAG_HDR_OVERHEAD + chunk.len());
            cont.push(ETF_VERSION_MAGIC);
            cont.push(DIST_FRAG_CONT_TAG);
            cont.extend_from_slice(&seq_id.to_be_bytes());
            cont.extend_from_slice(&frag_id.to_be_bytes());
            cont.extend_from_slice(chunk);
            frames.push(cont);
            frag_id = frag_id.saturating_sub(1);
        }
        Ok(frames)
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_frames_for_queue(
        &mut self,
        src: &impl RawWordSource,
        ctrl: RawWord,
        payload: Option<RawWord>,
        urgent: bool,
        sender: SenderKey,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let bypass_cache =
            urgent || self.disable_out_atom_cache || self.tx_queue.has_active_sender_stream(sender);
        let frames = if bypass_cache {
            self.encode_uncached_dist_frames(src, ctrl, payload, atoms, nodes)?
        } else {
            let ctx = EtfContext {
                atoms,
                nodes,
                local_id: &self.local_id,
                cold_table: None,
            };
            self.framer
                .encode_dist_frames(src, ctrl, payload, ctx, EtfEncodeOpts::default())?
        };
        self.tx_queue
            .push_dist_frames_for_sender(frames, urgent, sender)
    }

    fn encode_ctrl_only_for_sender(
        &mut self,
        ctrl_slab: &DetachedEtfSlab,
        ctrl: RawWord,
        urgent: bool,
        sender: SenderKey,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        self.encode_frames_for_queue(
            &ctrl_slab.as_turn_read(),
            ctrl,
            None,
            urgent,
            sender,
            atoms,
            nodes,
        )
    }

    fn encode_ctrl_and_payload(
        &mut self,
        ctrl_slab: &DetachedEtfSlab,
        ctrl: RawWord,
        payload_src: &impl RawWordSource,
        payload: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        self.encode_ctrl_and_payload_for_sender(
            ctrl_slab,
            ctrl,
            SenderKey::Anonymous,
            payload_src,
            payload,
            atoms,
            nodes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_ctrl_and_payload_for_sender(
        &mut self,
        ctrl_slab: &DetachedEtfSlab,
        ctrl: RawWord,
        sender: SenderKey,
        payload_src: &impl RawWordSource,
        payload: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !payload.is_direct_ptr() && payload.tag() != TAG_OVERFLOW {
            return self.encode_frames_for_queue(
                &ctrl_slab.as_turn_read(),
                ctrl,
                Some(payload),
                false,
                sender,
                atoms,
                nodes,
            );
        }

        let mut slab = DetachedEtfSlab::new();
        let ctrl_copy = copy_word_into_slab(&ctrl_slab.as_turn_read(), ctrl, &mut slab)?;
        let pay_copy = copy_word_into_slab(payload_src, payload, &mut slab)?;
        self.encode_frames_for_queue(
            &slab.as_turn_read(),
            ctrl_copy,
            Some(pay_copy),
            false,
            sender,
            atoms,
            nodes,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_ctrl_and_turn_read(
        &mut self,
        ctrl_slab: &DetachedEtfSlab,
        ctrl: RawWord,
        sender: SenderKey,
        payload_read: &TurnRead<'_, '_>,
        payload: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        if !payload.is_direct_ptr() && payload.tag() != TAG_OVERFLOW {
            return self.encode_frames_for_queue(
                &ctrl_slab.as_turn_read(),
                ctrl,
                Some(payload),
                false,
                sender,
                atoms,
                nodes,
            );
        }
        if ctrl_slab.bins.slots.is_empty() {
            let young = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0).0);
            let old = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_OLD, 0).0);
            let lit = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_LITERAL, 0).0);
            let det = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0).0);
            if det.is_empty() {
                let merged =
                    TurnRead::new([young, old, lit, &ctrl_slab.words], payload_read.bins());
                return self.encode_frames_for_queue(
                    &merged,
                    ctrl,
                    Some(payload),
                    false,
                    sender,
                    atoms,
                    nodes,
                );
            }
            if young.is_empty()
                && let Some((ctrl_young, ctrl_reloc)) = relocate_ctrl_slab_to_young(ctrl_slab, ctrl)
            {
                let merged = TurnRead::new([&ctrl_young, old, lit, det], payload_read.bins());
                return self.encode_frames_for_queue(
                    &merged,
                    ctrl_reloc,
                    Some(payload),
                    false,
                    sender,
                    atoms,
                    nodes,
                );
            }
        }
        self.encode_ctrl_and_payload_for_sender(
            ctrl_slab,
            ctrl,
            sender,
            payload_read,
            payload,
            atoms,
            nodes,
        )
    }

    /// Encodes `DOP_SEND` directly from a `SPACE_DETACHED` payload `TurnRead`
    /// (such as a `DetachedTerm`) without allocating any intermediate `DetachedEtfSlab`
    /// or copying payload words.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_send_ext_pid_detached(
        &mut self,
        payload_read: &TurnRead<'_, '_>,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        payload: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        self.send_dop_send_ext_pid_detached_from(
            SenderKey::Anonymous,
            payload_read,
            to_slot,
            remote_id_serial,
            payload,
            None,
            atoms,
            nodes,
        )
    }

    /// Sender-attributed `DOP_SEND` / `DOP_SEND_TT` encoder over a
    /// [`TurnRead`] (`DetachedTerm` or `RegionOwner`): the merged-view paths
    /// avoid payload copies, and other shapes fall back to a detached-slab copy.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_send_ext_pid_detached_from(
        &mut self,
        sender: SenderKey,
        payload_read: &TurnRead<'_, '_>,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        payload: RawWord,
        trace_token: Option<(&TurnRead<'_, '_>, RawWord)>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let young = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0).0);
        if trace_token.is_none() && young.is_empty() {
            let ext_hdr = RawWord(
                HeaderWord::new(HeaderSubtag::ExternalId, EXT_KIND_PID, u64::from(to_slot.0)).0,
            );
            let ext_pid_word = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 1);
            let ctrl_young = [
                RawWord::NIL,
                ext_hdr,
                RawWord(remote_id_serial),
                RawWord::tuple_header(3),
                RawWord::small(i64::from(DOP_SEND)),
                RawWord::atom(self.atoms_id.empty),
                ext_pid_word,
            ];
            let ctrl = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 3);
            let old = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_OLD, 0).0);
            let lit = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_LITERAL, 0).0);
            let det = payload_read.space_slice(RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0).0);
            let merged = TurnRead::new([&ctrl_young, old, lit, det], payload_read.bins());
            return self.encode_frames_for_queue(
                &merged,
                ctrl,
                Some(payload),
                false,
                sender,
                atoms,
                nodes,
            );
        }
        let mut ctrl_slab = DetachedEtfSlab::new();
        let to_w = alloc_external_pid_into_slab(&mut ctrl_slab, to_slot, remote_id_serial);
        let empty_cookie = RawWord::atom(self.atoms_id.empty);
        let ctrl = if let Some((tok_src, tok)) = trace_token {
            let tok_w = copy_word_into_slab(tok_src, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SEND_TT)),
                    empty_cookie,
                    to_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[RawWord::small(i64::from(DOP_SEND)), empty_cookie, to_w],
            )
        };
        self.encode_ctrl_and_turn_read(
            &ctrl_slab,
            ctrl,
            sender,
            payload_read,
            payload,
            atoms,
            nodes,
        )
    }

    /// Encodes `DOP_SEND` / `DOP_SEND_TT` with **zero payload copy** when `payload_read` is a
    /// `TurnRead` whose `SPACE_DETACHED` or `SPACE_YOUNG` slice is unused.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    pub fn send_dop_send_turn_read(
        &mut self,
        payload_read: &TurnRead<'_, '_>,
        to_remote_pid: RawWord,
        payload: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        self.send_dop_send_from_turn_read(
            SenderKey::Anonymous,
            payload_read,
            to_remote_pid,
            payload,
            trace_token,
            atoms,
            nodes,
        )
    }

    /// Sender-attributed [`Self::send_dop_send_turn_read`].
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding fails.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dop_send_from_turn_read(
        &mut self,
        sender: SenderKey,
        payload_read: &TurnRead<'_, '_>,
        to_remote_pid: RawWord,
        payload: RawWord,
        trace_token: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ctrl_slab = DetachedEtfSlab::new();
        let to_w = copy_word_into_slab(payload_read, to_remote_pid, &mut ctrl_slab)?;
        let empty_cookie = RawWord::atom(self.atoms_id.empty);
        let ctrl = if let Some(tok) = trace_token {
            let tok_w = copy_word_into_slab(payload_read, tok, &mut ctrl_slab)?;
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[
                    RawWord::small(i64::from(DOP_SEND_TT)),
                    empty_cookie,
                    to_w,
                    tok_w,
                ],
            )
        } else {
            alloc_slab_tuple(
                &mut ctrl_slab,
                &[RawWord::small(i64::from(DOP_SEND)), empty_cookie, to_w],
            )
        };
        self.encode_ctrl_and_turn_read(
            &ctrl_slab,
            ctrl,
            sender,
            payload_read,
            payload,
            atoms,
            nodes,
        )
    }

    // ========================================================================
    // Inbound Wire Pipeline (`StreamFragTable` -> `DetachedEtfSlab` -> `PidSlotDirectory`)
    // ========================================================================

    /// Feeds raw length-prefixed wire bytes, streams `'D'` and `64 KiB` `'E'`/`'F'` fragments
    /// incrementally into `SPACE_DETACHED` `DetachedEtfSlab` (`0` `erly_etf::Term` AST, `0`
    /// `FragmentReassembler` `Vec<u8>` double-buffering, early-drop pre-filtering on unknown
    /// `DOP_REG_SEND` targets and stale-incarnation local PIDs), and delivers [`SignalEnvelope`]s
    /// straight into `dir` (`PidSlotDirectory`).
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if framing, ETF decoding, or control tuple dispatch fails.
    pub fn feed_wire_bytes(
        &mut self,
        bytes: &[u8],
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        dir: &PidSlotDirectory,
    ) -> Result<CoreDistPollSummary, CoreDistErr> {
        let prev_ticks = self.reassembler.ticks_received;
        let max_tail = self
            .max_peer_frag_bytes
            .min(self.reassembler.max_message_bytes)
            .saturating_add(4);
        let mut summary = CoreDistPollSummary::default();

        if self.rx_tail.is_empty() {
            let consumed = self.stream_wire_slice(bytes, atoms, nodes, dir, &mut summary)?;
            if let Some(rem) = bytes.get(consumed..)
                && !rem.is_empty()
            {
                if rem.len() > max_tail {
                    return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
                }
                self.rx_tail.extend_from_slice(rem);
            }
            summary.bytes_consumed = consumed;
        } else {
            // As on the no-tail path, only the incomplete remainder left after
            // draining is bounded, so the limit does not depend on read batching.
            self.rx_tail.extend_from_slice(bytes);
            let combined = core::mem::take(&mut self.rx_tail);
            let consumed = self.stream_wire_slice(&combined, atoms, nodes, dir, &mut summary)?;
            if let Some(rem) = combined.get(consumed..)
                && !rem.is_empty()
            {
                if rem.len() > max_tail {
                    return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
                }
                self.rx_tail.extend_from_slice(rem);
            }
            summary.bytes_consumed = bytes.len();
        }

        summary.ticks_received = self.reassembler.ticks_received.saturating_sub(prev_ticks);
        Ok(summary)
    }

    fn stream_wire_slice(
        &mut self,
        stream: &[u8],
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        dir: &PidSlotDirectory,
        summary: &mut CoreDistPollSummary,
    ) -> Result<usize, CoreDistErr> {
        let max_msg = self
            .max_peer_frag_bytes
            .min(self.reassembler.max_message_bytes);
        self.stream_table.max_peer_frag_bytes = max_msg;
        self.stream_table.max_inflight_streams = self.reassembler.max_inflight_streams;

        let mut pos = 0usize;
        while let Some(rest) = stream.get(pos..) {
            let Some((len_bytes, after_len)) = rest.split_first_chunk::<4>() else {
                break;
            };
            let len = u32::from_be_bytes(*len_bytes) as usize;
            if len > max_msg {
                return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
            }
            if len == 0 {
                self.reassembler.ticks_received += 1;
                pos += 4;
                continue;
            }
            let Some((frame_body, _)) = after_len.split_at_checked(len) else {
                break;
            };
            if let Some(outcome) =
                self.push_single_frame_streaming(frame_body, atoms, nodes, dir)?
            {
                summary.frames_decoded += 1;
                match outcome {
                    StreamCompletedFrame::Decoded {
                        opcode,
                        slab,
                        ctrl_word,
                        payload_word,
                    } => {
                        if let Some(ev) = self.dispatch_decoded_parts(
                            opcode,
                            slab,
                            ctrl_word,
                            payload_word,
                            atoms,
                            nodes,
                            dir,
                        )? {
                            summary.events.push(ev);
                        }
                    }
                    StreamCompletedFrame::Discarded { event } => {
                        if let Some(ev) = event {
                            summary.events.push(ev);
                        }
                    }
                }
            }
            pos += 4 + len;
        }
        Ok(pos)
    }

    fn push_single_frame_streaming(
        &mut self,
        frame_body: &[u8],
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        dir: &PidSlotDirectory,
    ) -> Result<Option<StreamCompletedFrame<CoreDistEvent>>, CoreDistErr> {
        let ctx = EtfContext {
            atoms,
            nodes,
            local_id: &self.local_id,
            cold_table: None,
        };
        let safe = self.safe_mode;
        let export_stubs = self.export_stubs.clone();
        let exports = export_stubs
            .as_deref()
            .map(|make_stub| ExportEntries::MakeStub(make_stub));
        let empty_cookie = RawWord::atom(self.atoms_id.empty);
        let peer_slot = self.peer_slot;
        let peer_node = self.peer_node.as_str();
        let local_node_name = self.local_id.node_name.as_str();
        let pending_unlinks = &self.pending_unlinks;

        self.stream_table.push_dist_frame(
            frame_body,
            &mut self.reassembler.in_cache,
            ctx,
            safe,
            exports,
            opcode_has_payload_checked,
            |slab, opcode, ctrl_word, _has_payload| {
                let elems = read_slab_tuple_elems(slab, ctrl_word)
                    .ok_or(CoreDistErr::InvalidControlTuple("expected control tuple"))?;
                match opcode {
                    DOP_SEND | DOP_SEND_TT | DOP_SEND_SENDER | DOP_SEND_SENDER_TT => {
                        let to_pid = match (opcode, elems) {
                            (DOP_SEND, [_, cookie, to_pid])
                            | (DOP_SEND_TT, [_, cookie, to_pid, _]) => {
                                if *cookie != empty_cookie && *cookie != RawWord::nil() {
                                    return Err(CoreDistErr::InvalidControlTuple(
                                        "DOP_SEND unused cookie must be empty atom",
                                    ));
                                }
                                *to_pid
                            }
                            (DOP_SEND_SENDER, [_, _, to_pid])
                            | (DOP_SEND_SENDER_TT, [_, _, to_pid, _]) => *to_pid,
                            _ => return Err(CoreDistErr::InvalidControlTuple("DOP_SEND arity")),
                        };
                        if is_prev_incarnation_pid_raw(slab, to_pid, nodes, local_node_name) {
                            return Ok(PreFilterDecision::DiscardPayload {
                                event: Some(CoreDistEvent::TargetNotFound { opcode }),
                            });
                        }
                        Ok(PreFilterDecision::DecodePayload)
                    }
                    DOP_REG_SEND | DOP_REG_SEND_TT => {
                        let (name_w, has_tok) = match (opcode, elems) {
                            (DOP_REG_SEND, [_, _, cookie, name_w]) => {
                                if *cookie != empty_cookie && *cookie != RawWord::nil() {
                                    return Err(CoreDistErr::InvalidControlTuple(
                                        "DOP_REG_SEND unused cookie must be empty atom",
                                    ));
                                }
                                (*name_w, false)
                            }
                            (DOP_REG_SEND_TT, [_, _, cookie, name_w, _]) => {
                                if *cookie != empty_cookie && *cookie != RawWord::nil() {
                                    return Err(CoreDistErr::InvalidControlTuple(
                                        "DOP_REG_SEND_TT unused cookie must be empty atom",
                                    ));
                                }
                                (*name_w, true)
                            }
                            _ => {
                                return Err(CoreDistErr::InvalidControlTuple("DOP_REG_SEND arity"));
                            }
                        };
                        let name_atom = name_w
                            .as_atom()
                            .ok_or(CoreDistErr::InvalidControlTuple("DOP_REG_SEND target atom"))?;
                        if !has_tok && dir.whereis_name(name_atom).is_none() {
                            return Ok(PreFilterDecision::DiscardPayload {
                                event: Some(CoreDistEvent::TargetNotFound { opcode }),
                            });
                        }
                        Ok(PreFilterDecision::DecodePayload)
                    }
                    DOP_PAYLOAD_EXIT | DOP_PAYLOAD_EXIT_TT => {
                        let (from_w, to_pid) = match (opcode, elems) {
                            (DOP_PAYLOAD_EXIT, [_, from_w, to_pid])
                            | (DOP_PAYLOAD_EXIT_TT, [_, from_w, to_pid, _]) => (*from_w, *to_pid),
                            _ => return Err(CoreDistErr::InvalidControlTuple("DOP_EXIT arity")),
                        };
                        let (_, from_id_serial) =
                            validate_peer_bound_pid_raw(slab, from_w, peer_slot, peer_node, nodes)?;
                        if pending_unlinks.contains_key(&(to_pid.0, from_id_serial))
                            || is_prev_incarnation_pid_raw(slab, to_pid, nodes, local_node_name)
                        {
                            return Ok(PreFilterDecision::DiscardPayload {
                                event: Some(CoreDistEvent::TargetNotFound { opcode }),
                            });
                        }
                        Ok(PreFilterDecision::DecodePayload)
                    }
                    DOP_PAYLOAD_EXIT2 | DOP_PAYLOAD_EXIT2_TT => {
                        let (from_w, to_pid) = match (opcode, elems) {
                            (DOP_PAYLOAD_EXIT2, [_, from_w, to_pid])
                            | (DOP_PAYLOAD_EXIT2_TT, [_, from_w, to_pid, _]) => (*from_w, *to_pid),
                            _ => return Err(CoreDistErr::InvalidControlTuple("DOP_EXIT2 arity")),
                        };
                        validate_peer_bound_pid_raw(slab, from_w, peer_slot, peer_node, nodes)?;
                        if is_prev_incarnation_pid_raw(slab, to_pid, nodes, local_node_name) {
                            return Ok(PreFilterDecision::DiscardPayload {
                                event: Some(CoreDistEvent::TargetNotFound { opcode }),
                            });
                        }
                        Ok(PreFilterDecision::DecodePayload)
                    }
                    DOP_ALIAS_SEND | DOP_ALIAS_SEND_TT => {
                        let alias_w = match (opcode, elems) {
                            (DOP_ALIAS_SEND, [_, _, a]) | (DOP_ALIAS_SEND_TT, [_, _, a, _]) => *a,
                            _ => {
                                return Err(CoreDistErr::InvalidControlTuple(
                                    "DOP_ALIAS_SEND arity",
                                ));
                            }
                        };
                        if read_slab_local_ref_id(slab, alias_w).is_none() {
                            read_external_ref(slab, alias_w)?;
                            return Ok(PreFilterDecision::DiscardPayload {
                                event: Some(CoreDistEvent::TargetNotFound { opcode }),
                            });
                        }
                        Ok(PreFilterDecision::DecodePayload)
                    }
                    _ => Ok(PreFilterDecision::DecodePayload),
                }
            },
        )
    }

    /// Reassemble length-prefixed distribution wire bytes into [`CompletedDistFrame`]s,
    /// updating `InAtomCache` in wire order while returning `(frames, bytes_consumed, ticks_received)`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if framing or atom-cache headers violate protocol bounds.
    pub fn extract_wire_frames(
        &mut self,
        bytes: &[u8],
        atoms: &AtomTable,
    ) -> Result<(Vec<CompletedDistFrame>, usize, u64), CoreDistErr> {
        let prev_ticks = self.reassembler.ticks_received;
        let max_tail = self.reassembler.max_message_bytes.saturating_add(4);
        // Only the incomplete remainder left after draining is bounded, so the
        // limit does not depend on how the reads batch the bytes.
        let (frames, bytes_consumed) = if self.rx_tail.is_empty() {
            let (completed, consumed) = self.feed_stream_bounded(bytes, atoms)?;
            if let Some(rem) = bytes.get(consumed..)
                && !rem.is_empty()
            {
                if rem.len() > max_tail {
                    return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
                }
                self.rx_tail.extend_from_slice(rem);
            }
            (completed, consumed)
        } else {
            self.rx_tail.extend_from_slice(bytes);
            let combined = core::mem::take(&mut self.rx_tail);
            let (completed, consumed) = self.feed_stream_bounded(&combined, atoms)?;
            if let Some(rem) = combined.get(consumed..)
                && !rem.is_empty()
            {
                if rem.len() > max_tail {
                    return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
                }
                self.rx_tail.extend_from_slice(rem);
            }
            (completed, bytes.len())
        };
        let ticks_received = self.reassembler.ticks_received.saturating_sub(prev_ticks);
        Ok((frames, bytes_consumed, ticks_received))
    }

    /// Decode and deliver one reassembled [`CompletedDistFrame`] into `dir`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF decoding or control tuple validation fails.
    pub fn dispatch_wire_frame(
        &mut self,
        frame: CompletedDistFrame,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        dir: &PidSlotDirectory,
    ) -> Result<Option<CoreDistEvent>, CoreDistErr> {
        self.dispatch_completed_frame(frame, atoms, nodes, dir)
    }

    fn feed_stream_bounded(
        &mut self,
        stream: &[u8],
        atoms: &AtomTable,
    ) -> Result<(Vec<CompletedDistFrame>, usize), CoreDistErr> {
        let mut completed = Vec::new();
        let mut pos = 0usize;
        while let Some(rest) = stream.get(pos..) {
            let Some((len_bytes, after_len)) = rest.split_first_chunk::<4>() else {
                break;
            };
            let len = u32::from_be_bytes(*len_bytes) as usize;
            if len > self.reassembler.max_message_bytes {
                return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
            }
            if len == 0 {
                self.reassembler.ticks_received += 1;
                pos += 4;
                continue;
            }
            let Some((frame_body, _)) = after_len.split_at_checked(len) else {
                break;
            };
            if let Some(msg) = self.push_frame_with_peer_cap(frame_body, atoms)? {
                completed.push(msg);
            }
            pos += 4 + len;
        }
        Ok((completed, pos))
    }

    fn push_frame_with_peer_cap(
        &mut self,
        frame_body: &[u8],
        atoms: &AtomTable,
    ) -> Result<Option<CompletedDistFrame>, CoreDistErr> {
        if let Some((&[ETF_VERSION_MAGIC, tag], rest)) = frame_body.split_first_chunk::<2>() {
            match tag {
                DIST_FRAG_HEADER_TAG => {
                    if let Some((hdr_bytes, after_frag)) = rest.split_first_chunk::<16>()
                        && let Some((seq_b, frag_b)) = hdr_bytes.split_first_chunk::<8>()
                        && let Some((frag_arr, _)) = frag_b.split_first_chunk::<8>()
                    {
                        let seq_id = u64::from_be_bytes(*seq_b);
                        let frag_id = u64::from_be_bytes(*frag_arr);
                        if frag_id > 1 {
                            let cur_total = self.inflight_fragment_bytes();
                            let added = after_frag.len();
                            if cur_total.saturating_add(added) > self.max_peer_frag_bytes {
                                return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
                            }
                            self.reassembler.max_message_bytes = self.max_peer_frag_bytes;
                            let res =
                                self.reassembler
                                    .push_frame(frame_body, atoms, self.safe_mode)?;
                            if res.is_none() {
                                self.inflight_seq_bytes.insert(seq_id, added);
                            }
                            return Ok(res);
                        }
                    }
                }
                DIST_FRAG_CONT_TAG => {
                    if let Some((hdr_bytes, chunk)) = rest.split_first_chunk::<16>()
                        && let Some((seq_b, _)) = hdr_bytes.split_first_chunk::<8>()
                    {
                        let seq_id = u64::from_be_bytes(*seq_b);
                        let cur_total = self.inflight_fragment_bytes();
                        if cur_total.saturating_add(chunk.len()) > self.max_peer_frag_bytes {
                            return Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit));
                        }
                        match self
                            .reassembler
                            .push_frame(frame_body, atoms, self.safe_mode)
                        {
                            Ok(Some(done)) => {
                                self.inflight_seq_bytes.remove(&seq_id);
                                return Ok(Some(done));
                            }
                            Ok(None) => {
                                *self.inflight_seq_bytes.entry(seq_id).or_insert(0) += chunk.len();
                                return Ok(None);
                            }
                            Err(err) => {
                                self.inflight_seq_bytes.remove(&seq_id);
                                return Err(CoreDistErr::Decode(err));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(self
            .reassembler
            .push_frame(frame_body, atoms, self.safe_mode)?)
    }

    fn dispatch_completed_frame(
        &mut self,
        frame: CompletedDistFrame,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        dir: &PidSlotDirectory,
    ) -> Result<Option<CoreDistEvent>, CoreDistErr> {
        let probe = core_dist_ctrl_opcode_probe(&frame.body);
        if (probe.hi & 1) == 0 {
            return Err(CoreDistErr::InvalidControlTuple("missing opcode header"));
        }
        let opcode = probe.lo as u8;
        let has_payload = (probe.hi & 2) != 0;

        let (slab, ctrl_word, payload_word) = decode_dist_body_to_detached(
            &frame.body,
            &frame.attab,
            has_payload,
            self.ctx(atoms, nodes),
            EtfDecodeOpts {
                safe: self.safe_mode,
                ..EtfDecodeOpts::default()
            },
            self.export_stubs
                .as_deref()
                .map(|make_stub| ExportEntries::MakeStub(make_stub)),
        )?;

        self.dispatch_decoded_parts(opcode, slab, ctrl_word, payload_word, atoms, nodes, dir)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_decoded_parts(
        &mut self,
        opcode: u8,
        slab: DetachedEtfSlab,
        ctrl_word: RawWord,
        payload_word: Option<RawWord>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
        dir: &PidSlotDirectory,
    ) -> Result<Option<CoreDistEvent>, CoreDistErr> {
        let elems = read_slab_tuple_elems(&slab, ctrl_word)
            .ok_or(CoreDistErr::InvalidControlTuple("expected control tuple"))?
            .to_vec();

        match opcode {
            DOP_LINK => {
                let [_, from_w, to_pid] = *elems.as_slice() else {
                    return Err(CoreDistErr::InvalidControlTuple("DOP_LINK arity"));
                };
                let (from_slot, from_id_serial) =
                    self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                if self.is_previous_incarnation_pid(&slab, to_pid, nodes) {
                    // An old incarnation of this node: `dist.c` answers `noproc`.
                    let noproc = RawWord::atom(self.atoms_id.noproc);
                    let src = slab.as_turn_read();
                    self.send_dop_exit(to_pid, &src, from_w, &src, noproc, None, atoms, nodes)?;
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                }
                if to_pid.as_pid().is_none() {
                    return Err(CoreDistErr::NonLocalTarget);
                }
                let link_key = (to_pid.0, from_id_serial);
                if self.pending_unlinks.contains_key(&link_key) {
                    // OTP discards a link signal for a link this process is
                    // unlinking (`ERTS_SIG_Q_OP_LINK`, "Already linked or
                    // unlinking"): the acknowledgement still removes it.
                    return Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(to_pid),
                    }));
                }
                self.upsert_dist_link(to_pid.0, from_slot, from_id_serial);
                let delivered = dir.send_signal(
                    to_pid,
                    SignalEnvelope::RemoteLinked {
                        link: remote_link(from_slot, from_id_serial),
                    },
                );
                if !delivered {
                    self.dist_links
                        .retain(|&(lp, _, rser)| (lp, rser) != link_key);
                    self.enqueue_noproc_exit_for_dead_target(
                        to_pid,
                        from_slot,
                        from_id_serial,
                        atoms,
                        nodes,
                    )?;
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                }
                Ok(Some(CoreDistEvent::Delivered {
                    opcode,
                    target_pid: Some(to_pid),
                }))
            }
            DOP_UNLINK_ID => {
                let [_, id_w, from_w, to_pid] = *elems.as_slice() else {
                    return Err(CoreDistErr::InvalidControlTuple("DOP_UNLINK_ID arity"));
                };
                let unlink_id = read_slab_u64(&slab, id_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("unlink_id"))?;
                let (from_slot, from_id_serial) =
                    self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                if to_pid.as_pid().is_none() {
                    return Err(CoreDistErr::NonLocalTarget);
                }
                if !self
                    .pending_unlinks
                    .contains_key(&(to_pid.0, from_id_serial))
                {
                    self.dist_links
                        .retain(|&(lp, _, rser)| (lp, rser) != (to_pid.0, from_id_serial));
                    let _ = dir.send_signal(
                        to_pid,
                        SignalEnvelope::RemoteUnlinked {
                            link: remote_link(from_slot, from_id_serial),
                        },
                    );
                }
                // Queue `DOP_UNLINK_ID_ACK` on `SenderKey::Pid(to_pid.0)` (`urgent = false`)
                // so it stays causally ordered behind any in-flight `DOP_PAYLOAD_EXIT` stream
                // already queued by `to_pid`.
                let mut ack_slab = DetachedEtfSlab::new();
                let id_w = alloc_u64_into_slab(&mut ack_slab, unlink_id);
                let ack_to = alloc_external_pid_into_slab(&mut ack_slab, from_slot, from_id_serial);
                let ack_ctrl = alloc_slab_tuple(
                    &mut ack_slab,
                    &[
                        RawWord::small(i64::from(DOP_UNLINK_ID_ACK)),
                        id_w,
                        to_pid,
                        ack_to,
                    ],
                );
                self.encode_ctrl_only_for_sender(
                    &ack_slab,
                    ack_ctrl,
                    false,
                    SenderKey::Pid(to_pid.0),
                    atoms,
                    nodes,
                )?;
                Ok(Some(CoreDistEvent::Delivered {
                    opcode,
                    target_pid: Some(to_pid),
                }))
            }
            DOP_UNLINK_ID_ACK => {
                let [_, id_w, from_w, to_pid] = *elems.as_slice() else {
                    return Err(CoreDistErr::InvalidControlTuple("DOP_UNLINK_ID_ACK arity"));
                };
                let unlink_id = read_slab_u64(&slab, id_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("unlink_id"))?;
                let (_, from_id_serial) = self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                if to_pid.as_pid().is_none() {
                    return Err(CoreDistErr::NonLocalTarget);
                }
                let key = (to_pid.0, from_id_serial);
                // The local `unlink/1` already removed the process's own link.
                if self.pending_unlinks.get(&key).copied() == Some(unlink_id) {
                    self.pending_unlinks.remove(&key);
                    self.dist_links.retain(|&(lp, _, rser)| (lp, rser) != key);
                }
                Ok(Some(CoreDistEvent::UnlinkAck {
                    unlink_id,
                    local_pid: to_pid,
                }))
            }
            DOP_SEND | DOP_SEND_TT | DOP_SEND_SENDER | DOP_SEND_SENDER_TT => {
                let empty_cookie = RawWord::atom(self.atoms_id.empty);
                let (sender_raw, to_pid, tok_opt) = match (opcode, elems.as_slice()) {
                    (DOP_SEND, [_, cookie, to_pid]) => {
                        if *cookie != empty_cookie && *cookie != RawWord::nil() {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "DOP_SEND unused cookie must be empty atom",
                            ));
                        }
                        (RawWord::nil(), *to_pid, None)
                    }
                    (DOP_SEND_TT, [_, cookie, to_pid, tok]) => {
                        if *cookie != empty_cookie && *cookie != RawWord::nil() {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "DOP_SEND_TT unused cookie must be empty atom",
                            ));
                        }
                        (RawWord::nil(), *to_pid, Some(*tok))
                    }
                    (DOP_SEND_SENDER, [_, from_w, to_pid]) => (*from_w, *to_pid, None),
                    (DOP_SEND_SENDER_TT, [_, from_w, to_pid, tok]) => {
                        (*from_w, *to_pid, Some(*tok))
                    }
                    _ => return Err(CoreDistErr::InvalidControlTuple("DOP_SEND arity")),
                };
                let from_w = if sender_raw.is_direct_ptr() {
                    self.peer_link_word(atoms)
                } else {
                    sender_raw
                };
                let pay_w = payload_word
                    .ok_or(CoreDistErr::InvalidControlTuple("missing DOP_SEND payload"))?;
                let seq_token =
                    tok_opt.and_then(|t| parse_seq_token(&slab, t, dir.seq_reset_epoch()));
                let detached = detached_slab_to_term(slab, pay_w);
                let sig = match seq_token {
                    Some(tok) => SignalEnvelope::TracedMessage {
                        from: from_w,
                        payload: detached,
                        seq_token: tok,
                    },
                    None => SignalEnvelope::Message {
                        from: from_w,
                        payload: detached,
                    },
                };
                if dir.send_signal(to_pid, sig) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(to_pid),
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_REG_SEND | DOP_REG_SEND_TT => {
                let empty_cookie = RawWord::atom(self.atoms_id.empty);
                let (from_raw, name_w, tok_opt) = match (opcode, elems.as_slice()) {
                    (DOP_REG_SEND, [_, from_w, cookie, name_w]) => {
                        if *cookie != empty_cookie && *cookie != RawWord::nil() {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "DOP_REG_SEND unused cookie must be empty atom",
                            ));
                        }
                        (*from_w, *name_w, None)
                    }
                    (DOP_REG_SEND_TT, [_, from_w, cookie, name_w, tok]) => {
                        if *cookie != empty_cookie && *cookie != RawWord::nil() {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "DOP_REG_SEND_TT unused cookie must be empty atom",
                            ));
                        }
                        (*from_w, *name_w, Some(*tok))
                    }
                    _ => return Err(CoreDistErr::InvalidControlTuple("DOP_REG_SEND arity")),
                };
                let from_w = if from_raw.is_direct_ptr() {
                    self.peer_link_word(atoms)
                } else {
                    from_raw
                };
                let name_atom = name_w
                    .as_atom()
                    .ok_or(CoreDistErr::InvalidControlTuple("DOP_REG_SEND target atom"))?;
                let pay_w = payload_word.ok_or(CoreDistErr::InvalidControlTuple(
                    "missing DOP_REG_SEND payload",
                ))?;
                let Some(to_pid) = dir.whereis_name(name_atom) else {
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                };
                let seq_token =
                    tok_opt.and_then(|t| parse_seq_token(&slab, t, dir.seq_reset_epoch()));
                let detached = detached_slab_to_term(slab, pay_w);
                let sig = match seq_token {
                    Some(tok) => SignalEnvelope::TracedMessage {
                        from: from_w,
                        payload: detached,
                        seq_token: tok,
                    },
                    None => SignalEnvelope::Message {
                        from: from_w,
                        payload: detached,
                    },
                };
                if dir.send_signal(to_pid, sig) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(to_pid),
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_GROUP_LEADER => {
                // `{7, Leader, Member}`: `erts_proc_sig_send_group_leader` on the local
                // member (`dist.c` `DOP_GROUP_LEADER`), whatever node the leader lives on.
                let [_, leader_w, member_w] = *elems.as_slice() else {
                    return Err(CoreDistErr::InvalidControlTuple("DOP_GROUP_LEADER arity"));
                };
                if leader_w.as_pid().is_none()
                    && read_external_pid_parts(&slab.as_turn_read(), leader_w).is_err()
                {
                    return Err(CoreDistErr::InvalidControlTuple(
                        "DOP_GROUP_LEADER leader must be a pid",
                    ));
                }
                if self.is_previous_incarnation_pid(&slab, member_w, nodes) {
                    // An old incarnation of this node: `dist.c` discards the signal and
                    // keeps the connection.
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                }
                if member_w.as_pid().is_none() {
                    return Err(CoreDistErr::NonLocalTarget);
                }
                let leader = detached_slab_to_term(slab, leader_w);
                if dir.send_signal(member_w, SignalEnvelope::SetGroupLeader { leader }) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(member_w),
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_EXIT | DOP_EXIT_TT | DOP_PAYLOAD_EXIT | DOP_PAYLOAD_EXIT_TT => {
                let (from_w, to_pid, reason_w) = match (opcode, elems.as_slice(), payload_word) {
                    (DOP_EXIT, [_, from_w, to_pid, reason_w], _)
                    | (DOP_EXIT_TT, [_, from_w, to_pid, _, reason_w], _) => {
                        (*from_w, *to_pid, *reason_w)
                    }
                    (DOP_PAYLOAD_EXIT, [_, from_w, to_pid], Some(pay_w))
                    | (DOP_PAYLOAD_EXIT_TT, [_, from_w, to_pid, _], Some(pay_w)) => {
                        (*from_w, *to_pid, pay_w)
                    }
                    (DOP_PAYLOAD_EXIT | DOP_PAYLOAD_EXIT_TT, _, None) => {
                        return Err(CoreDistErr::InvalidControlTuple(
                            "missing DOP_PAYLOAD_EXIT payload",
                        ));
                    }
                    _ => return Err(CoreDistErr::InvalidControlTuple("DOP_EXIT arity")),
                };
                let (from_slot, from_id_serial) =
                    self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                let link_key = (to_pid.0, from_id_serial);
                if self.pending_unlinks.contains_key(&link_key) {
                    // Per OTP 23+ `DFLAG_UNLINK_ID`, ignore in-flight link exits while an outbound
                    // `DOP_UNLINK_ID` is awaiting its `DOP_UNLINK_ID_ACK`.
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                }
                self.dist_links
                    .retain(|&(lp, _, rser)| (lp, rser) != link_key);
                let reason = detached_slab_to_term(slab, reason_w);
                if dir.send_signal(
                    to_pid,
                    SignalEnvelope::RemoteExit {
                        link: remote_link(from_slot, from_id_serial),
                        sender: detached_external_pid(from_slot, from_id_serial),
                        reason,
                        linked: true,
                    },
                ) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(to_pid),
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_EXIT2 | DOP_EXIT2_TT | DOP_PAYLOAD_EXIT2 | DOP_PAYLOAD_EXIT2_TT => {
                let (from_w, to_pid, reason_w) = match (opcode, elems.as_slice(), payload_word) {
                    (DOP_EXIT2, [_, from_w, to_pid, reason_w], _)
                    | (DOP_EXIT2_TT, [_, from_w, to_pid, _, reason_w], _) => {
                        (*from_w, *to_pid, *reason_w)
                    }
                    (DOP_PAYLOAD_EXIT2, [_, from_w, to_pid], Some(pay_w))
                    | (DOP_PAYLOAD_EXIT2_TT, [_, from_w, to_pid, _], Some(pay_w)) => {
                        (*from_w, *to_pid, pay_w)
                    }
                    (DOP_PAYLOAD_EXIT2 | DOP_PAYLOAD_EXIT2_TT, _, None) => {
                        return Err(CoreDistErr::InvalidControlTuple(
                            "missing DOP_PAYLOAD_EXIT2 payload",
                        ));
                    }
                    _ => return Err(CoreDistErr::InvalidControlTuple("DOP_EXIT2 arity")),
                };
                let (from_slot, from_id_serial) =
                    self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                let signal =
                    self.remote_exit2_signal(slab, reason_w, from_slot, from_id_serial, atoms);
                if dir.send_signal(to_pid, signal) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(to_pid),
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_MONITOR_P => {
                let [_, from_w, to_proc, ref_w] = *elems.as_slice() else {
                    return Err(CoreDistErr::InvalidControlTuple("DOP_MONITOR_P arity"));
                };
                let (watcher_slot, watcher_id_serial) =
                    self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                let remote_ref = read_external_ref(&slab, ref_w)?;
                let (target_pid, target_name) = if let Some(name_atom) = to_proc.as_atom() {
                    match dir.whereis_name(name_atom) {
                        Some(pid) => (pid, Some(name_atom)),
                        None => {
                            self.send_dop_monitor_p_exit(
                                to_proc,
                                watcher_slot,
                                watcher_id_serial,
                                remote_ref,
                                &slab.as_turn_read(),
                                RawWord::atom(self.atoms_id.noproc),
                                atoms,
                                nodes,
                            )?;
                            return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                        }
                    }
                } else if to_proc.as_pid().is_some() {
                    (to_proc, None)
                } else if self.is_previous_incarnation_pid(&slab, to_proc, nodes) {
                    // An old incarnation of this node: `dist.c` answers `noproc`.
                    self.send_dop_monitor_p_exit(
                        to_proc,
                        watcher_slot,
                        watcher_id_serial,
                        remote_ref,
                        &slab.as_turn_read(),
                        RawWord::atom(self.atoms_id.noproc),
                        atoms,
                        nodes,
                    )?;
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                } else {
                    return Err(CoreDistErr::NonLocalTarget);
                };

                let mon_tag = self.next_inbound_mon_tag;
                self.next_inbound_mon_tag = self.next_inbound_mon_tag.wrapping_add(1).max(1);
                let obs = self.peer_link_word(atoms);
                if dir.send_signal(
                    target_pid,
                    SignalEnvelope::Monitor {
                        observer: obs,
                        monitor_ref: mon_tag,
                        named_target_atom: target_name.unwrap_or(0),
                    },
                ) {
                    self.dist_monitors.push(DistInboundMonitor {
                        remote_ref,
                        watcher_id_serial,
                        watcher_slot,
                        target_pid,
                        target_name,
                        local_mon_tag: mon_tag,
                    });
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(target_pid),
                    }))
                } else {
                    self.send_dop_monitor_p_exit(
                        to_proc,
                        watcher_slot,
                        watcher_id_serial,
                        remote_ref,
                        &slab.as_turn_read(),
                        RawWord::atom(self.atoms_id.noproc),
                        atoms,
                        nodes,
                    )?;
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_DEMONITOR_P => {
                let [_, from_w, _, ref_w] = *elems.as_slice() else {
                    return Err(CoreDistErr::InvalidControlTuple("DOP_DEMONITOR_P arity"));
                };
                let (_, watcher_id_serial) = self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                let remote_ref = read_external_ref(&slab, ref_w)?;
                let mut removed_targets = Vec::new();
                self.dist_monitors.retain(|m| {
                    if m.watcher_id_serial == watcher_id_serial && m.remote_ref == remote_ref {
                        removed_targets.push((m.target_pid, m.local_mon_tag));
                        false
                    } else {
                        true
                    }
                });
                let obs = self.peer_link_word(atoms);
                for (target_pid, mon_tag) in removed_targets {
                    let _ = dir.send_signal(
                        target_pid,
                        SignalEnvelope::Demonitor {
                            observer: obs,
                            monitor_ref: mon_tag,
                        },
                    );
                }
                Ok(Some(CoreDistEvent::Delivered {
                    opcode,
                    target_pid: None,
                }))
            }
            DOP_MONITOR_P_EXIT | DOP_PAYLOAD_MONITOR_P_EXIT => {
                let (from_proc, to_pid, ref_w, reason_w) =
                    match (opcode, elems.as_slice(), payload_word) {
                        (DOP_MONITOR_P_EXIT, [_, from_proc, to_pid, ref_w, reason_w], _) => {
                            (*from_proc, *to_pid, *ref_w, *reason_w)
                        }
                        (
                            DOP_PAYLOAD_MONITOR_P_EXIT,
                            [_, from_proc, to_pid, ref_w],
                            Some(pay_w),
                        ) => (*from_proc, *to_pid, *ref_w, pay_w),
                        (DOP_PAYLOAD_MONITOR_P_EXIT, _, None) => {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "missing DOP_PAYLOAD_MONITOR_P_EXIT payload",
                            ));
                        }
                        _ => {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "DOP_MONITOR_P_EXIT arity",
                            ));
                        }
                    };
                let (mon_ref_id, mon_ref_id2) = read_slab_local_ref_parts(&slab, ref_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("local monitor ref"))?;
                let Some(entry) = self.local_monitors.remove(&mon_ref_id) else {
                    // Already demonitored locally before the remote exit arrived on the wire.
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                };
                self.retired_monitors.push(mon_ref_id);
                if entry.watcher_pid != to_pid {
                    return Err(CoreDistErr::NonLocalTarget);
                }
                let peer_atom = self.peer_link_word(atoms);
                let mut down_slab = slab;
                let obj_w = if from_proc.as_atom().is_some() {
                    // The pinned OTP: monitoring `{RegName, PeerNode}` delivers `{RegName, PeerNode}` in `'DOWN'`.
                    alloc_slab_tuple(&mut down_slab, &[from_proc, peer_atom])
                } else if read_external_pid_parts(&down_slab.as_turn_read(), from_proc).is_ok() {
                    from_proc
                } else {
                    return Err(CoreDistErr::InvalidControlTuple(
                        "DOP_MONITOR_P_EXIT source object",
                    ));
                };
                let local_ref_w =
                    alloc_local_ref_parts_into_slab(&mut down_slab, mon_ref_id, mon_ref_id2);
                let tag_w = match entry.custom_tag {
                    Some(ref det_tag) => {
                        let mut owner =
                            dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
                        let tw = det_tag.materialize_into(&mut owner);
                        owner
                            .with_turn_read(tw, |read, bw| {
                                copy_word_into_slab(read, bw.raw(), &mut down_slab).ok()
                            })
                            .flatten()
                            .unwrap_or_else(|| RawWord::atom(self.atoms_id.down))
                    }
                    None => RawWord::atom(self.atoms_id.down),
                };
                let down_tup = alloc_slab_tuple(
                    &mut down_slab,
                    &[
                        tag_w,
                        local_ref_w,
                        RawWord::atom(self.atoms_id.process),
                        obj_w,
                        reason_w,
                    ],
                );
                let payload = detached_slab_to_term(down_slab, down_tup);
                if dir.send_signal(
                    to_pid,
                    SignalEnvelope::Message {
                        from: peer_atom,
                        payload,
                    },
                ) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: Some(to_pid),
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_SPAWN_REQUEST | DOP_SPAWN_REQUEST_TT => {
                let (req_ref_w, from_w, gl_w, mfa_w, opts_w, tok_w) =
                    match (opcode, elems.as_slice()) {
                        (DOP_SPAWN_REQUEST, [_, r, f, g, m, o]) => (*r, *f, *g, *m, *o, None),
                        (DOP_SPAWN_REQUEST_TT, [_, r, f, g, m, o, t]) => {
                            (*r, *f, *g, *m, *o, Some(*t))
                        }
                        _ => {
                            return Err(CoreDistErr::InvalidControlTuple(
                                "DOP_SPAWN_REQUEST arity",
                            ));
                        }
                    };
                let req_ref = read_external_ref(&slab, req_ref_w)?;
                let (from_slot, from_id_serial) =
                    self.validate_peer_bound_pid(&slab, from_w, nodes)?;
                let mfa_elems = read_slab_tuple_elems(&slab, mfa_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("MFA tuple"))?;
                let [mod_w, fun_w, arity_w] = *mfa_elems else {
                    return Err(CoreDistErr::InvalidControlTuple("MFA arity"));
                };
                let module_atom = mod_w
                    .as_atom()
                    .ok_or(CoreDistErr::InvalidControlTuple("MFA module"))?;
                let function_atom = fun_w
                    .as_atom()
                    .ok_or(CoreDistErr::InvalidControlTuple("MFA function"))?;
                let arity = arity_w
                    .as_small()
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or(CoreDistErr::InvalidControlTuple("MFA arity"))?;
                let opts = parse_spawn_opts_iter(&slab, opts_w, atoms);
                let arg_w = payload_word.ok_or(CoreDistErr::InvalidControlTuple(
                    "missing DOP_SPAWN_REQUEST arg list",
                ))?;
                let mut gl_slab = DetachedEtfSlab::new();
                let gl_copy = copy_word_into_slab(&slab.as_turn_read(), gl_w, &mut gl_slab)?;
                let group_leader = detached_slab_to_term(gl_slab, gl_copy);
                let seq_trace =
                    match tok_w.and_then(|t| parse_seq_token(&slab, t, dir.seq_reset_epoch())) {
                        Some(token) => {
                            let mut req_slab = DetachedEtfSlab::new();
                            let mut fields = vec![RawWord::atom(atoms.intern("spawn_request"))];
                            for w in [req_ref_w, from_w, gl_w, mfa_w, opts_w] {
                                fields.push(copy_word_into_slab(
                                    &slab.as_turn_read(),
                                    w,
                                    &mut req_slab,
                                )?);
                            }
                            let request_w = alloc_slab_tuple(&mut req_slab, &fields);
                            Some(Box::new(InboundSpawnSeqTrace {
                                token,
                                request: detached_slab_to_term(req_slab, request_w),
                            }))
                        }
                        None => None,
                    };
                let arg_list = detached_slab_to_term(slab, arg_w);
                Ok(Some(CoreDistEvent::SpawnRequest {
                    group_leader,
                    request_ref: req_ref,
                    from_slot,
                    from_id_serial,
                    module_atom,
                    function_atom,
                    arity,
                    opts,
                    arg_list: Box::new(arg_list),
                    seq_trace,
                }))
            }
            DOP_SPAWN_REPLY | DOP_SPAWN_REPLY_TT => {
                let (ref_w, to_pid, flags_w, result_w, tok_w) = match (opcode, elems.as_slice()) {
                    (DOP_SPAWN_REPLY, [_, r, to, fl, res]) => (*r, *to, *fl, *res, None),
                    (DOP_SPAWN_REPLY_TT, [_, r, to, fl, res, tok]) => {
                        (*r, *to, *fl, *res, Some(*tok))
                    }
                    _ => {
                        return Err(CoreDistErr::InvalidControlTuple("DOP_SPAWN_REPLY arity"));
                    }
                };
                if to_pid.as_pid().is_none() {
                    return Err(CoreDistErr::NonLocalTarget);
                }
                let (req_ref_id, req_ref_id2) = read_slab_local_ref_parts(&slab, ref_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("spawn reply ref"))?;
                let flags = read_slab_u64(&slab, flags_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("spawn reply flags"))?;

                let policy = self.pending_spawn_reqs.remove(&req_ref_id);
                let (spawned_ok, status_atom) = if let Ok((spawn_slot, spawn_id_serial)) =
                    self.validate_peer_bound_pid(&slab, result_w, nodes)
                {
                    if (flags & 1) != 0 {
                        self.upsert_dist_link(to_pid.0, spawn_slot, spawn_id_serial);
                        let _ = dir.send_signal(
                            to_pid,
                            SignalEnvelope::RemoteLinked {
                                link: remote_link(spawn_slot, spawn_id_serial),
                            },
                        );
                    }
                    if (flags & 2) != 0 && policy.as_ref().is_some_and(|p| p.demonitored) {
                        let target = CoreMonitorTarget::Pid {
                            node_slot: spawn_slot,
                            packed_id_serial: spawn_id_serial,
                        };
                        self.send_dop_demonitor_p(to_pid, target, req_ref_id, atoms, nodes)?;
                    } else if (flags & 2) != 0 {
                        self.local_monitors.insert(
                            req_ref_id,
                            LocalRemoteMonitor {
                                watcher_pid: to_pid,
                                mon_ref_id2: req_ref_id2,
                                target: CoreMonitorTarget::Pid {
                                    node_slot: spawn_slot,
                                    packed_id_serial: spawn_id_serial,
                                },
                                custom_tag: policy.as_ref().and_then(|p| p.monitor_tag.clone()),
                            },
                        );
                    }
                    (true, self.atoms_id.ok)
                } else if result_w.as_atom().is_some() {
                    (false, self.atoms_id.error)
                } else {
                    return Err(CoreDistErr::InvalidControlTuple(
                        "DOP_SPAWN_REPLY result must be external pid or error atom",
                    ));
                };
                if policy.is_some() && !(spawned_ok && flags & 2 != 0) {
                    // The request's monitor, if it asked for one, never came to be.
                    self.retired_monitors.push(req_ref_id);
                }

                let should_deliver = match policy.as_ref().map(|p| p.reply_mode) {
                    None | Some(OutboundSpawnReplyMode::Yes) => true,
                    Some(OutboundSpawnReplyMode::No) => false,
                    Some(OutboundSpawnReplyMode::ErrorOnly) => !spawned_ok,
                    Some(OutboundSpawnReplyMode::SuccessOnly) => spawned_ok,
                };
                if should_deliver {
                    // The reply carries the spawner's or the node's seq_trace token
                    // (`erts_dsig_send_spawn_reply`), so receiving it is traced.
                    let seq_token =
                        tok_w.and_then(|t| parse_seq_token(&slab, t, dir.seq_reset_epoch()));
                    // Build the pinned OTP 4-tuple `{ReplyTag, ReqRef, ok | error, Result}` inside `slab`!
                    let mut reply_slab = slab;
                    let reply_tag_w = match policy.as_ref().and_then(|p| p.reply_tag.as_ref()) {
                        Some(det_tag) => {
                            let mut owner =
                                dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
                            let tw = det_tag.materialize_into(&mut owner);
                            owner
                                .with_turn_read(tw, |read, bw| {
                                    copy_word_into_slab(read, bw.raw(), &mut reply_slab).ok()
                                })
                                .flatten()
                                .unwrap_or_else(|| RawWord::atom(self.atoms_id.spawn_reply))
                        }
                        None => RawWord::atom(self.atoms_id.spawn_reply),
                    };
                    let local_ref_w =
                        alloc_local_ref_parts_into_slab(&mut reply_slab, req_ref_id, req_ref_id2);
                    let reply_tup = alloc_slab_tuple(
                        &mut reply_slab,
                        &[
                            reply_tag_w,
                            local_ref_w,
                            RawWord::atom(status_atom),
                            result_w,
                        ],
                    );
                    let payload = detached_slab_to_term(reply_slab, reply_tup);
                    let from = RawWord::nil();
                    let signal = match seq_token {
                        Some(seq_token) => SignalEnvelope::TracedMessage {
                            from,
                            payload,
                            seq_token,
                        },
                        None => SignalEnvelope::Message { from, payload },
                    };
                    let _ = dir.send_signal(to_pid, signal);
                }
                Ok(Some(CoreDistEvent::SpawnReply {
                    req_ref_id,
                    to_pid,
                    flags,
                    spawned_ok,
                }))
            }
            DOP_ALIAS_SEND | DOP_ALIAS_SEND_TT => {
                let (from_raw, alias_w, tok_opt) = match (opcode, elems.as_slice()) {
                    (DOP_ALIAS_SEND, [_, f, a]) => (*f, *a, None),
                    (DOP_ALIAS_SEND_TT, [_, f, a, t]) => (*f, *a, Some(*t)),
                    _ => return Err(CoreDistErr::InvalidControlTuple("DOP_ALIAS_SEND arity")),
                };
                let from_w = if from_raw.is_direct_ptr() {
                    self.peer_link_word(atoms)
                } else {
                    from_raw
                };
                let Some(alias_ref) = read_slab_local_ref_id(&slab, alias_w) else {
                    // `dist.c` accepts any reference and drops one no local alias has.
                    read_external_ref(&slab, alias_w)?;
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                };
                let pay_w = payload_word.ok_or(CoreDistErr::InvalidControlTuple(
                    "missing DOP_ALIAS_SEND payload",
                ))?;
                let seq_token =
                    tok_opt.and_then(|t| parse_seq_token(&slab, t, dir.seq_reset_epoch()));
                let payload = detached_slab_to_term(slab, pay_w);
                if dir.send_alias_reply_with_seq(from_w, alias_ref, payload, false, seq_token) {
                    Ok(Some(CoreDistEvent::Delivered {
                        opcode,
                        target_pid: None,
                    }))
                } else {
                    Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                }
            }
            DOP_ALTACT_SIG_SEND => {
                let (flags_w, from_raw, to_w, tok_opt) = match elems.as_slice() {
                    [_, fl, f, to] => (*fl, *f, *to, None),
                    [_, fl, f, to, tok] => (*fl, *f, *to, Some(*tok)),
                    _ => {
                        return Err(CoreDistErr::InvalidControlTuple(
                            "DOP_ALTACT_SIG_SEND arity",
                        ));
                    }
                };
                let flags = read_slab_u64(&slab, flags_w)
                    .ok_or(CoreDistErr::InvalidControlTuple("altact flags"))?;
                let from_w = if from_raw.is_direct_ptr() {
                    self.peer_link_word(atoms)
                } else {
                    from_raw
                };
                let pay_w = payload_word.ok_or(CoreDistErr::InvalidControlTuple(
                    "missing DOP_ALTACT_SIG_SEND payload",
                ))?;
                let seq_token = if (flags & ALTACT_FLG_TOKEN) != 0 {
                    tok_opt.and_then(|w| parse_seq_token(&slab, w, dir.seq_reset_epoch()))
                } else {
                    None
                };
                let prio = (flags & ALTACT_FLG_PRIO) != 0;
                let is_exit = (flags & ALTACT_FLG_EXIT) != 0;

                if (flags & ALTACT_FLG_ALIAS) != 0 {
                    let Some(alias_ref) = read_slab_local_ref_id(&slab, to_w) else {
                        // `dist.c` accepts any reference and drops one no local alias has.
                        read_external_ref(&slab, to_w)?;
                        return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                    };
                    // An exit signal to an alias reaches its owner as `exit/2` from
                    // the remote sender, while the alias is active
                    // (`erts_proc_sig_send_dist_exit`, `handle_exit_signal`'s
                    // `ERTS_SIG_ALTACT_SIG_X_ALIAS` arm).
                    let delivered = if is_exit {
                        let (slot, id_serial) =
                            self.validate_peer_bound_pid(&slab, from_raw, nodes)?;
                        let reason = detached_slab_to_term(slab, pay_w);
                        dir.send_alias_exit(
                            RawWord::NIL,
                            Some(detached_external_pid(slot, id_serial)),
                            alias_ref,
                            reason,
                            prio,
                        )
                    } else {
                        let payload = detached_slab_to_term(slab, pay_w);
                        dir.send_alias_reply_with_seq(from_w, alias_ref, payload, prio, seq_token)
                    };
                    if delivered {
                        return Ok(Some(CoreDistEvent::Delivered {
                            opcode,
                            target_pid: None,
                        }));
                    }
                    return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                }

                let target_pid = if (flags & ALTACT_FLG_NAME) != 0 {
                    let name_atom = to_w
                        .as_atom()
                        .ok_or(CoreDistErr::InvalidControlTuple("altact name atom"))?;
                    let Some(pid) = dir.whereis_name(name_atom) else {
                        return Ok(Some(CoreDistEvent::TargetNotFound { opcode }));
                    };
                    pid
                } else {
                    to_w
                };

                if is_exit {
                    // `exit/2` from the remote sender, as `DOP_EXIT2` delivers it: both
                    // reach `erts_proc_sig_send_dist_exit`.
                    let (slot, id_serial) = self.validate_peer_bound_pid(&slab, from_raw, nodes)?;
                    let signal = self.remote_exit2_signal(slab, pay_w, slot, id_serial, atoms);
                    if dir.send_signal(target_pid, signal) {
                        Ok(Some(CoreDistEvent::Delivered {
                            opcode,
                            target_pid: Some(target_pid),
                        }))
                    } else {
                        Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                    }
                } else {
                    let detached = detached_slab_to_term(slab, pay_w);
                    let sig = match seq_token {
                        Some(tok) => SignalEnvelope::TracedMessage {
                            from: from_w,
                            payload: detached,
                            seq_token: tok,
                        },
                        None => SignalEnvelope::Message {
                            from: from_w,
                            payload: detached,
                        },
                    };
                    if dir.send_signal(target_pid, sig) {
                        Ok(Some(CoreDistEvent::Delivered {
                            opcode,
                            target_pid: Some(target_pid),
                        }))
                    } else {
                        Ok(Some(CoreDistEvent::TargetNotFound { opcode }))
                    }
                }
            }
            _ => Err(CoreDistErr::UnsupportedOpcode(opcode)),
        }
    }

    /// Whether `word` is a pid of this node's name from another incarnation, which
    /// `dist.c` (`erts_net_message`) treats as naming no live process.
    fn is_previous_incarnation_pid(
        &self,
        slab: &DetachedEtfSlab,
        word: RawWord,
        nodes: &NodeIdentityTable,
    ) -> bool {
        read_external_pid_parts(&slab.as_turn_read(), word)
            .ok()
            .and_then(|(slot, _)| nodes.resolve(slot))
            .is_some_and(|(name, _)| name == self.local_id.node_name)
    }

    /// The signal an explicit remote `exit/2` (`DOP_EXIT2`, or a pid-target
    /// `DOP_ALTACT_SIG_SEND` exit) delivers: `kill` is untrappable and the
    /// receiver dies with `killed`; any other reason names the remote sender
    /// (`handle_exit_signal`, `erl_proc_sig_queue.c`).
    fn remote_exit2_signal(
        &self,
        slab: DetachedEtfSlab,
        reason_w: RawWord,
        from_slot: NodeSlot,
        from_id_serial: u64,
        atoms: &AtomTable,
    ) -> SignalEnvelope {
        let direct_kill = reason_w.as_atom() == Some(self.atoms_id.kill);
        let reason = detached_slab_to_term(slab, reason_w);
        if direct_kill {
            SignalEnvelope::Exit {
                from: self.peer_link_word(atoms),
                reason,
                linked: false,
                direct_kill,
                seq_token: None,
            }
        } else {
            SignalEnvelope::RemoteExit {
                link: remote_link(from_slot, from_id_serial),
                sender: detached_external_pid(from_slot, from_id_serial),
                reason,
                linked: false,
            }
        }
    }

    fn validate_peer_bound_pid(
        &self,
        slab: &DetachedEtfSlab,
        pid_word: RawWord,
        nodes: &NodeIdentityTable,
    ) -> Result<(NodeSlot, u64), CoreDistErr> {
        let (slot, id_serial) = read_external_pid_parts(&slab.as_turn_read(), pid_word)?;
        if slot == self.peer_slot {
            return Ok((slot, id_serial));
        }
        // `dist.c` binds a source to the connection by node name alone
        // (`external_pid_dist_entry(from) == dep`): a pid of the peer's earlier
        // incarnation, such as one answering for a process that is gone, is accepted.
        let (node_name, _) = nodes
            .resolve(slot)
            .ok_or(CoreDistErr::UnknownNodeSlot(slot.0))?;
        if node_name != self.peer_node {
            return Err(CoreDistErr::PeerSourceMismatch {
                expected: self.peer_node.clone(),
                actual: node_name,
            });
        }
        Ok((slot, id_serial))
    }

    fn enqueue_noproc_exit_for_dead_target(
        &mut self,
        local_dead_pid: RawWord,
        remote_slot: NodeSlot,
        remote_id_serial: u64,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut temp = DetachedEtfSlab::new();
        let to_w = alloc_external_pid_into_slab(&mut temp, remote_slot, remote_id_serial);
        let noproc = RawWord::atom(self.atoms_id.noproc);
        self.send_dop_exit(
            local_dead_pid,
            &temp.as_turn_read(),
            to_w,
            &temp.as_turn_read(),
            noproc,
            None,
            atoms,
            nodes,
        )
    }

    /// Fans out outbound `DOP_EXIT` / `DOP_PAYLOAD_EXIT` and `DOP_MONITOR_P_EXIT` when a local
    /// process terminates, cleaning up matching `dist_links` and `dist_monitors`.
    ///
    /// # Errors
    /// Returns [`CoreDistErr`] if ETF encoding of an exit signal fails.
    ///
    /// A dying process that holds a `seq_trace` token sends each link exit as
    /// `DOP_EXIT_TT` / `DOP_PAYLOAD_EXIT_TT`, its serial advanced once per link
    /// (`erts_dsig_send_exit_tt`, `dist.c`). `traced` receives each such link's
    /// serial and remote pid, for the caller to trace the send.
    #[allow(clippy::too_many_arguments)]
    pub fn notify_local_process_exit(
        &mut self,
        local_pid: RawWord,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        seq_token: Option<&DetachedSeqTraceToken>,
        traced: &mut Vec<(u64, DetachedTerm)>,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(usize, usize), CoreDistErr> {
        let mut linked_remotes = Vec::new();
        self.dist_links.retain(|&(lp, rslot, rp)| {
            if lp == local_pid.0 {
                linked_remotes.push((rslot, rp));
                false
            } else {
                true
            }
        });
        self.pending_unlinks.retain(|&(lp, _), _| lp != local_pid.0);

        let mut mon_entries = Vec::new();
        let mut i = 0usize;
        while i < self.dist_monitors.len() {
            if self
                .dist_monitors
                .get(i)
                .is_some_and(|m| m.target_pid == local_pid)
            {
                mon_entries.push(self.dist_monitors.swap_remove(i));
            } else {
                i += 1;
            }
        }

        // Every relation is published on its own: one that fails stays with the
        // peer, as it was, and the rest still go out. The first failure is
        // returned once all have been tried.
        let mut first_err = None;
        let mut link_count = 0usize;
        let mut serial = seq_token.map(|t| t.serial);
        for (remote_slot, remote_id_serial) in linked_remotes {
            match self.publish_link_exit(
                local_pid,
                (remote_slot, remote_id_serial),
                seq_token,
                &mut serial,
                traced,
                reason_src,
                reason,
                atoms,
                nodes,
            ) {
                Ok(()) => link_count += 1,
                Err(err) => {
                    self.dist_links
                        .push((local_pid.0, remote_slot, remote_id_serial));
                    first_err.get_or_insert(err);
                }
            }
        }

        let mut mon_count = 0usize;
        for m in mon_entries {
            let from_proc = match m.target_name {
                Some(name_atom) => RawWord::atom(name_atom),
                None => m.target_pid,
            };
            match self.send_dop_monitor_p_exit_for_sender(
                from_proc,
                m.watcher_slot,
                m.watcher_id_serial,
                m.remote_ref,
                SenderKey::Pid(m.target_pid.0),
                reason_src,
                reason,
                atoms,
                nodes,
            ) {
                Ok(()) => mon_count += 1,
                Err(err) => {
                    self.dist_monitors.push(m);
                    first_err.get_or_insert(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok((link_count, mon_count)),
        }
    }

    /// Publishes one link's `DOP_EXIT`. A traced token advances `serial` and
    /// records the link in `traced` only when the exit is actually queued.
    #[allow(clippy::too_many_arguments)]
    fn publish_link_exit(
        &mut self,
        local_pid: RawWord,
        (remote_slot, remote_id_serial): (NodeSlot, u64),
        seq_token: Option<&DetachedSeqTraceToken>,
        serial: &mut Option<u64>,
        traced: &mut Vec<(u64, DetachedTerm)>,
        reason_src: &impl RawWordSource,
        reason: RawWord,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        let mut ext_slab = DetachedEtfSlab::new();
        let to_w = alloc_external_pid_into_slab(&mut ext_slab, remote_slot, remote_id_serial);
        let mut tok_slab = DetachedEtfSlab::new();
        let next_serial = serial.map(|s| s.wrapping_add(1));
        let tok_w = match (seq_token, next_serial) {
            (Some(token), Some(next)) => Some(seq_token_into_slab(token, next, &mut tok_slab)?),
            _ => None,
        };
        let tok_read = tok_slab.as_turn_read();
        self.send_dop_exit(
            local_pid,
            &ext_slab.as_turn_read(),
            to_w,
            reason_src,
            reason,
            tok_w.map(|w| (&tok_read, w)),
            atoms,
            nodes,
        )?;
        if let Some(next) = next_serial {
            *serial = Some(next);
            let mut to_slab = DetachedEtfSlab::new();
            let to = alloc_external_pid_into_slab(&mut to_slab, remote_slot, remote_id_serial);
            traced.push((next, detached_slab_to_term(to_slab, to)));
        }
        Ok(())
    }

    /// Bulk `nodedown` cleanup: evicts all in-flight reassembly/TX buffers and swaps out
    /// `dist_links`, `local_monitors`, and `dist_monitors` in `O(1)`, pushing
    /// `{'EXIT', RemotePid, noconnection}` and `{'DOWN', Ref, process, Target, noconnection}`
    /// directly onto `dir` (`PidSlotDirectory`) with zero AST allocations.
    pub fn on_nodedown(
        &mut self,
        dir: &PidSlotDirectory,
        atoms: &AtomTable,
        reason: Option<NodeDownReason>,
    ) -> CoreNodeDownReport {
        let links = core::mem::take(&mut self.dist_links);
        self.pending_unlinks = HashMap::new();
        let local_mons = core::mem::take(&mut self.local_monitors);
        self.retired_monitors.extend(local_mons.keys().copied());
        let inbound_mons = core::mem::take(&mut self.dist_monitors);

        // Evict all abandoned fragment buffers, atom caches, RX tail, and queued TX frames!
        let frag_size = self.framer.fragment_size;
        let max_msg = self.reassembler.max_message_bytes;
        let max_streams = self.reassembler.max_inflight_streams;
        self.framer = FragmentFramer::with_fragment_size(frag_size);
        let mut fresh_reasm = FragmentReassembler::new();
        fresh_reasm.max_message_bytes = max_msg;
        fresh_reasm.max_inflight_streams = max_streams;
        self.reassembler = fresh_reasm;
        let mut fresh_stream = StreamFragTable::new(self.max_peer_frag_bytes.min(max_msg));
        fresh_stream.max_inflight_streams = max_streams;
        self.stream_table = fresh_stream;
        self.tx_queue = FairPeerTxQueue::new();
        self.rx_tail = Vec::new();
        self.inflight_seq_bytes = HashMap::new();

        let peer_atom = RawWord::atom(atoms.intern(&self.peer_node));
        let noconn_atom = self.atoms_id.noconnection;

        for m in &inbound_mons {
            let _ = dir.send_signal(
                m.target_pid,
                SignalEnvelope::Demonitor {
                    observer: peer_atom,
                    monitor_ref: m.local_mon_tag,
                },
            );
        }

        // Each link gets its own `{'EXIT', RemotePid, noconnection}`.
        let mut links_notified = 0usize;
        for (local_pid_raw, remote_slot, remote_id_serial) in links {
            let local_pid = RawWord(local_pid_raw);
            if dir.send_signal(
                local_pid,
                SignalEnvelope::RemoteExit {
                    link: remote_link(remote_slot, remote_id_serial),
                    sender: detached_external_pid(remote_slot, remote_id_serial),
                    reason: DetachedTerm::immediate(RawWord::atom(noconn_atom)),
                    linked: true,
                },
            ) {
                links_notified += 1;
            }
        }

        let mut monitors_notified = 0usize;
        for (mon_ref_id, entry) in local_mons {
            if deliver_noconnection_down(dir, &self.atoms_id, peer_atom, mon_ref_id, entry) {
                monitors_notified += 1;
            }
        }

        let pending_spawns = core::mem::take(&mut self.pending_spawn_reqs);
        for (req_ref_id, policy) in pending_spawns {
            self.retired_monitors.push(req_ref_id);
            deliver_noconnection_spawn_reply(dir, &self.atoms_id, peer_atom, req_ref_id, policy);
        }

        CoreNodeDownReport {
            links_notified,
            monitors_notified,
            inbound_monitors_cleared: inbound_mons.len(),
            reason,
        }
    }

    /// Allocates a fresh local monitor reference ID using `alloc_kernel_ref_id()`.
    pub fn alloc_monitor_ref_id() -> u64 {
        alloc_kernel_ref_id()
    }
}

/// Sends `{Tag, Ref, process, Object, noconnection}` for `entry`'s monitor to its
/// watcher, as the peer it watched is unreachable. Returns whether the watcher is
/// alive to take it.
fn deliver_noconnection_down(
    dir: &PidSlotDirectory,
    ids: &CoreDistAtoms,
    peer_atom: RawWord,
    mon_ref_id: u64,
    entry: LocalRemoteMonitor,
) -> bool {
    let mut down_slab = DetachedEtfSlab::new();
    let ref_w = alloc_local_ref_parts_into_slab(&mut down_slab, mon_ref_id, entry.mon_ref_id2);
    let obj_w = match entry.target {
        CoreMonitorTarget::Pid {
            node_slot,
            packed_id_serial,
        } => alloc_external_pid_into_slab(&mut down_slab, node_slot, packed_id_serial),
        CoreMonitorTarget::RegisteredName { name_atom } => {
            alloc_slab_tuple(&mut down_slab, &[RawWord::atom(name_atom), peer_atom])
        }
    };
    let tag_w = match entry.custom_tag {
        Some(ref det_tag) => {
            let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
            let tw = det_tag.materialize_into(&mut owner);
            owner
                .with_turn_read(tw, |read, bw| {
                    copy_word_into_slab(read, bw.raw(), &mut down_slab).ok()
                })
                .flatten()
                .unwrap_or_else(|| RawWord::atom(ids.down))
        }
        None => RawWord::atom(ids.down),
    };
    let down_tup = alloc_slab_tuple(
        &mut down_slab,
        &[
            tag_w,
            ref_w,
            RawWord::atom(ids.process),
            obj_w,
            RawWord::atom(ids.noconnection),
        ],
    );
    let payload = detached_slab_to_term(down_slab, down_tup);
    dir.send_signal(
        entry.watcher_pid,
        SignalEnvelope::Message {
            from: peer_atom,
            payload,
        },
    )
}

/// Delivers `{ReplyTag, Ref, error, noconnection}` to the caller of a spawn
/// request the peer never answered, when its reply mode asks for error replies.
fn deliver_noconnection_spawn_reply(
    dir: &PidSlotDirectory,
    ids: &CoreDistAtoms,
    peer_atom: RawWord,
    req_ref_id: u64,
    policy: PendingOutboundSpawnReq,
) {
    if !matches!(
        policy.reply_mode,
        OutboundSpawnReplyMode::Yes | OutboundSpawnReplyMode::ErrorOnly
    ) {
        return;
    }
    let mut reply_slab = DetachedEtfSlab::new();
    let reply_tag_w = match policy.reply_tag {
        Some(ref det_tag) => {
            let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
            let tw = det_tag.materialize_into(&mut owner);
            owner
                .with_turn_read(tw, |read, bw| {
                    copy_word_into_slab(read, bw.raw(), &mut reply_slab).ok()
                })
                .flatten()
                .unwrap_or_else(|| RawWord::atom(ids.spawn_reply))
        }
        None => RawWord::atom(ids.spawn_reply),
    };
    let ref_w = alloc_local_ref_parts_into_slab(&mut reply_slab, req_ref_id, 0);
    let tup = alloc_slab_tuple(
        &mut reply_slab,
        &[
            reply_tag_w,
            ref_w,
            RawWord::atom(ids.error),
            RawWord::atom(ids.noconnection),
        ],
    );
    let payload = detached_slab_to_term(reply_slab, tup);
    let _ = dir.send_signal(
        policy.watcher_pid,
        SignalEnvelope::Message {
            from: peer_atom,
            payload,
        },
    );
}

/// Tells the caller of spawn request `req_ref_id` on `peer` that it failed with
/// `noconnection`, for a request the connection never carried.
pub(crate) fn send_noconnection_spawn_reply(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    peer: &NodeName,
    req_ref_id: u64,
    (watcher_pid, reply_mode, reply_tag): (RawWord, OutboundSpawnReplyMode, Option<DetachedTerm>),
) {
    let policy = PendingOutboundSpawnReq {
        watcher_pid,
        reply_mode,
        reply_tag,
        monitor_tag: None,
        demonitored: false,
    };
    let peer_atom = RawWord::atom(atoms.intern(peer.as_str()));
    deliver_noconnection_spawn_reply(
        dir,
        &CoreDistAtoms::new(atoms),
        peer_atom,
        req_ref_id,
        policy,
    );
}

/// Tells `watcher` that its monitor of `target` on `peer` ended with
/// `noconnection`, for a monitor request the connection never carried.
pub(crate) fn send_noconnection_down(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    peer: &NodeName,
    (watcher, target, mon_ref_id): (RawWord, CoreMonitorTarget, u64),
    custom_tag: Option<DetachedTerm>,
) {
    let entry = LocalRemoteMonitor {
        watcher_pid: watcher,
        mon_ref_id2: 0,
        target,
        custom_tag,
    };
    let peer_atom = RawWord::atom(atoms.intern(peer.as_str()));
    deliver_noconnection_down(
        dir,
        &CoreDistAtoms::new(atoms),
        peer_atom,
        mon_ref_id,
        entry,
    );
}

// ============================================================================
// Zero-AST Slab & Identity Helpers
// ============================================================================

fn opcode_has_payload_checked(opcode: u8) -> Result<bool, CoreDistErr> {
    match opcode {
        DOP_SEND
        | DOP_REG_SEND
        | DOP_SEND_TT
        | DOP_REG_SEND_TT
        | DOP_SEND_SENDER
        | DOP_SEND_SENDER_TT
        | DOP_PAYLOAD_EXIT
        | DOP_PAYLOAD_EXIT_TT
        | DOP_PAYLOAD_EXIT2
        | DOP_PAYLOAD_EXIT2_TT
        | DOP_PAYLOAD_MONITOR_P_EXIT
        | DOP_SPAWN_REQUEST
        | DOP_SPAWN_REQUEST_TT
        | DOP_ALIAS_SEND
        | DOP_ALIAS_SEND_TT
        | DOP_ALTACT_SIG_SEND => Ok(true),
        DOP_LINK | DOP_EXIT | DOP_GROUP_LEADER | DOP_EXIT2 | DOP_EXIT_TT | DOP_EXIT2_TT
        | DOP_MONITOR_P | DOP_DEMONITOR_P | DOP_MONITOR_P_EXIT | DOP_SPAWN_REPLY
        | DOP_SPAWN_REPLY_TT | DOP_UNLINK_ID | DOP_UNLINK_ID_ACK => Ok(false),
        other => Err(CoreDistErr::UnsupportedOpcode(other)),
    }
}

fn is_prev_incarnation_pid_raw(
    slab: &DetachedEtfSlab,
    word: RawWord,
    nodes: &NodeIdentityTable,
    local_node_name: &str,
) -> bool {
    read_external_pid_parts(&slab.as_turn_read(), word)
        .ok()
        .and_then(|(slot, _)| nodes.resolve(slot))
        .is_some_and(|(name, _)| name == local_node_name)
}

fn validate_peer_bound_pid_raw(
    slab: &DetachedEtfSlab,
    pid_word: RawWord,
    peer_slot: NodeSlot,
    peer_node: &str,
    nodes: &NodeIdentityTable,
) -> Result<(NodeSlot, u64), CoreDistErr> {
    let (slot, id_serial) = read_external_pid_parts(&slab.as_turn_read(), pid_word)?;
    if slot == peer_slot {
        return Ok((slot, id_serial));
    }
    let (node_name, _) = nodes
        .resolve(slot)
        .ok_or(CoreDistErr::UnknownNodeSlot(slot.0))?;
    if node_name != peer_node {
        return Err(CoreDistErr::PeerSourceMismatch {
            expected: peer_node.to_owned(),
            actual: node_name,
        });
    }
    Ok((slot, id_serial))
}

/// Relocates a small `ctrl_slab` (`SPACE_DETACHED`, no off-heap bins) into a fresh
/// `SPACE_YOUNG` buffer so `TurnRead` can pair it zero-copy alongside a `DetachedTerm`
/// whose `SPACE_DETACHED` slice is occupied and `SPACE_YOUNG` slice is empty.
fn relocate_ctrl_slab_to_young(
    ctrl_slab: &DetachedEtfSlab,
    ctrl: RawWord,
) -> Option<(Vec<RawWord>, RawWord)> {
    if !ctrl_slab.bins.slots.is_empty() {
        return None;
    }
    if !ctrl.is_direct_ptr() && ctrl.tag() != TAG_OVERFLOW {
        return Some((Vec::new(), ctrl));
    }
    enum Step {
        Copy { word: RawWord, dst_idx: usize },
    }
    let src = ctrl_slab.as_turn_read();
    let mut young = Vec::with_capacity(ctrl_slab.words.len() + 2);
    young.push(RawWord::NIL); // reserve slot 0
    young.push(RawWord::NIL); // temporary root holder at slot 1
    let mut stack = vec![Step::Copy {
        word: ctrl,
        dst_idx: 1,
    }];
    while let Some(Step::Copy { word, dst_idx }) = stack.pop() {
        if !word.is_direct_ptr() && word.tag() != TAG_OVERFLOW {
            *young.get_mut(dst_idx)? = word;
            continue;
        }
        if word.tag() == TAG_CONS || matches!(word.as_overflow_ref(), Some((TAG_CONS, _))) {
            let pair = src.read_tail(word, TAG_CONS)?.get(..2)?;
            let base = young.len();
            young.push(RawWord::NIL);
            young.push(RawWord::NIL);
            *young.get_mut(dst_idx)? = RawWord::direct(TAG_CONS, SPACE_YOUNG, base);
            stack.push(Step::Copy {
                word: pair[1],
                dst_idx: base + 1,
            });
            stack.push(Step::Copy {
                word: pair[0],
                dst_idx: base,
            });
            continue;
        }
        if word.tag() == TAG_TUPLE || matches!(word.as_overflow_ref(), Some((TAG_TUPLE, _))) {
            let tail = src.read_tail(word, TAG_TUPLE)?;
            let hdr = tail.first()?.0;
            let arity = RawWord::header_payload(hdr);
            let elems = tail.get(1..1 + arity)?;
            let base = young.len();
            young.push(RawWord(hdr));
            young.resize(base + 1 + arity, RawWord::NIL);
            *young.get_mut(dst_idx)? = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, base);
            for (i, &el) in elems.iter().enumerate().rev() {
                stack.push(Step::Copy {
                    word: el,
                    dst_idx: base + 1 + i,
                });
            }
            continue;
        }
        let tail = src.read_tail(word, TAG_BOXED)?;
        let hdr = tail.first()?.0;
        let layout = dreamvm_core_heap::region::decode_header_layout(hdr)?;
        if layout.marks_refc_bin {
            return None;
        }
        let slice = tail.get(..layout.total_words)?;
        let base = young.len();
        young.extend_from_slice(slice);
        *young.get_mut(dst_idx)? = RawWord::direct(TAG_BOXED, SPACE_YOUNG, base);
        for off in (layout.traced_start..layout.traced_end).rev() {
            if let Some(&child) = slice.get(off) {
                stack.push(Step::Copy {
                    word: child,
                    dst_idx: base + off,
                });
            }
        }
    }
    let root = *young.get(1)?;
    Some((young, root))
}

/// Converts a `DetachedEtfSlab` into a [`DetachedTerm`]. Shared (`Arc`) binary
/// backing transfers without copying its payload; writable backing is copied
/// into a fresh tracked binary.
pub fn detached_slab_to_term(slab: DetachedEtfSlab, root: RawWord) -> DetachedTerm {
    if !root.is_direct_ptr() && root.tag() != TAG_OVERFLOW {
        return DetachedTerm::Immediate(root);
    }
    let mut shared_bins: ProcBinVec =
        Vec::with_capacity_in(slab.bins.slots.len(), OriginAlloc::new());
    for slot in slab.bins.slots {
        match slot.backing {
            Some(BinBacking::Shared(arc)) => shared_bins.push(arc),
            Some(BinBacking::Writable(vec)) => {
                shared_bins.push(Arc::new(alloc_tracked_bin_box(vec.as_slice())));
            }
            None => {}
        }
    }
    let custody = slab.cold_refs.into_iter().collect();
    DetachedTerm::Slab(ProcessSlab {
        words: slab.words,
        shared_bins,
        custody,
        root,
    })
}

fn alloc_slab_tuple(slab: &mut DetachedEtfSlab, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let idx = slab.words.len();
    slab.words.push(RawWord::tuple_header(elems.len()));
    slab.words.extend_from_slice(elems);
    RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
}

fn alloc_u64_into_slab(slab: &mut DetachedEtfSlab, v: u64) -> RawWord {
    if let Some(small) = i64::try_from(v).ok().and_then(RawWord::try_from_i64) {
        return small;
    }
    let idx = slab.words.len();
    slab.words.push(RawWord::big_int_header(false, 1));
    slab.words.push(RawWord(v));
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

fn alloc_local_ref_into_slab(slab: &mut DetachedEtfSlab, ref_id: u64) -> RawWord {
    alloc_local_ref_parts_into_slab(slab, ref_id, 0)
}

fn alloc_local_ref_parts_into_slab(slab: &mut DetachedEtfSlab, ref_id: u64, id2: u32) -> RawWord {
    let idx = slab.words.len();
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, u64::from(id2)).0);
    slab.words.push(hdr);
    slab.words.push(RawWord(ref_id));
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

fn alloc_external_pid_into_slab(
    slab: &mut DetachedEtfSlab,
    slot: NodeSlot,
    packed_id_serial: u64,
) -> RawWord {
    let idx = slab.words.len();
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, EXT_KIND_PID, u64::from(slot.0)).0);
    slab.words.push(hdr);
    slab.words.push(RawWord(packed_id_serial));
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

/// The link to the remote pid `slot`/`packed_id_serial`.
fn remote_link(slot: NodeSlot, id_serial: u64) -> dreamvm_core_actor::RemoteLink {
    dreamvm_core_actor::RemoteLink { slot, id_serial }
}

/// The remote pid `slot`/`packed_id_serial` names, as a detached term.
fn detached_external_pid(slot: NodeSlot, packed_id_serial: u64) -> DetachedTerm {
    let mut slab = DetachedEtfSlab::new();
    let pid = alloc_external_pid_into_slab(&mut slab, slot, packed_id_serial);
    detached_slab_to_term(slab, pid)
}

fn alloc_external_ref_into_slab(
    slab: &mut DetachedEtfSlab,
    remote_ref: RemoteWireRef,
) -> Result<RawWord, CoreDistErr> {
    // A reference carries 1..=5 ids; any other `len` is not a reference.
    let ids = match remote_ref.len {
        1..=5 => remote_ref.ids.get(..usize::from(remote_ref.len)),
        _ => None,
    }
    .ok_or(CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
    let encoded = dreamvm_core_word::erly_bridge::external_ref_words(remote_ref.node_slot, ids)
        .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
    let idx = slab.words.len();
    slab.words.extend_from_slice(encoded.as_words());
    Ok(RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx))
}

fn alloc_monitor_target_into_slab(
    slab: &mut DetachedEtfSlab,
    target: CoreMonitorTarget,
) -> RawWord {
    match target {
        CoreMonitorTarget::Pid {
            node_slot,
            packed_id_serial,
        } => alloc_external_pid_into_slab(slab, node_slot, packed_id_serial),
        CoreMonitorTarget::RegisteredName { name_atom } => RawWord::atom(name_atom),
    }
}

fn read_slab_tuple_elems(slab: &DetachedEtfSlab, word: RawWord) -> Option<&[RawWord]> {
    if word == RawWord::EMPTY_TUPLE {
        return Some(&[]);
    }
    if word.tag() != TAG_TUPLE {
        return None;
    }
    let idx = word.ptr_index();
    let hdr = slab.words.get(idx)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    let arity = RawWord::header_payload(hdr);
    slab.words.get(idx + 1..idx + 1 + arity)
}

fn read_slab_u64(slab: &DetachedEtfSlab, word: RawWord) -> Option<u64> {
    if let Some(s) = word.as_small() {
        return u64::try_from(s).ok();
    }
    if word.tag() != TAG_BOXED {
        return None;
    }
    let idx = word.ptr_index();
    let hdr = slab.words.get(idx)?.0;
    if (hdr & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_BIG_INT {
        return None;
    }
    if RawWord::big_int_is_negative(hdr) || RawWord::header_payload(hdr) != 1 {
        return None;
    }
    Some(slab.words.get(idx + 1)?.0)
}

fn read_slab_local_ref_id(slab: &DetachedEtfSlab, word: RawWord) -> Option<u64> {
    read_slab_local_ref_parts(slab, word).and_then(|(w1, id2)| (id2 == 0).then_some(w1))
}

fn read_slab_local_ref_parts(slab: &DetachedEtfSlab, word: RawWord) -> Option<(u64, u32)> {
    if word.tag() != TAG_BOXED {
        return None;
    }
    let idx = word.ptr_index();
    let hdr = slab.words.get(idx)?.0;
    let w1 = slab.words.get(idx + 1)?.0;
    let (id2, w1) = dreamvm_core_word::decode_local_ref_parts(hdr, w1)?;
    Some((w1, id2))
}

fn read_external_pid_parts(
    src: &impl RawWordSource,
    word: RawWord,
) -> Result<(NodeSlot, u64), CoreDistErr> {
    let tail = src
        .read_tail(word, TAG_BOXED)
        .ok_or(CoreDistErr::InvalidControlTuple("expected external pid"))?;
    let hdr = tail
        .first()
        .ok_or(CoreDistErr::InvalidControlTuple("missing external pid hdr"))?
        .0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID
        || (HeaderWord(hdr).flags() & 0b11) != EXT_KIND_PID
    {
        return Err(CoreDistErr::InvalidControlTuple(
            "expected HDR_EXTERNAL_ID pid",
        ));
    }
    let w1 = tail
        .get(1)
        .ok_or(CoreDistErr::InvalidControlTuple(
            "missing external pid payload",
        ))?
        .0;
    let slot = NodeSlot(RawWord::header_payload(hdr) as u32);
    Ok((slot, w1))
}

fn read_external_ref(slab: &DetachedEtfSlab, word: RawWord) -> Result<RemoteWireRef, CoreDistErr> {
    if word.tag() != TAG_BOXED {
        return Err(CoreDistErr::InvalidControlTuple("expected external ref"));
    }
    slab.words
        .get(word.ptr_index()..)
        .and_then(RemoteWireRef::from_words)
        .ok_or(CoreDistErr::InvalidControlTuple(
            "expected HDR_EXTERNAL_ID ref",
        ))
}

/// The receiver's option check, `erts_parse_spawn_opts/4` called with no reply tag and
/// `message_opt = 0` (`erl_process.c:12222`, from `dist.c:2930`).
///
/// OTP accepts exactly the options below, so `{reply, _}`, `{reply_tag, _}` and anything
/// unknown answer `badopt`. An improper list is `badopt` too: the parser returns `1` there,
/// and the `opts_error > 1` guard that would drop the connection never fires.
fn parse_spawn_opts_iter(
    slab: &DetachedEtfSlab,
    mut cur: RawWord,
    atoms: &AtomTable,
) -> CoreSpawnOpts {
    let mut opts = CoreSpawnOpts::default();
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    let non_negative_small = |w: RawWord| w.as_small().filter(|&n| n >= 0);
    let mut min_heap_size = 0u64;
    let mut max_heap_size = 0u64;
    while cur.tag() == TAG_CONS {
        let idx = cur.ptr_index();
        let (Some(head), Some(tail)) = (
            slab.words.get(idx).copied(),
            slab.words.get(idx + 1).copied(),
        ) else {
            opts.badopt = true;
            return opts;
        };
        cur = tail;
        if head.is_atom() {
            match name(head).as_deref() {
                Some("link") => opts.link = true,
                Some("monitor") => opts.monitor = true,
                _ => opts.badopt = true,
            }
            continue;
        }
        let Some(&[key, val]) = read_slab_tuple_elems(slab, head) else {
            opts.badopt = true;
            continue;
        };
        let valid = match name(key).as_deref() {
            Some("priority") => name(val)
                .and_then(|n| dreamvm_core_actor::ProcessPriority::from_name(&n))
                .is_some_and(|level| {
                    opts.priority = level;
                    true
                }),
            Some("async_dist") => matches!(name(val).as_deref(), Some("true" | "false")),
            Some("message_queue_data") => match name(val).as_deref() {
                Some(kind @ ("on_heap" | "off_heap")) => {
                    opts.off_heap_message_queue = kind == "off_heap";
                    true
                }
                _ => false,
            },
            Some("min_heap_size") if val.as_small().is_some() => non_negative_small(val)
                .is_some_and(|n| {
                    min_heap_size = n as u64;
                    true
                }),
            Some("max_heap_size") => read_max_heap_size(slab, val, &name).is_some_and(|n| {
                max_heap_size = n;
                true
            }),
            Some("min_bin_vheap_size") if val.as_small().is_some() => non_negative_small(val)
                .is_some_and(|n| {
                    opts.min_bin_vheap_size = n as u64;
                    true
                }),
            Some("fullsweep_after") if val.as_small().is_some() => non_negative_small(val)
                .is_some_and(|n| {
                    opts.fullsweep_after = Some(u32::try_from(n).unwrap_or(u32::MAX));
                    true
                }),
            Some("scheduler") if val.as_small().is_some() => {
                opts.scheduler = val.as_small();
                true
            }
            Some("link") => slab_list_elems(slab, val).is_some_and(|items| {
                items
                    .iter()
                    .all(|&w| name(w).as_deref() == Some("priority"))
            }),
            Some("monitor") => {
                let valid = slab_list_elems(slab, val)
                    .is_some_and(|items| items.iter().all(|&w| monitor_opt_valid(slab, w, &name)));
                if valid {
                    opts.monitor = true;
                }
                valid
            }
            _ => false,
        };
        if !valid {
            opts.badopt = true;
        } else if name(key).as_deref() == Some("link") {
            opts.link = true;
        }
    }
    if cur != RawWord::NIL || (max_heap_size != 0 && max_heap_size < min_heap_size) {
        opts.badopt = true;
    }
    opts
}

/// `erts_max_heap_size/3` (`erl_gc.c:3794`): a non-negative size, or a map with a mandatory
/// `size` and optional boolean `kill`, `error_logger` and `include_shared_binaries`.
fn read_max_heap_size(
    slab: &DetachedEtfSlab,
    val: RawWord,
    name: &impl Fn(RawWord) -> Option<String>,
) -> Option<u64> {
    if let Some(n) = val.as_small() {
        return u64::try_from(n).ok();
    }
    let is_map = val.tag() == TAG_BOXED
        && slab.words.get(val.ptr_index()).is_some_and(|h| {
            let sub = h.0 & HDR_SUBTAG_MASK;
            sub == dreamvm_core_word::HDR_FLATMAP || sub == dreamvm_core_word::HDR_HAMT_NODE
        });
    if !is_map {
        return None;
    }
    let read = slab.as_turn_read();
    let mut size = None;
    for (k, v) in dreamvm_core_heap::term_cmp::collect_map_pairs(&read, val) {
        match name(k).as_deref() {
            Some("size") => size = Some(u64::try_from(v.as_small()?).ok()?),
            Some("kill" | "error_logger" | "include_shared_binaries")
                if !matches!(name(v).as_deref(), Some("true" | "false")) =>
            {
                return None;
            }
            _ => {}
        }
    }
    size
}

/// One element of `erts_monitor_opts/2` (`bif.c:697`).
fn monitor_opt_valid(
    slab: &DetachedEtfSlab,
    w: RawWord,
    name: &impl Fn(RawWord) -> Option<String>,
) -> bool {
    if name(w).as_deref() == Some("priority") {
        return true;
    }
    let Some(&[key, val]) = read_slab_tuple_elems(slab, w) else {
        return false;
    };
    match name(key).as_deref() {
        Some("alias") => matches!(
            name(val).as_deref(),
            Some("explicit_unalias" | "demonitor" | "reply_demonitor")
        ),
        Some("tag") => true,
        _ => false,
    }
}

/// The elements of a proper list in `slab`, or `None` for an improper one.
fn slab_list_elems(slab: &DetachedEtfSlab, mut cur: RawWord) -> Option<Vec<RawWord>> {
    let mut out = Vec::new();
    while cur.tag() == TAG_CONS {
        let idx = cur.ptr_index();
        out.push(*slab.words.get(idx)?);
        cur = *slab.words.get(idx + 1)?;
    }
    (cur == RawWord::NIL).then_some(out)
}

/// `{Flags, Label, Serial, From, LastCnt}` for `token` at `serial`, built in `slab`.
fn seq_token_into_slab(
    token: &DetachedSeqTraceToken,
    serial: u64,
    slab: &mut DetachedEtfSlab,
) -> Result<RawWord, CoreDistErr> {
    let mut copy = |term: &DetachedTerm| {
        let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
        let w = term.materialize_into(&mut owner);
        owner
            .with_turn_read(w, |read, bw| copy_word_into_slab(read, bw.raw(), slab))
            .ok_or(CoreDistErr::InvalidControlTuple("seq_trace token"))?
    };
    let label = copy(&token.label)?;
    let sender = copy(&token.sender)?;
    let serial_w = alloc_u64_into_slab(slab, serial);
    let lastcnt_w = alloc_u64_into_slab(slab, token.lastcnt);
    Ok(alloc_slab_tuple(
        slab,
        &[
            RawWord::small(i64::from(token.flags)),
            label,
            serial_w,
            sender,
            lastcnt_w,
        ],
    ))
}

/// A token that arrives over distribution belongs to the receiving node's current
/// `seq_trace` epoch: only tokens held before a `reset_trace` are void.
fn parse_seq_token(
    slab: &DetachedEtfSlab,
    tok_word: RawWord,
    reset_epoch: u64,
) -> Option<DetachedSeqTraceToken> {
    let elems = read_slab_tuple_elems(slab, tok_word)?;
    if elems.len() != 5 {
        return None;
    }
    let flags = elems[0].as_small().and_then(|v| u8::try_from(v).ok())?;
    let serial = read_slab_u64(slab, elems[2])?;
    let lastcnt = read_slab_u64(slab, elems[4])?;
    let copy = |w: RawWord| {
        let mut part = DetachedEtfSlab::new();
        let copied = copy_word_into_slab(&slab.as_turn_read(), w, &mut part).ok()?;
        Some(detached_slab_to_term(part, copied))
    };
    let label = copy(elems[1])?;
    let sender = copy(elems[3])?;
    Some(DetachedSeqTraceToken {
        flags,
        label,
        serial,
        sender,
        lastcnt,
        reset_epoch,
    })
}

fn copy_word_into_slab(
    src: &impl RawWordSource,
    root: RawWord,
    dst: &mut DetachedEtfSlab,
) -> Result<RawWord, CoreDistErr> {
    if !root.is_direct_ptr() && root.tag() != TAG_OVERFLOW {
        return Ok(root);
    }
    // Iterative deep-copy from `RawWordSource` into `DetachedEtfSlab` (zero recursion;
    // refc binaries copy into fresh slab-owned shared backing, never sharing the source's).
    enum CopyStep {
        CopyToSlot { word: RawWord, dst_idx: usize },
    }
    let root_slot = dst.words.len();
    dst.words.push(RawWord::nil());
    let mut stack = vec![CopyStep::CopyToSlot {
        word: root,
        dst_idx: root_slot,
    }];
    let mut memo: HashMap<u64, RawWord> = HashMap::new();

    while let Some(CopyStep::CopyToSlot { word, dst_idx }) = stack.pop() {
        if !word.is_direct_ptr() && word.tag() != TAG_OVERFLOW {
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = word;
            }
            continue;
        }
        if let Some(&cached) = memo.get(&word.0) {
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = cached;
            }
            continue;
        }
        if word.tag() == TAG_CONS || matches!(word.as_overflow_ref(), Some((TAG_CONS, _))) {
            let tail = src
                .read_tail(word, TAG_CONS)
                .and_then(|s| s.get(..2))
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
            let h = tail[0];
            let t = tail[1];
            let base = dst.words.len();
            dst.words.push(RawWord::nil());
            dst.words.push(RawWord::nil());
            let new_w = RawWord::direct(TAG_CONS, SPACE_DETACHED, base);
            memo.insert(word.0, new_w);
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = new_w;
            }
            stack.push(CopyStep::CopyToSlot {
                word: t,
                dst_idx: base + 1,
            });
            stack.push(CopyStep::CopyToSlot {
                word: h,
                dst_idx: base,
            });
            continue;
        }
        if word.tag() == TAG_TUPLE || matches!(word.as_overflow_ref(), Some((TAG_TUPLE, _))) {
            let tail = src
                .read_tail(word, TAG_TUPLE)
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
            let hdr = tail
                .first()
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?
                .0;
            let arity = RawWord::header_payload(hdr);
            let elems = tail
                .get(1..1 + arity)
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
            let base = dst.words.len();
            dst.words.push(RawWord(hdr));
            dst.words.resize(base + 1 + arity, RawWord::nil());
            let new_w = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, base);
            memo.insert(word.0, new_w);
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = new_w;
            }
            for (i, &el) in elems.iter().enumerate().rev() {
                stack.push(CopyStep::CopyToSlot {
                    word: el,
                    dst_idx: base + 1 + i,
                });
            }
            continue;
        }
        let tail = src
            .read_tail(word, TAG_BOXED)
            .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
        let hdr = tail
            .first()
            .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?
            .0;
        let layout = dreamvm_core_heap::region::decode_header_layout(hdr)
            .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
        if layout.marks_refc_bin {
            let byte_len = RawWord::header_payload(hdr);
            let bin_id = tail
                .get(1)
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?
                .0 as u32;
            let bytes = src
                .read_bin_slice(bin_id, byte_len)
                .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
            let dst_bin_id = dst.bins.alloc_shared_bytes(bytes);
            let base = dst.words.len();
            dst.words.push(RawWord::refc_bin_header(byte_len));
            dst.words.push(RawWord(dst_bin_id as u64));
            let new_w = RawWord::direct(TAG_BOXED, SPACE_DETACHED, base);
            memo.insert(word.0, new_w);
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = new_w;
            }
            continue;
        }
        let slice = tail
            .get(..layout.total_words)
            .ok_or(CoreDistErr::Encode(EtfEncodeErr::BadTerm))?;
        let base = dst.words.len();
        dst.words.extend_from_slice(slice);
        let new_w = RawWord::direct(TAG_BOXED, SPACE_DETACHED, base);
        memo.insert(word.0, new_w);
        if let Some(slot) = dst.words.get_mut(dst_idx) {
            *slot = new_w;
        }
        for off in (layout.traced_start..layout.traced_end).rev() {
            if let Some(&child) = slice.get(off) {
                stack.push(CopyStep::CopyToSlot {
                    word: child,
                    dst_idx: base + off,
                });
            }
        }
    }

    Ok(dst.words.get(root_slot).copied().unwrap_or(RawWord::nil()))
}

#[cfg(test)]
mod dop_validation_tests {
    use super::*;

    fn encode_dist_ctrl(ctrl_term: &erly_etf::Term) -> Vec<u8> {
        let mut body = Vec::new();
        erly_etf::encode_term(ctrl_term, &mut body);
        let mut frame = Vec::with_capacity(4 + 3 + body.len());
        let len = (3 + body.len()) as u32;
        frame.extend_from_slice(&len.to_be_bytes());
        frame.push(131);
        frame.push(b'D');
        frame.push(0);
        frame.extend_from_slice(&body);
        frame
    }

    #[test]
    fn dop_group_leader_validates_leader_is_local_or_external_pid() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        nodes.set_local("b@localhost", 1);
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, member_pid, _) = dir.reserve_pid_on(0);
        let (m_sched, m_gen, m_local_id) = member_pid.as_pid().unwrap();
        let m_serial = ((u32::from(m_sched) & 0x3FF) << 14) | (u32::from(m_gen) & 0x3FFF);
        let (_, leader_local_pid, _) = dir.reserve_pid_on(0);
        let (l_sched, l_gen, l_local_id) = leader_local_pid.as_pid().unwrap();
        let l_serial = ((u32::from(l_sched) & 0x3FF) << 14) | (u32::from(l_gen) & 0x3FFF);

        let mut peer = CoreDistPeer::new(
            VmIdentity::new(&atoms, "b@localhost", 1),
            "a@localhost",
            1,
            DFlags::from_bits(0),
            &atoms,
            &nodes,
        );

        let member_etf = erly_etf::Term::Pid(erly_symbols::Pid::new(
            erly_symbols::Atom::from_static("b@localhost"),
            m_local_id,
            m_serial,
            1,
        ));

        // 1. Non-PID leader (atom) must be rejected with InvalidControlTuple.
        let bad_ctrl = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Integer(7),
            erly_etf::Term::Atom(erly_symbols::Atom::from_static("not_a_pid")),
            member_etf.clone(),
        ]);
        let bad_wire = encode_dist_ctrl(&bad_ctrl);
        let err = peer
            .feed_wire_bytes(&bad_wire, &atoms, &nodes, &dir)
            .expect_err("non-PID DOP_GROUP_LEADER must fail");
        assert!(
            matches!(err, CoreDistErr::InvalidControlTuple(_)),
            "expected InvalidControlTuple, got {err:?}"
        );

        // 2. Local PID leader must be accepted and delivered.
        let local_leader_etf = erly_etf::Term::Pid(erly_symbols::Pid::new(
            erly_symbols::Atom::from_static("b@localhost"),
            l_local_id,
            l_serial,
            1,
        ));
        let ok_local_ctrl = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Integer(7),
            local_leader_etf,
            member_etf.clone(),
        ]);
        let ok_local_wire = encode_dist_ctrl(&ok_local_ctrl);
        let out_local = peer
            .feed_wire_bytes(&ok_local_wire, &atoms, &nodes, &dir)
            .expect("local PID leader must be accepted");
        assert!(matches!(
            out_local.events.as_slice(),
            [CoreDistEvent::Delivered { opcode: 7, .. }]
        ));

        // 3. External PID leader must also be accepted and delivered.
        let ext_leader_etf = erly_etf::Term::Pid(erly_symbols::Pid::new(
            erly_symbols::Atom::from_static("a@localhost"),
            42,
            0,
            1,
        ));
        let ok_ext_ctrl =
            erly_etf::Term::Tuple(vec![erly_etf::Term::Integer(7), ext_leader_etf, member_etf]);
        let ok_ext_wire = encode_dist_ctrl(&ok_ext_ctrl);
        let out_ext = peer
            .feed_wire_bytes(&ok_ext_wire, &atoms, &nodes, &dir)
            .expect("external PID leader must be accepted");
        assert!(matches!(
            out_ext.events.as_slice(),
            [CoreDistEvent::Delivered { opcode: 7, .. }]
        ));
    }

    fn test_peer(atoms: &AtomTable, nodes: &NodeIdentityTable) -> CoreDistPeer {
        CoreDistPeer::new(
            VmIdentity::new(atoms, "b@localhost", 1),
            "a@localhost",
            1,
            DFlags::default(),
            atoms,
            nodes,
        )
    }

    #[test]
    fn spawn_options_keep_the_child_settings_the_parser_accepts() {
        let atoms = AtomTable::with_bootstrap();
        let mut slab = DetachedEtfSlab::new();
        let atom = |name: &str| RawWord::atom(atoms.intern(name));
        let mut options = vec![atom("link")];
        for (key, value) in [
            ("priority", atom("high")),
            ("message_queue_data", atom("off_heap")),
            ("min_bin_vheap_size", RawWord::small(99)),
            ("fullsweep_after", RawWord::small(5)),
            ("async_dist", atom("true")),
        ] {
            options.push(alloc_slab_tuple(&mut slab, &[atom(key), value]));
        }
        let mut list = RawWord::NIL;
        for head in options.into_iter().rev() {
            let idx = slab.words.len();
            slab.words.extend([head, list]);
            list = RawWord::direct(TAG_CONS, SPACE_DETACHED, idx);
        }
        assert_eq!(
            parse_spawn_opts_iter(&slab, list, &atoms),
            CoreSpawnOpts {
                link: true,
                priority: dreamvm_core_actor::ProcessPriority::High,
                off_heap_message_queue: true,
                min_bin_vheap_size: 99,
                fullsweep_after: Some(5),
                ..CoreSpawnOpts::default()
            }
        );
    }

    #[test]
    fn a_tail_does_not_reject_input_that_drains_to_a_short_remainder() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        nodes.set_local("b@localhost", 1);
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let mut peer = test_peer(&atoms, &nodes);
        peer.max_peer_frag_bytes = 16; // retained tail limit: 16 + 4 bytes

        // Half a tick header stays behind as the tail ...
        peer.feed_wire_bytes(&[0, 0], &atoms, &nodes, &dir).unwrap();
        assert_eq!(peer.rx_tail.len(), 2);
        // ... and 26 more bytes complete it and six more ticks: far more than
        // the limit combined, with nothing left over.
        let summary = peer
            .feed_wire_bytes(&[0; 26], &atoms, &nodes, &dir)
            .expect("only the retained remainder is bounded");
        assert_eq!(summary.ticks_received, 7);
        assert!(peer.rx_tail.is_empty());

        // An incomplete frame that would stay behind past the limit is refused.
        let mut oversized = 1000u32.to_be_bytes().to_vec();
        oversized.extend_from_slice(&[0; 30]);
        assert!(matches!(
            peer.feed_wire_bytes(&oversized, &atoms, &nodes, &dir),
            Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit))
        ));
    }

    #[test]
    fn extracting_frames_bounds_only_the_retained_tail() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        nodes.set_local("b@localhost", 1);
        let mut peer = test_peer(&atoms, &nodes);
        peer.reassembler.max_message_bytes = 16; // retained tail limit: 16 + 4 bytes

        // Half a tick header stays behind as the tail ...
        let (_, consumed, _) = peer.extract_wire_frames(&[0, 0], &atoms).unwrap();
        assert_eq!((consumed, peer.rx_tail.len()), (0, 2));
        // ... and 26 more bytes complete it and six more ticks: far more than
        // the limit combined, with nothing left over.
        let (_, consumed, ticks) = peer
            .extract_wire_frames(&[0; 26], &atoms)
            .expect("only the retained remainder is bounded");
        assert_eq!((consumed, ticks), (26, 7));
        assert!(peer.rx_tail.is_empty());

        // An incomplete frame that would stay behind past the limit is refused.
        let mut oversized = 1000u32.to_be_bytes().to_vec();
        oversized.extend_from_slice(&[0; 30]);
        assert!(matches!(
            peer.extract_wire_frames(&oversized, &atoms),
            Err(CoreDistErr::Decode(EtfDecodeErr::SystemLimit))
        ));
    }

    #[test]
    fn exit_trace_serials_wrap_instead_of_overflowing() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        nodes.set_local("b@localhost", 1);
        let mut peer = test_peer(&atoms, &nodes);
        let dying = RawWord::pid(1, 0);
        peer.upsert_dist_link(dying.0, peer.peer_slot, 9);
        let token = DetachedSeqTraceToken {
            flags: dreamvm_core_actor::seq_trace_flags::SEQ_SEND,
            label: DetachedTerm::immediate(RawWord::small(1)),
            serial: u64::MAX,
            sender: DetachedTerm::immediate(dying),
            lastcnt: 0,
            reset_epoch: 0,
        };
        let reason = DetachedEtfSlab::new();
        let mut traced = Vec::new();
        peer.notify_local_process_exit(
            dying,
            &reason.as_turn_read(),
            RawWord::atom(atoms.intern("normal")),
            Some(&token),
            &mut traced,
            &atoms,
            &nodes,
        )
        .expect("the exit is published");
        assert_eq!(traced.len(), 1);
        assert_eq!(
            traced[0].0, 0,
            "the serial wraps like an ordinary traced send"
        );
    }

    #[test]
    fn external_refs_encode_only_one_to_five_ids() {
        let wire_ref = |len| RemoteWireRef {
            node_slot: NodeSlot(1),
            ids: [1, 2, 3, 4, 5],
            len,
        };
        for len in [1, 3, 5] {
            let mut slab = DetachedEtfSlab::new();
            assert!(alloc_external_ref_into_slab(&mut slab, wire_ref(len)).is_ok());
        }
        for len in [0, 6, 255] {
            let mut slab = DetachedEtfSlab::new();
            let before = slab.words.len();
            assert!(
                matches!(
                    alloc_external_ref_into_slab(&mut slab, wire_ref(len)),
                    Err(CoreDistErr::Encode(EtfEncodeErr::SystemLimit))
                ),
                "len {len}"
            );
            assert_eq!(slab.words.len(), before, "a refused ref writes nothing");
        }
    }

    #[test]
    fn one_failed_exit_does_not_strand_the_other_relations() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        nodes.set_local("b@localhost", 1);
        let mut peer = test_peer(&atoms, &nodes);
        let dying = RawWord::pid(1, 0);
        let monitor = |len| DistInboundMonitor {
            remote_ref: RemoteWireRef {
                node_slot: peer.peer_slot,
                ids: [1, 2, 3, 0, 0],
                len,
            },
            watcher_id_serial: 5,
            watcher_slot: peer.peer_slot,
            target_pid: dying,
            target_name: None,
            local_mon_tag: 1,
        };
        // The unencodable reference comes first.
        peer.dist_monitors.extend([monitor(9), monitor(3)]);
        let reason = DetachedEtfSlab::new();

        let outcome = peer.notify_local_process_exit(
            dying,
            &reason.as_turn_read(),
            RawWord::atom(atoms.intern("normal")),
            None,
            &mut Vec::new(),
            &atoms,
            &nodes,
        );

        assert!(matches!(outcome, Err(CoreDistErr::Encode(_))));
        assert!(
            !peer.drain_wire_bytes().is_empty(),
            "the encodable monitor's exit was still published"
        );
        assert_eq!(
            peer.active_inbound_monitor_count(),
            1,
            "the failed one stays with the peer until the connection ends"
        );
    }

    #[test]
    fn unlink_id_ack_queues_behind_active_sender_stream() {
        let mut q = FairPeerTxQueue::new();
        let sender = SenderKey::Pid(42);
        // Admit a 2-fragment stream (e.g. a fragmented `DOP_PAYLOAD_EXIT`) for `sender`.
        q.push_dist_frames_for_sender(vec![vec![131, b'E', 1], vec![131, b'F', 2]], false, sender)
            .unwrap();
        // Queue a non-urgent follow-up (such as `DOP_UNLINK_ID_ACK`) for the same `sender`.
        q.push_dist_frames_for_sender(vec![vec![131, b'D', 0, 36]], false, sender)
            .unwrap();

        let (_, first, s1) = q.pop_next_wire_parts_with_sender().unwrap();
        let (_, second, s2) = q.pop_next_wire_parts_with_sender().unwrap();
        let (_, third, s3) = q.pop_next_wire_parts_with_sender().unwrap();
        assert_eq!((first[1], s1), (b'E', sender));
        assert_eq!((second[1], s2), (b'F', sender));
        assert_eq!((third[1], s3), (b'D', sender));
        assert!(q.pop_next_wire_parts_with_sender().is_none());
    }
}
