//! Distributed grain wire messages, cache-invalidation hints, and live-handoff
//! framing that splits a grain's state into chunks of at most
//! [`MAX_TELEPORT_CHUNK_BYTES`] of state data each.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use dreamvm_core_actor::grain::{
    GrainDirectory, GrainEpoch, GrainError, GrainKey, GrainResidence, SnapshotPayloadKind,
};
use dreamvm_core_word::RawWord;
use erly_etf::{
    Term, decode_with_prefix, encode_with_prefix, expect_atom, expect_list_ref, into_binary,
    into_tuple, term_to_u64,
};
use erly_symbols::{Atom, NodeName};

/// Maximum state payload bytes carried inside a single [`HandoffFrame::StateChunk`],
/// aligned with DREAM's `64 KiB` `DIST_FRAGMENT_SIZE` (`DFLAG_FRAGMENTS`).
pub const MAX_TELEPORT_CHUNK_BYTES: usize = 64 * 1024;

/// Portable cluster-wide residence descriptor exchanged in residence probes and move hints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterGrainResidence {
    /// Hosting node name.
    pub node: NodeName,
    /// Node-table slot index.
    pub node_slot: u32,
    /// Hosting node's incarnation creation counter.
    pub creation: u32,
    /// Resident actor `RawWord` pid on the hosting node.
    pub pid: RawWord,
    /// Monotonic incarnation epoch of the active grain.
    pub epoch: GrainEpoch,
    /// Active code schema version of the resident grain.
    pub schema: u32,
}

impl ClusterGrainResidence {
    /// Convert into a node-local [`GrainResidence`] directory entry.
    #[must_use]
    pub const fn to_local_residence(&self) -> GrainResidence {
        GrainResidence {
            pid: self.pid,
            node_slot: self.node_slot,
            creation: self.creation,
            epoch: self.epoch,
            schema: self.schema,
        }
    }

    /// Construct from a [`GrainResidence`] and its owning [`NodeName`].
    #[must_use]
    pub const fn from_local_residence(node: NodeName, res: GrainResidence) -> Self {
        Self {
            node,
            node_slot: res.node_slot,
            creation: res.creation,
            pid: res.pid,
            epoch: res.epoch,
            schema: res.schema,
        }
    }
}

/// 1-RTT residence probe broadcast by a newly responsible Arbiter on ring view change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrainProbeReq {
    /// Correlation identifier for the probe round.
    pub probe_id: u64,
    /// Current `ring_view_epoch` of the probing Arbiter.
    pub ring_view_epoch: u32,
    /// Target grain identity being probed.
    pub key: GrainKey,
}

/// Peer response to [`GrainProbeReq`] reporting whether `key` is currently hosted locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrainProbeResp {
    /// Correlation identifier matching [`GrainProbeReq::probe_id`].
    pub probe_id: u64,
    /// Responding peer node name.
    pub responder: NodeName,
    /// Responding peer creation counter.
    pub responder_creation: u32,
    /// Active local residence if `key` is alive on `responder`.
    pub residence: Option<ClusterGrainResidence>,
}

/// Majority-quorum lease renewal ping a node sends to every connected cluster member. Each
/// receiver compares its durable stores before deciding whether, as a voter, to answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseHeartbeatReq {
    /// Requesting node name.
    pub from_node: NodeName,
    /// Requesting node creation counter.
    pub from_creation: u32,
    /// Observed ring view epoch.
    pub ring_view_epoch: u32,
    /// Sender timestamp in milliseconds.
    pub sent_at_ms: u64,
    /// A cluster-wide key for the store of each durable grain type the sender hosts, so the
    /// receiver can tell whether the two nodes share it.
    pub durable_stores: Vec<(Atom, u128)>,
}

/// Majority-quorum lease acknowledgment returned by a live voter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseHeartbeatAck {
    /// Voter node name.
    pub voter_node: NodeName,
    /// Voter creation counter.
    pub voter_creation: u32,
    /// Voter ring view epoch.
    pub ring_view_epoch: u32,
    /// Echoed `sent_at_ms` from [`LeaseHeartbeatReq`] so the sender verifies round-trip freshness.
    pub echoed_sent_at_ms: u64,
    /// A cluster-wide key for the store of each durable grain type the voter hosts.
    pub durable_stores: Vec<(Atom, u128)>,
}

/// Peer cache-invalidation and redirection hints emitted by forwarding stubs.
///
/// Distinguishes idle passivation (`{grain_passivated, Key, Epoch}`: clear directory entry so
/// the next call consults the Arbiter) from planned live migration (`{grain_moved, Key,
/// NewNode, NewNodeSlot, NewCreation, NewPid, NewEpoch, Schema}`: redirect cache immediately).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrainCacheHint {
    /// `{grain_passivated, Key, Epoch}`: clears cached residence at `<= epoch`.
    GrainPassivated {
        /// Passivated grain identity.
        key: GrainKey,
        /// Incarnation epoch that passivated.
        epoch: GrainEpoch,
    },
    /// `{grain_moved, Key, NewNode, NewNodeSlot, NewCreation, NewPid, NewEpoch, Schema}`:
    /// redirects cached residence immediately.
    GrainMoved {
        /// Migrated grain identity.
        key: GrainKey,
        /// Destination node name.
        new_node: NodeName,
        /// Destination node-table slot.
        new_node_slot: u32,
        /// Destination node creation counter.
        new_creation: u32,
        /// Destination actor `RawWord` pid.
        new_pid: RawWord,
        /// New monotonic incarnation epoch (`>= old_epoch + 1`).
        new_epoch: GrainEpoch,
        /// Destination schema version.
        schema: u32,
    },
}

impl GrainCacheHint {
    /// Apply this hint to a peer's [`GrainDirectory`].
    ///
    /// Returns `true` when the directory removed the residence or now holds exactly the moved
    /// one; `false` when it keeps another, newer or equal-epoch, residence.
    pub fn apply_to_directory(&self, directory: &GrainDirectory) -> bool {
        match self {
            Self::GrainPassivated { key, epoch } => {
                directory.invalidate_if_epoch_at_most(key, *epoch)
            }
            Self::GrainMoved {
                key,
                new_node: _,
                new_node_slot,
                new_creation,
                new_pid,
                new_epoch,
                schema,
            } => {
                let moved = GrainResidence {
                    pid: *new_pid,
                    node_slot: *new_node_slot,
                    creation: *new_creation,
                    epoch: *new_epoch,
                    schema: *schema,
                };
                directory.insert_or_adopt(key.clone(), moved) == moved
            }
        }
    }
}

/// Names one live handoff across the cluster: handoffs from two nodes, or from two
/// incarnations of one node, never share an ID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HandoffId {
    /// Node the grain is leaving.
    pub source: NodeName,
    /// Incarnation of `source`.
    pub creation: u32,
    /// Number of the handoff within that incarnation.
    pub seq: u64,
}

impl std::fmt::Display for HandoffId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.source, self.creation, self.seq)
    }
}

/// Streaming live-handoff and state-teleportation wire frames; each state chunk carries at
/// most [`MAX_TELEPORT_CHUNK_BYTES`] of state data.
///
/// A source sends `BeginHandoff`, the state chunks and the envelopes that were waiting when
/// the grain froze, then `HandoffFlushed`, on which the target installs the grain. The
/// envelopes that reached the source later follow as further `ForwardedEnvelope` frames, the
/// tail. `TailComplete` ends them and opens the grain to the target's own callers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffFrame {
    /// Opens a live handoff stream from `from_epoch` to `new_epoch`.
    BeginHandoff {
        /// Handoff stream identifier.
        handoff_id: HandoffId,
        /// Migrating grain identity.
        key: GrainKey,
        /// Source incarnation epoch being retired.
        from_epoch: GrainEpoch,
        /// Target incarnation epoch (`> from_epoch`).
        new_epoch: GrainEpoch,
        /// State schema version.
        schema: u32,
        /// Snapshot encoding lane (`PortableEtf`, `FastLaneAndEtf`, or `OpaqueBytes`).
        payload_kind: SnapshotPayloadKind,
        /// Total expected state byte length across `total_chunks`.
        total_state_bytes: u32,
        /// Number of `StateChunk` frames to follow (`0` when `total_state_bytes == 0`).
        total_chunks: u32,
        /// Optional BLAKE3 code digest enabling `[RawWord]` fast-lane verification.
        code_blake3_hash: Option<[u8; 32]>,
    },
    /// One slice of serialized grain state, at most [`MAX_TELEPORT_CHUNK_BYTES`] long.
    StateChunk {
        /// Handoff stream identifier.
        handoff_id: HandoffId,
        /// Zero-based sequential chunk index (`0..total_chunks`).
        chunk_idx: u32,
        /// Chunk payload (`len() <= MAX_TELEPORT_CHUNK_BYTES`).
        data: Vec<u8>,
    },
    /// One FIFO envelope the source held for the grain.
    ForwardedEnvelope {
        /// Handoff stream identifier.
        handoff_id: HandoffId,
        /// Zero-based FIFO sequence number within the handoff stream, counting on through
        /// the tail.
        seq: u64,
        /// Serialized envelope payload bytes.
        envelope_bytes: Vec<u8>,
    },
    /// Installs the grain on the target and delivers the envelopes sent so far.
    HandoffFlushed {
        /// Handoff stream identifier.
        handoff_id: HandoffId,
        /// Migrated grain identity.
        key: GrainKey,
        /// Target incarnation epoch.
        new_epoch: GrainEpoch,
        /// Total `ForwardedEnvelope` frames sent prior to this barrier.
        forwarded_count: u64,
    },
    /// Ends the tail of an installed handoff: the target opens the grain to its own callers.
    TailComplete {
        /// Handoff stream identifier.
        handoff_id: HandoffId,
        /// Total `ForwardedEnvelope` frames sent, the tail included.
        forwarded_count: u64,
    },
    /// Cancels a handoff the target has not installed. The answer tells the source whether
    /// the grain is installed, so it also serves as a query after a lost reply.
    AbortHandoff {
        /// Handoff stream identifier.
        handoff_id: HandoffId,
    },
}

/// Top-level ETF-encodable distributed grain control envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrainWireMessage {
    /// 1-RTT residence probe request.
    ProbeReq(GrainProbeReq),
    /// 1-RTT residence probe response.
    ProbeResp(GrainProbeResp),
    /// Quorum lease heartbeat ping.
    LeaseReq(LeaseHeartbeatReq),
    /// Quorum lease heartbeat ack.
    LeaseAck(LeaseHeartbeatAck),
    /// Directory cache invalidation or move hint.
    CacheHint(GrainCacheHint),
    /// Live handoff / state teleportation stream frame.
    Handoff(HandoffFrame),
}

/// Completed state payload reassembled from a chunked [`HandoffFrame`] stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReassembledTeleportState {
    /// Handoff stream identifier.
    pub handoff_id: HandoffId,
    /// Grain identity.
    pub key: GrainKey,
    /// Retired source epoch.
    pub from_epoch: GrainEpoch,
    /// New destination epoch.
    pub new_epoch: GrainEpoch,
    /// State schema version.
    pub schema: u32,
    /// Payload encoding lane.
    pub payload_kind: SnapshotPayloadKind,
    /// Optional code BLAKE3 hash.
    pub code_blake3_hash: Option<[u8; 32]>,
    /// Reassembled contiguous state bytes.
    pub state_bytes: Vec<u8>,
}

/// Incremental destination-side reassembler for [`HandoffFrame::StateChunk`] frames.
#[derive(Debug)]
pub struct TeleportReassembler {
    handoff_id: HandoffId,
    key: GrainKey,
    from_epoch: GrainEpoch,
    new_epoch: GrainEpoch,
    schema: u32,
    payload_kind: SnapshotPayloadKind,
    total_state_bytes: u32,
    total_chunks: u32,
    code_blake3_hash: Option<[u8; 32]>,
    chunks: BTreeMap<u32, Vec<u8>>,
    received_bytes: usize,
}

impl TeleportReassembler {
    /// Start reassembling from a [`HandoffFrame::BeginHandoff`] header.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if `frame` is not `BeginHandoff`, `new_epoch <= from_epoch`, or
    /// byte/chunk counts are inconsistent.
    pub fn begin(frame: &HandoffFrame) -> Result<Self, GrainError> {
        let HandoffFrame::BeginHandoff {
            handoff_id,
            key,
            from_epoch,
            new_epoch,
            schema,
            payload_kind,
            total_state_bytes,
            total_chunks,
            code_blake3_hash,
        } = frame
        else {
            return Err(GrainError::HandoffFailed(
                "expected BeginHandoff frame".into(),
            ));
        };
        if *new_epoch <= *from_epoch {
            return Err(GrainError::HandoffFailed(format!(
                "non-monotonic handoff epoch: from {from_epoch:?} to {new_epoch:?}"
            )));
        }
        if (*total_state_bytes == 0 && *total_chunks != 0)
            || (*total_state_bytes > 0 && *total_chunks == 0)
        {
            return Err(GrainError::CorruptSnapshot(
                "inconsistent total_state_bytes and total_chunks in BeginHandoff".into(),
            ));
        }
        Ok(Self {
            handoff_id: handoff_id.clone(),
            key: key.clone(),
            from_epoch: *from_epoch,
            new_epoch: *new_epoch,
            schema: *schema,
            payload_kind: *payload_kind,
            total_state_bytes: *total_state_bytes,
            total_chunks: *total_chunks,
            code_blake3_hash: *code_blake3_hash,
            chunks: BTreeMap::new(),
            received_bytes: 0,
        })
    }

    /// Returns `true` once all `total_chunks` have been received.
    #[must_use]
    pub fn is_state_complete(&self) -> bool {
        self.chunks.len() == self.total_chunks as usize
    }

    /// Push one [`HandoffFrame::StateChunk`], validating its data length
    /// (`<= MAX_TELEPORT_CHUNK_BYTES`) and chunk index.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if `handoff_id` mismatches, `data` exceeds [`MAX_TELEPORT_CHUNK_BYTES`], `chunk_idx` is
    /// out of bounds, or total bytes exceed `total_state_bytes`.
    pub fn push_chunk(
        &mut self,
        handoff_id: &HandoffId,
        chunk_idx: u32,
        data: Vec<u8>,
    ) -> Result<bool, GrainError> {
        if *handoff_id != self.handoff_id {
            return Err(GrainError::HandoffFailed(format!(
                "mismatched handoff_id: expected {}, got {handoff_id}",
                self.handoff_id
            )));
        }
        if data.len() > MAX_TELEPORT_CHUNK_BYTES {
            return Err(GrainError::HandoffFailed(format!(
                "state chunk {} exceeds {} B cap ({} B)",
                chunk_idx,
                MAX_TELEPORT_CHUNK_BYTES,
                data.len()
            )));
        }
        if chunk_idx >= self.total_chunks {
            return Err(GrainError::CorruptSnapshot(format!(
                "state chunk index {chunk_idx} out of bounds for total_chunks {}",
                self.total_chunks
            )));
        }
        if self.chunks.contains_key(&chunk_idx) {
            return Ok(self.is_state_complete());
        }
        let received_bytes = self.received_bytes + data.len();
        if received_bytes > self.total_state_bytes as usize {
            return Err(GrainError::CorruptSnapshot(format!(
                "reassembled state bytes ({received_bytes}) exceed declared total_state_bytes ({})",
                self.total_state_bytes
            )));
        }
        self.received_bytes = received_bytes;
        self.chunks.insert(chunk_idx, data);
        Ok(self.is_state_complete())
    }

    /// Finish state reassembly once all chunks have arrived.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if any chunk is missing or total byte length mismatches.
    pub fn finish_state(self) -> Result<ReassembledTeleportState, GrainError> {
        if self.chunks.len() != self.total_chunks as usize {
            return Err(GrainError::HandoffFailed(format!(
                "incomplete state chunks: got {} of {}",
                self.chunks.len(),
                self.total_chunks
            )));
        }
        // The declared size comes from the peer: compare it with the bytes that arrived
        // before reserving anything for it.
        if self.received_bytes != self.total_state_bytes as usize {
            return Err(GrainError::CorruptSnapshot(format!(
                "reassembled state length {} != declared {}",
                self.received_bytes, self.total_state_bytes
            )));
        }
        let mut buf = Vec::with_capacity(self.received_bytes);
        for expected_idx in 0..self.total_chunks {
            let chunk = self.chunks.get(&expected_idx).ok_or_else(|| {
                GrainError::CorruptSnapshot(format!("missing state chunk {expected_idx}"))
            })?;
            buf.extend_from_slice(chunk);
        }
        Ok(ReassembledTeleportState {
            handoff_id: self.handoff_id,
            key: self.key,
            from_epoch: self.from_epoch,
            new_epoch: self.new_epoch,
            schema: self.schema,
            payload_kind: self.payload_kind,
            code_blake3_hash: self.code_blake3_hash,
            state_bytes: buf,
        })
    }
}

// ============================================================================
// ETF v131 Wire Encoding & Decoding (`erly_etf`)
// ============================================================================

fn atom_term(name: &str) -> Result<Term, GrainError> {
    Atom::from_utf8(name.as_bytes())
        .map(Term::Atom)
        .map_err(|e| GrainError::InvalidKey(e.to_string()))
}

fn u64_term(v: u64) -> Term {
    if let Ok(small) = u8::try_from(v) {
        Term::SmallInteger(small)
    } else if let Ok(i) = i32::try_from(v) {
        Term::Integer(i)
    } else {
        Term::Binary(v.to_be_bytes().to_vec())
    }
}

fn decode_u64_term(t: &Term) -> Result<u64, GrainError> {
    if let Some(v) = term_to_u64(t) {
        return Ok(v);
    }
    if let Term::Binary(bytes) = t
        && let Ok(arr) = <[u8; 8]>::try_from(bytes.as_slice())
    {
        return Ok(u64::from_be_bytes(arr));
    }
    Err(GrainError::HandoffFailed(
        "expected u64 term in grain wire frame".into(),
    ))
}

/// `[{GrainType, <<StoreKey:128>>}]`, one element per durable grain type.
fn encode_stores_term(stores: Vec<(Atom, u128)>) -> Term {
    if stores.is_empty() {
        return Term::Nil;
    }
    let elements = stores
        .into_iter()
        .map(|(grain_type, id)| {
            Term::Tuple(vec![
                Term::Atom(grain_type),
                Term::Binary(id.to_be_bytes().to_vec()),
            ])
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn decode_stores_term(t: &Term) -> Result<Vec<(Atom, u128)>, GrainError> {
    let malformed = || GrainError::HandoffFailed("malformed durable store list".into());
    expect_list_ref(t)
        .map_err(|_| malformed())?
        .iter()
        .map(|entry| match entry {
            Term::Tuple(pair) => match pair.as_slice() {
                [Term::Atom(grain_type), Term::Binary(id)] => {
                    let id: [u8; 16] = id.as_slice().try_into().map_err(|_| malformed())?;
                    Ok((grain_type.clone(), u128::from_be_bytes(id)))
                }
                _ => Err(malformed()),
            },
            _ => Err(malformed()),
        })
        .collect()
}

/// `{SourceNode, Creation, Seq}`.
fn encode_handoff_id_term(id: &HandoffId) -> Result<Term, GrainError> {
    Ok(Term::Tuple(vec![
        encode_node_term(&id.source)?,
        u64_term(u64::from(id.creation)),
        u64_term(id.seq),
    ]))
}

fn decode_handoff_id_term(t: &Term) -> Result<HandoffId, GrainError> {
    let Term::Tuple(parts) = t else {
        return Err(GrainError::HandoffFailed("malformed handoff ID".into()));
    };
    let [source, creation, seq] = parts.as_slice() else {
        return Err(GrainError::HandoffFailed("malformed handoff ID".into()));
    };
    Ok(HandoffId {
        source: decode_node_term(source)?,
        creation: decode_narrow_term(creation, "handoff creation")?,
        seq: decode_u64_term(seq)?,
    })
}

/// Decode a peer's pid word, refusing one that does not carry the pid tag.
fn decode_pid_term(t: &Term, field: &str) -> Result<RawWord, GrainError> {
    let word = RawWord(decode_u64_term(t)?);
    if word.as_pid().is_none() {
        return Err(GrainError::HandoffFailed(format!(
            "grain wire field {field} is not a pid"
        )));
    }
    Ok(word)
}

/// Decode a wire integer that must fit `T`: a peer's out-of-range value is refused, never
/// truncated.
fn decode_narrow_term<T: TryFrom<u64>>(t: &Term, field: &str) -> Result<T, GrainError> {
    let v = decode_u64_term(t)?;
    T::try_from(v).map_err(|_| {
        GrainError::HandoffFailed(format!("grain wire field {field} out of range: {v}"))
    })
}

fn take_any_tuple(mut term: Term) -> Result<Vec<Term>, GrainError> {
    match &mut term {
        Term::Tuple(elems) => Ok(core::mem::take(elems)),
        _ => Err(GrainError::HandoffFailed(
            "expected tuple in grain wire frame".into(),
        )),
    }
}

fn pop_elem(elems: &mut Vec<Term>) -> Result<Term, GrainError> {
    elems
        .pop()
        .ok_or_else(|| GrainError::HandoffFailed("unexpected short tuple in grain wire".into()))
}

fn encode_key_term(key: &GrainKey) -> Term {
    Term::Tuple(vec![
        Term::Atom(key.grain_type.clone()),
        Term::Binary(key.grain_id.to_vec()),
    ])
}

fn decode_key_term(term: Term) -> Result<GrainKey, GrainError> {
    let mut elems = into_tuple(term, 2)
        .map_err(|_| GrainError::InvalidKey("expected {GrainType, GrainId} tuple".into()))?;
    let id_bytes = into_binary(pop_elem(&mut elems)?)
        .map_err(|_| GrainError::InvalidKey("expected binary GrainId".into()))?;
    let grain_type = expect_atom(&elems[0])
        .map_err(|_| GrainError::InvalidKey("expected atom GrainType".into()))?
        .clone();
    Ok(GrainKey::new(grain_type, id_bytes.into_boxed_slice()))
}

fn encode_node_term(node: &NodeName) -> Result<Term, GrainError> {
    atom_term(node.as_str())
}

fn decode_node_term(term: &Term) -> Result<NodeName, GrainError> {
    let a = expect_atom(term)
        .map_err(|_| GrainError::HandoffFailed("expected atom NodeName".into()))?;
    NodeName::parse(a.as_str())
        .map_err(|e| GrainError::HandoffFailed(format!("invalid NodeName '{}': {e}", a.as_str())))
}

impl GrainWireMessage {
    /// Serialize this distributed grain control message as a standalone ETF v131 frame (`131` prefix),
    /// moving its payload bytes into the encoded term instead of copying them.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::InvalidKey`] if an internal atom name exceeds 255 bytes.
    pub fn encode_etf(self) -> Result<Vec<u8>, GrainError> {
        let term = match self {
            Self::ProbeReq(req) => Term::Tuple(vec![
                atom_term("grain_probe_req")?,
                u64_term(req.probe_id),
                u64_term(u64::from(req.ring_view_epoch)),
                encode_key_term(&req.key),
            ]),
            Self::ProbeResp(resp) => {
                let res_term = match &resp.residence {
                    None => atom_term("undefined")?,
                    Some(r) => Term::Tuple(vec![
                        encode_node_term(&r.node)?,
                        u64_term(u64::from(r.node_slot)),
                        u64_term(u64::from(r.creation)),
                        u64_term(r.pid.0),
                        u64_term(r.epoch.as_u64()),
                        u64_term(u64::from(r.schema)),
                    ]),
                };
                Term::Tuple(vec![
                    atom_term("grain_probe_resp")?,
                    u64_term(resp.probe_id),
                    encode_node_term(&resp.responder)?,
                    u64_term(u64::from(resp.responder_creation)),
                    res_term,
                ])
            }
            Self::LeaseReq(req) => Term::Tuple(vec![
                atom_term("grain_lease_req")?,
                encode_node_term(&req.from_node)?,
                u64_term(u64::from(req.from_creation)),
                u64_term(u64::from(req.ring_view_epoch)),
                u64_term(req.sent_at_ms),
                encode_stores_term(req.durable_stores),
            ]),
            Self::LeaseAck(ack) => Term::Tuple(vec![
                atom_term("grain_lease_ack")?,
                encode_node_term(&ack.voter_node)?,
                u64_term(u64::from(ack.voter_creation)),
                u64_term(u64::from(ack.ring_view_epoch)),
                u64_term(ack.echoed_sent_at_ms),
                encode_stores_term(ack.durable_stores),
            ]),
            Self::CacheHint(GrainCacheHint::GrainPassivated { key, epoch }) => Term::Tuple(vec![
                atom_term("grain_passivated")?,
                encode_key_term(&key),
                u64_term(epoch.as_u64()),
            ]),
            Self::CacheHint(GrainCacheHint::GrainMoved {
                key,
                new_node,
                new_node_slot,
                new_creation,
                new_pid,
                new_epoch,
                schema,
            }) => Term::Tuple(vec![
                atom_term("grain_moved")?,
                encode_key_term(&key),
                encode_node_term(&new_node)?,
                u64_term(u64::from(new_node_slot)),
                u64_term(u64::from(new_creation)),
                u64_term(new_pid.0),
                u64_term(new_epoch.as_u64()),
                u64_term(u64::from(schema)),
            ]),
            Self::Handoff(HandoffFrame::BeginHandoff {
                handoff_id,
                key,
                from_epoch,
                new_epoch,
                schema,
                payload_kind,
                total_state_bytes,
                total_chunks,
                code_blake3_hash,
            }) => {
                let hash_term = match code_blake3_hash {
                    Some(h) => Term::Binary(h.to_vec()),
                    None => atom_term("undefined")?,
                };
                Term::Tuple(vec![
                    atom_term("grain_begin_handoff")?,
                    encode_handoff_id_term(&handoff_id)?,
                    encode_key_term(&key),
                    u64_term(from_epoch.as_u64()),
                    u64_term(new_epoch.as_u64()),
                    u64_term(u64::from(schema)),
                    u64_term(u64::from(payload_kind as u8)),
                    u64_term(u64::from(total_state_bytes)),
                    u64_term(u64::from(total_chunks)),
                    hash_term,
                ])
            }
            Self::Handoff(HandoffFrame::StateChunk {
                handoff_id,
                chunk_idx,
                data,
            }) => Term::Tuple(vec![
                atom_term("grain_state_chunk")?,
                encode_handoff_id_term(&handoff_id)?,
                u64_term(u64::from(chunk_idx)),
                Term::Binary(data),
            ]),
            Self::Handoff(HandoffFrame::ForwardedEnvelope {
                handoff_id,
                seq,
                envelope_bytes,
            }) => Term::Tuple(vec![
                atom_term("grain_forwarded_env")?,
                encode_handoff_id_term(&handoff_id)?,
                u64_term(seq),
                Term::Binary(envelope_bytes),
            ]),
            Self::Handoff(HandoffFrame::HandoffFlushed {
                handoff_id,
                key,
                new_epoch,
                forwarded_count,
            }) => Term::Tuple(vec![
                atom_term("grain_handoff_flushed")?,
                encode_handoff_id_term(&handoff_id)?,
                encode_key_term(&key),
                u64_term(new_epoch.as_u64()),
                u64_term(forwarded_count),
            ]),
            Self::Handoff(HandoffFrame::TailComplete {
                handoff_id,
                forwarded_count,
            }) => Term::Tuple(vec![
                atom_term("grain_handoff_tail_complete")?,
                encode_handoff_id_term(&handoff_id)?,
                u64_term(forwarded_count),
            ]),
            Self::Handoff(HandoffFrame::AbortHandoff { handoff_id }) => Term::Tuple(vec![
                atom_term("grain_handoff_abort")?,
                encode_handoff_id_term(&handoff_id)?,
            ]),
        };
        Ok(encode_with_prefix(&term))
    }

    /// Decode a standalone ETF v131 byte slice into a [`GrainWireMessage`].
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if `bytes` is not valid ETF v131 or does not match a known
    /// distributed grain wire shape.
    pub fn decode_etf(bytes: &[u8]) -> Result<Self, GrainError> {
        let term = decode_with_prefix(bytes)
            .map_err(|e| GrainError::HandoffFailed(format!("ETF decode failed: {e}")))?;
        let mut elems = take_any_tuple(term)?;
        if elems.is_empty() {
            return Err(GrainError::HandoffFailed("empty grain wire tuple".into()));
        }
        let tag = expect_atom(&elems[0])
            .map_err(|_| GrainError::HandoffFailed("expected atom tag in grain wire tuple".into()))?
            .as_str()
            .to_owned();

        match tag.as_str() {
            "grain_probe_req" if elems.len() == 4 => {
                let key = decode_key_term(pop_elem(&mut elems)?)?;
                let ring_view_epoch = decode_narrow_term::<u32>(&elems[2], "ring_view_epoch")?;
                let probe_id = decode_u64_term(&elems[1])?;
                Ok(Self::ProbeReq(GrainProbeReq {
                    probe_id,
                    ring_view_epoch,
                    key,
                }))
            }
            "grain_probe_resp" if elems.len() == 5 => {
                let res_term = pop_elem(&mut elems)?;
                let responder_creation =
                    decode_narrow_term::<u32>(&elems[3], "responder_creation")?;
                let responder = decode_node_term(&elems[2])?;
                let probe_id = decode_u64_term(&elems[1])?;
                let residence = if expect_atom(&res_term).is_ok_and(|a| a.as_str() == "undefined") {
                    None
                } else {
                    let r_elems = into_tuple(res_term, 6)
                        .map_err(|_| GrainError::HandoffFailed("invalid residence tuple".into()))?;
                    Some(ClusterGrainResidence {
                        node: decode_node_term(&r_elems[0])?,
                        node_slot: decode_narrow_term::<u32>(&r_elems[1], "node_slot")?,
                        creation: decode_narrow_term::<u32>(&r_elems[2], "creation")?,
                        pid: decode_pid_term(&r_elems[3], "pid")?,
                        epoch: GrainEpoch(decode_u64_term(&r_elems[4])?),
                        schema: decode_narrow_term::<u32>(&r_elems[5], "schema")?,
                    })
                };
                Ok(Self::ProbeResp(GrainProbeResp {
                    probe_id,
                    responder,
                    responder_creation,
                    residence,
                }))
            }
            "grain_lease_req" if elems.len() == 6 => Ok(Self::LeaseReq(LeaseHeartbeatReq {
                from_node: decode_node_term(&elems[1])?,
                from_creation: decode_narrow_term::<u32>(&elems[2], "from_creation")?,
                ring_view_epoch: decode_narrow_term::<u32>(&elems[3], "ring_view_epoch")?,
                sent_at_ms: decode_u64_term(&elems[4])?,
                durable_stores: decode_stores_term(&elems[5])?,
            })),
            "grain_lease_ack" if elems.len() == 6 => Ok(Self::LeaseAck(LeaseHeartbeatAck {
                voter_node: decode_node_term(&elems[1])?,
                voter_creation: decode_narrow_term::<u32>(&elems[2], "voter_creation")?,
                ring_view_epoch: decode_narrow_term::<u32>(&elems[3], "ring_view_epoch")?,
                echoed_sent_at_ms: decode_u64_term(&elems[4])?,
                durable_stores: decode_stores_term(&elems[5])?,
            })),
            "grain_passivated" if elems.len() == 3 => {
                let epoch = GrainEpoch(decode_u64_term(&elems[2])?);
                let _ = pop_elem(&mut elems)?;
                let key = decode_key_term(pop_elem(&mut elems)?)?;
                Ok(Self::CacheHint(GrainCacheHint::GrainPassivated {
                    key,
                    epoch,
                }))
            }
            "grain_moved" if elems.len() == 8 => {
                let schema = decode_narrow_term::<u32>(&elems[7], "schema")?;
                let new_epoch = GrainEpoch(decode_u64_term(&elems[6])?);
                let new_pid = decode_pid_term(&elems[5], "new_pid")?;
                let new_creation = decode_narrow_term::<u32>(&elems[4], "new_creation")?;
                let new_node_slot = decode_narrow_term::<u32>(&elems[3], "new_node_slot")?;
                let new_node = decode_node_term(&elems[2])?;
                elems.truncate(2);
                let key = decode_key_term(pop_elem(&mut elems)?)?;
                Ok(Self::CacheHint(GrainCacheHint::GrainMoved {
                    key,
                    new_node,
                    new_node_slot,
                    new_creation,
                    new_pid,
                    new_epoch,
                    schema,
                }))
            }
            "grain_begin_handoff" if elems.len() == 10 => {
                let hash_term = pop_elem(&mut elems)?;
                let code_blake3_hash =
                    if expect_atom(&hash_term).is_ok_and(|a| a.as_str() == "undefined") {
                        None
                    } else {
                        let bytes = into_binary(hash_term).map_err(|_| {
                            GrainError::HandoffFailed("expected binary blake3 hash".into())
                        })?;
                        let arr: [u8; 32] = bytes.try_into().map_err(|_| {
                            GrainError::HandoffFailed("blake3 hash must be 32 bytes".into())
                        })?;
                        Some(arr)
                    };
                let total_chunks = decode_narrow_term::<u32>(&elems[8], "total_chunks")?;
                let total_state_bytes = decode_narrow_term::<u32>(&elems[7], "total_state_bytes")?;
                let kind_tag = decode_narrow_term::<u8>(&elems[6], "payload_kind")?;
                let payload_kind = SnapshotPayloadKind::from_u8(kind_tag)?;
                let schema = decode_narrow_term::<u32>(&elems[5], "schema")?;
                let new_epoch = GrainEpoch(decode_u64_term(&elems[4])?);
                let from_epoch = GrainEpoch(decode_u64_term(&elems[3])?);
                let handoff_id = decode_handoff_id_term(&elems[1])?;
                elems.truncate(3);
                let key = decode_key_term(pop_elem(&mut elems)?)?;
                Ok(Self::Handoff(HandoffFrame::BeginHandoff {
                    handoff_id,
                    key,
                    from_epoch,
                    new_epoch,
                    schema,
                    payload_kind,
                    total_state_bytes,
                    total_chunks,
                    code_blake3_hash,
                }))
            }
            "grain_state_chunk" if elems.len() == 4 => {
                let data = into_binary(pop_elem(&mut elems)?)
                    .map_err(|_| GrainError::HandoffFailed("expected binary chunk data".into()))?;
                let chunk_idx = decode_narrow_term::<u32>(&elems[2], "chunk_idx")?;
                let handoff_id = decode_handoff_id_term(&elems[1])?;
                Ok(Self::Handoff(HandoffFrame::StateChunk {
                    handoff_id,
                    chunk_idx,
                    data,
                }))
            }
            "grain_forwarded_env" if elems.len() == 4 => {
                let envelope_bytes = into_binary(pop_elem(&mut elems)?).map_err(|_| {
                    GrainError::HandoffFailed("expected binary forwarded envelope".into())
                })?;
                let seq = decode_u64_term(&elems[2])?;
                let handoff_id = decode_handoff_id_term(&elems[1])?;
                Ok(Self::Handoff(HandoffFrame::ForwardedEnvelope {
                    handoff_id,
                    seq,
                    envelope_bytes,
                }))
            }
            "grain_handoff_flushed" if elems.len() == 5 => {
                let forwarded_count = decode_u64_term(&elems[4])?;
                let new_epoch = GrainEpoch(decode_u64_term(&elems[3])?);
                let handoff_id = decode_handoff_id_term(&elems[1])?;
                elems.truncate(3);
                let key = decode_key_term(pop_elem(&mut elems)?)?;
                Ok(Self::Handoff(HandoffFrame::HandoffFlushed {
                    handoff_id,
                    key,
                    new_epoch,
                    forwarded_count,
                }))
            }
            "grain_handoff_tail_complete" if elems.len() == 3 => {
                Ok(Self::Handoff(HandoffFrame::TailComplete {
                    handoff_id: decode_handoff_id_term(&elems[1])?,
                    forwarded_count: decode_u64_term(&elems[2])?,
                }))
            }
            "grain_handoff_abort" if elems.len() == 2 => {
                Ok(Self::Handoff(HandoffFrame::AbortHandoff {
                    handoff_id: decode_handoff_id_term(&elems[1])?,
                }))
            }
            other => Err(GrainError::HandoffFailed(format!(
                "unrecognized or malformed grain wire message '{other}'"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handoff_id() -> HandoffId {
        HandoffId {
            source: NodeName::parse("a@host").unwrap(),
            creation: 1,
            seq: 1,
        }
    }

    fn begin(total_state_bytes: u32, total_chunks: u32) -> HandoffFrame {
        HandoffFrame::BeginHandoff {
            handoff_id: handoff_id(),
            key: GrainKey::from_static("room", "r"),
            from_epoch: GrainEpoch(1),
            new_epoch: GrainEpoch(2),
            schema: 1,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            total_state_bytes,
            total_chunks,
            code_blake3_hash: None,
        }
    }

    /// A refused chunk leaves the byte count as it was, so the right chunk still fits.
    #[test]
    fn a_refused_chunk_counts_no_bytes() {
        let mut reasm = TeleportReassembler::begin(&begin(10, 2)).unwrap();
        assert!(reasm.push_chunk(&handoff_id(), 0, vec![0; 11]).is_err());
        assert_eq!(reasm.push_chunk(&handoff_id(), 0, vec![1; 5]), Ok(false));
        assert_eq!(reasm.push_chunk(&handoff_id(), 1, vec![2; 5]), Ok(true));
        assert_eq!(reasm.finish_state().unwrap().state_bytes.len(), 10);
    }

    /// A stream shorter than its declared size is refused before anything is reserved for
    /// the declared size. The check runs again in a child whose address space is capped
    /// below that size, where reserving it would abort instead of being granted lazily.
    #[cfg(unix)]
    #[test]
    fn a_short_stream_is_refused_before_reserving_its_declared_size() {
        const CAPPED: &str = "DREAMVM_CAPPED_RESERVATION_PROBE";
        let mut reasm = TeleportReassembler::begin(&begin(u32::MAX, 1)).unwrap();
        assert_eq!(reasm.push_chunk(&handoff_id(), 0, vec![7]), Ok(true));
        assert!(matches!(
            reasm.finish_state(),
            Err(GrainError::CorruptSnapshot(_))
        ));
        if std::env::var_os(CAPPED).is_some() {
            return;
        }

        let out = dreamvm_test_toolchain::output_bounded(
            std::process::Command::new("sh")
                .arg("-c")
                .arg("ulimit -v 3145728 && exec \"$0\" \"$@\"")
                .arg(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    "grain_dist::protocol::tests::a_short_stream_is_refused_before_reserving_its_declared_size",
                    "--test-threads=1",
                ])
                .env(CAPPED, "1"),
            std::time::Duration::from_secs(30),
        );
        assert!(
            out.status.success(),
            "the capped run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "the capped run did not run the check: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    /// A heartbeat carries the sender's durable stores across the wire unchanged.
    #[test]
    fn heartbeats_carry_durable_store_ids() {
        let stores = vec![
            (Atom::from_static("cart"), u128::MAX - 7),
            (Atom::from_static("wallet"), 42),
        ];
        let req = LeaseHeartbeatReq {
            from_node: NodeName::parse("a@host").unwrap(),
            from_creation: 1,
            ring_view_epoch: 2,
            sent_at_ms: 3,
            durable_stores: stores.clone(),
        };
        let wire = GrainWireMessage::LeaseReq(req.clone())
            .encode_etf()
            .unwrap();
        assert_eq!(
            GrainWireMessage::decode_etf(&wire).unwrap(),
            GrainWireMessage::LeaseReq(req)
        );
        let ack = LeaseHeartbeatAck {
            voter_node: NodeName::parse("b@host").unwrap(),
            voter_creation: 1,
            ring_view_epoch: 2,
            echoed_sent_at_ms: 3,
            durable_stores: Vec::new(),
        };
        let wire = GrainWireMessage::LeaseAck(ack.clone())
            .encode_etf()
            .unwrap();
        assert_eq!(
            GrainWireMessage::decode_etf(&wire).unwrap(),
            GrainWireMessage::LeaseAck(ack)
        );
    }

    /// The frames that end a handoff cross the wire unchanged.
    #[test]
    fn closing_handoff_frames_round_trip() {
        for frame in [
            HandoffFrame::TailComplete {
                handoff_id: handoff_id(),
                forwarded_count: 3,
            },
            HandoffFrame::AbortHandoff {
                handoff_id: HandoffId {
                    seq: u64::MAX,
                    ..handoff_id()
                },
            },
        ] {
            let message = GrainWireMessage::Handoff(frame);
            let wire = message.clone().encode_etf().unwrap();
            assert_eq!(GrainWireMessage::decode_etf(&wire).unwrap(), message);
        }
    }

    /// A peer's pid word must carry the pid tag.
    #[test]
    fn a_moved_hint_without_a_pid_is_refused() {
        let hint = |new_pid: RawWord| {
            GrainWireMessage::CacheHint(GrainCacheHint::GrainMoved {
                key: GrainKey::from_static("room", "r"),
                new_node: NodeName::parse("b@host").unwrap(),
                new_node_slot: 1,
                new_creation: 1,
                new_pid,
                new_epoch: GrainEpoch(2),
                schema: 1,
            })
            .encode_etf()
            .unwrap()
        };
        assert!(GrainWireMessage::decode_etf(&hint(RawWord::pid(9, 0))).is_ok());
        assert!(GrainWireMessage::decode_etf(&hint(RawWord::small(9))).is_err());
    }

    /// A wire integer too wide for its field is refused instead of truncated.
    #[test]
    fn an_out_of_range_wire_field_is_refused() {
        let frame = |total_state_bytes: u64| {
            encode_with_prefix(&Term::Tuple(vec![
                atom_term("grain_begin_handoff").unwrap(),
                encode_handoff_id_term(&handoff_id()).unwrap(),
                encode_key_term(&GrainKey::from_static("room", "r")),
                u64_term(1),
                u64_term(2),
                u64_term(1),
                u64_term(u64::from(SnapshotPayloadKind::PortableEtf as u8)),
                u64_term(total_state_bytes),
                u64_term(1),
                atom_term("undefined").unwrap(),
            ]))
        };
        assert!(GrainWireMessage::decode_etf(&frame(5)).is_ok());
        assert!(GrainWireMessage::decode_etf(&frame((1 << 32) + 5)).is_err());
    }
}
