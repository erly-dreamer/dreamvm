//! Prepared distribution sends over already encoded ETF term bodies.
//!
//! This module supplies a narrow seam for runtimes that already own a
//! bounded, validated ETF encoder. The distribution layer still chooses and
//! constructs the control tuple, validates negotiated capabilities, and owns
//! framing. The caller supplies only the message and optional sequence-trace
//! token term bodies, split into retained chunks.

use core::fmt;
use std::sync::Arc;

use erly_etf::EncodedEtfChunk;
use erly_symbols::{Atom, Pid, Ref};

use crate::{DFlag, DFlags, SpawnReplyFlags, SpawnResult};

const ETF_VERSION: u8 = 131;
const TAG_DIST_HEADER: u8 = b'D';
const TAG_PASSTHROUGH: u8 = b'p';
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_INTEGER_EXT: u8 = 98;
const TAG_SMALL_TUPLE_EXT: u8 = 104;
const TAG_SMALL_BIG_EXT: u8 = 110;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;

enum PreencodedEtfChunks {
    Copied(Vec<Box<[u8]>>),
    Retained(Vec<EncodedEtfChunk>),
}

impl PreencodedEtfChunks {
    fn len(&self) -> usize {
        match self {
            Self::Copied(chunks) => chunks.len(),
            Self::Retained(chunks) => chunks.len(),
        }
    }

    fn segment(&self, index: usize) -> &[u8] {
        match self {
            Self::Copied(chunks) => &chunks[index],
            Self::Retained(chunks) => chunks[index].as_ref(),
        }
    }
}

/// A rejected retained segment sequence with every original source returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreencodedEtfSegmentsRejection {
    kind: PreencodedEtfTermRejectionKind,
    segments: Vec<EncodedEtfChunk>,
}

impl PreencodedEtfSegmentsRejection {
    /// Return the rejection reason and exact unchanged segment sequence.
    pub fn into_parts(self) -> (PreencodedEtfTermRejectionKind, Vec<EncodedEtfChunk>) {
        (self.kind, self.segments)
    }
}

/// A version-free ETF term body retained as independently owned chunks.
///
/// The constructor validates the storage envelope, not ETF syntax. This type
/// is intentionally hidden from generated documentation: it is an integration
/// seam for a caller whose own bounded ETF encoder has already validated and
/// emitted exactly one term. Passing arbitrary bytes can make the peer reject
/// the distribution frame, but cannot violate memory safety.
#[doc(hidden)]
pub struct PreencodedEtfTerm {
    prefix: Option<Box<[u8]>>,
    chunks: PreencodedEtfChunks,
    suffix: Option<Box<[u8]>>,
    len: u32,
}

impl fmt::Debug for PreencodedEtfTerm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreencodedEtfTerm")
            .field("chunk_count", &self.segment_count())
            .field("len", &self.len)
            .finish()
    }
}

/// Why a chunk sequence could not become a [`PreencodedEtfTerm`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreencodedEtfTermRejectionKind {
    /// A term body or one of its chunks was empty.
    Empty,
    /// The total body length does not fit the ETF `u32` width.
    LengthOverflow,
}

/// A failed preencoded-term construction with the exact chunks returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreencodedEtfTermRejection {
    kind: PreencodedEtfTermRejectionKind,
    chunks: Vec<Box<[u8]>>,
}

impl PreencodedEtfTermRejection {
    /// Consume the rejection into its reason and unchanged chunks.
    pub fn into_parts(self) -> (PreencodedEtfTermRejectionKind, Vec<Box<[u8]>>) {
        (self.kind, self.chunks)
    }
}

impl PreencodedEtfTerm {
    /// Retain a non-empty sequence of non-empty, version-free ETF chunks.
    ///
    /// The exact chunks are returned on rejection. No chunk is copied or
    /// flattened.
    pub fn try_from_chunks(chunks: Vec<Box<[u8]>>) -> Result<Self, PreencodedEtfTermRejection> {
        if chunks.is_empty() || chunks.iter().any(|chunk| chunk.is_empty()) {
            return Err(PreencodedEtfTermRejection {
                kind: PreencodedEtfTermRejectionKind::Empty,
                chunks,
            });
        }
        let Some(len) = chunks
            .iter()
            .try_fold(0usize, |sum, chunk| sum.checked_add(chunk.len()))
            .and_then(|len| u32::try_from(len).ok())
        else {
            return Err(PreencodedEtfTermRejection {
                kind: PreencodedEtfTermRejectionKind::LengthOverflow,
                chunks,
            });
        };
        Ok(Self {
            prefix: None,
            chunks: PreencodedEtfChunks::Copied(chunks),
            suffix: None,
            len,
        })
    }

    /// Retain constant tuple/control segments around an existing chunk batch.
    ///
    /// No middle chunk is copied, flattened, or moved into a second vector.
    pub fn try_from_wrapped_chunks(
        prefix: Box<[u8]>,
        chunks: Vec<Box<[u8]>>,
        suffix: Box<[u8]>,
    ) -> Result<Self, WrappedPreencodedEtfTermRejection> {
        if prefix.is_empty()
            || suffix.is_empty()
            || chunks.is_empty()
            || chunks.iter().any(|chunk| chunk.is_empty())
        {
            return Err(WrappedPreencodedEtfTermRejection {
                kind: PreencodedEtfTermRejectionKind::Empty,
                prefix,
                chunks,
                suffix,
            });
        }
        let Some(len) = chunks
            .iter()
            .try_fold(prefix.len(), |sum, chunk| sum.checked_add(chunk.len()))
            .and_then(|len| len.checked_add(suffix.len()))
            .and_then(|len| u32::try_from(len).ok())
        else {
            return Err(WrappedPreencodedEtfTermRejection {
                kind: PreencodedEtfTermRejectionKind::LengthOverflow,
                prefix,
                chunks,
                suffix,
            });
        };
        Ok(Self {
            prefix: Some(prefix),
            chunks: PreencodedEtfChunks::Copied(chunks),
            suffix: Some(suffix),
            len,
        })
    }

    /// Retain non-empty immutable segments emitted by a validated ETF encoder.
    ///
    /// Copied headers can use `EncodedEtfChunk::from(Box<[u8]>)` alongside borrowed
    /// immutable payload owners. Rejection returns the original segment vector.
    pub fn try_from_segments(
        segments: Vec<EncodedEtfChunk>,
    ) -> Result<Self, PreencodedEtfSegmentsRejection> {
        if segments.is_empty() || segments.iter().any(|segment| segment.as_ref().is_empty()) {
            return Err(PreencodedEtfSegmentsRejection {
                kind: PreencodedEtfTermRejectionKind::Empty,
                segments,
            });
        }
        let Some(len) = segments
            .iter()
            .try_fold(0usize, |sum, segment| {
                sum.checked_add(segment.as_ref().len())
            })
            .and_then(|len| u32::try_from(len).ok())
        else {
            return Err(PreencodedEtfSegmentsRejection {
                kind: PreencodedEtfTermRejectionKind::LengthOverflow,
                segments,
            });
        };
        Ok(Self {
            prefix: None,
            chunks: PreencodedEtfChunks::Retained(segments),
            suffix: None,
            len,
        })
    }

    /// Retain constant segments around an immutable encoded segment batch.
    ///
    /// Rejection returns the exact prefix, segment vector, and suffix. No
    /// source is flattened, copied, or moved into a replacement vector.
    pub fn try_from_wrapped_segments(
        prefix: Box<[u8]>,
        segments: Vec<EncodedEtfChunk>,
        suffix: Box<[u8]>,
    ) -> Result<Self, WrappedPreencodedEtfSegmentsRejection> {
        if prefix.is_empty()
            || suffix.is_empty()
            || segments.is_empty()
            || segments.iter().any(EncodedEtfChunk::is_empty)
        {
            return Err(WrappedPreencodedEtfSegmentsRejection {
                kind: PreencodedEtfTermRejectionKind::Empty,
                prefix,
                segments,
                suffix,
            });
        }
        let Some(len) = segments
            .iter()
            .try_fold(prefix.len(), |sum, segment| sum.checked_add(segment.len()))
            .and_then(|len| len.checked_add(suffix.len()))
            .and_then(|len| u32::try_from(len).ok())
        else {
            return Err(WrappedPreencodedEtfSegmentsRejection {
                kind: PreencodedEtfTermRejectionKind::LengthOverflow,
                prefix,
                segments,
                suffix,
            });
        };
        Ok(Self {
            prefix: Some(prefix),
            chunks: PreencodedEtfChunks::Retained(segments),
            suffix: Some(suffix),
            len,
        })
    }

    fn len(&self) -> usize {
        self.len as usize
    }

    fn segment_count(&self) -> usize {
        usize::from(self.prefix.is_some()) + self.chunks.len() + usize::from(self.suffix.is_some())
    }

    fn segment(&self, index: usize) -> &[u8] {
        let mut index = index;
        if let Some(prefix) = self.prefix.as_deref() {
            if index == 0 {
                return prefix;
            }
            index -= 1;
        }
        if index < self.chunks.len() {
            return self.chunks.segment(index);
        }
        index -= self.chunks.len();
        if index == 0
            && let Some(suffix) = self.suffix.as_deref()
        {
            return suffix;
        }
        &[]
    }
}

/// A rejected prefix/middle/suffix term with every source returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct WrappedPreencodedEtfTermRejection {
    kind: PreencodedEtfTermRejectionKind,
    prefix: Box<[u8]>,
    chunks: Vec<Box<[u8]>>,
    suffix: Box<[u8]>,
}

impl WrappedPreencodedEtfTermRejection {
    /// Consume the rejection into its reason and exact unchanged storage.
    #[allow(clippy::type_complexity)] // Exact storage return avoids a second allocation.
    pub fn into_parts(
        self,
    ) -> (
        PreencodedEtfTermRejectionKind,
        Box<[u8]>,
        Vec<Box<[u8]>>,
        Box<[u8]>,
    ) {
        (self.kind, self.prefix, self.chunks, self.suffix)
    }
}

/// A rejected wrapped segment term retaining every original source.
#[doc(hidden)]
#[derive(Debug)]
pub struct WrappedPreencodedEtfSegmentsRejection {
    kind: PreencodedEtfTermRejectionKind,
    prefix: Box<[u8]>,
    segments: Vec<EncodedEtfChunk>,
    suffix: Box<[u8]>,
}

impl WrappedPreencodedEtfSegmentsRejection {
    /// Return the reason and exact unchanged prefix, middle, and suffix.
    #[allow(clippy::type_complexity)] // Exact storage return avoids a second allocation.
    pub fn into_parts(
        self,
    ) -> (
        PreencodedEtfTermRejectionKind,
        Box<[u8]>,
        Vec<EncodedEtfChunk>,
        Box<[u8]>,
    ) {
        (self.kind, self.prefix, self.segments, self.suffix)
    }
}

/// The destination of a prepared distribution send.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub enum PreparedDistSendTarget {
    /// A remote process identifier.
    Pid {
        /// Remote process identifier.
        pid: Pid,
        /// EEP-76 priority-send request.
        priority: bool,
    },
    /// A registered process name on the selected peer connection.
    RegName {
        /// Registered process name.
        name: Atom,
        /// EEP-76 priority-send request.
        priority: bool,
    },
    /// A remote process alias.
    Alias {
        /// Remote process alias.
        alias: Ref,
        /// EEP-76 priority-send request.
        priority: bool,
    },
}

fn max_prepared_body_len() -> usize {
    (u32::MAX as usize).min(usize::MAX - 4)
}

/// Compute the exact combined ETF token-plus-payload budget for one prepared
/// send under a negotiated connection and the distribution protocol body limit.
#[doc(hidden)]
pub fn prepared_dist_send_term_budget(
    flags: DFlags,
    from: &Pid,
    target: &PreparedDistSendTarget,
    traced: bool,
) -> Result<usize, PreparedDistSendFailureKind> {
    if matches!(target, PreparedDistSendTarget::Alias { .. })
        && !flags.contains(DFlag::AltactSig)
        && !flags.contains(DFlag::Alias)
    {
        return Err(PreparedDistSendFailureKind::FeatureNotNegotiated(
            DFlag::Alias,
        ));
    }
    let has_dist_header =
        flags.contains(DFlag::DistHdrAtomCache) || flags.contains(DFlag::Fragments);
    let dist_prefix_len: usize = if has_dist_header { 3 } else { 2 };
    let payload_version_len = usize::from(!has_dist_header);
    let control_len = control_prefix_len_parts(flags, from, target, traced);
    let body_budget = max_prepared_body_len()
        .checked_sub(dist_prefix_len + control_len + payload_version_len)
        .ok_or(PreparedDistSendFailureKind::FrameTooLarge)?;
    Ok(body_budget)
}

/// One source-conserving distribution send whose ETF terms are already encoded.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedDistSend {
    from: Pid,
    target: PreparedDistSendTarget,
    trace_token: Option<PreencodedEtfTerm>,
    message: PreencodedEtfTerm,
}

/// Compute the exact combined ETF options, token, and arguments budget for one
/// prepared spawn request under a negotiated connection and the distribution protocol body limit.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)] // The fields are the op-29 wire tuple.
pub fn prepared_dist_spawn_request_term_budget(
    flags: DFlags,
    request_id: &Ref,
    from: &Pid,
    group_leader: &Pid,
    module: &Atom,
    function: &Atom,
    arity: u32,
) -> Result<usize, PreparedDistSpawnRequestFailureKind> {
    if !flags.contains(DFlag::Spawn) {
        return Err(PreparedDistSpawnRequestFailureKind::FeatureNotNegotiated(
            DFlag::Spawn,
        ));
    }
    let has_dist_header =
        flags.contains(DFlag::DistHdrAtomCache) || flags.contains(DFlag::Fragments);
    let dist_prefix_len: usize = if has_dist_header { 3 } else { 2 };
    let payload_version_len = usize::from(!has_dist_header);
    let control_len =
        spawn_control_prefix_len_parts(request_id, from, group_leader, module, function, arity);
    let body_budget = max_prepared_body_len()
        .checked_sub(dist_prefix_len + control_len + payload_version_len)
        .ok_or(PreparedDistSpawnRequestFailureKind::FrameTooLarge)?;
    Ok(body_budget)
}

pub(crate) fn prepared_dist_spawn_reply_term_budget(
    flags: DFlags,
    reply: &PreparedDistSpawnReply,
) -> Result<usize, PreparedDistSpawnReplyFailureKind> {
    if !flags.contains(DFlag::Spawn) {
        return Err(PreparedDistSpawnReplyFailureKind::FeatureNotNegotiated(
            DFlag::Spawn,
        ));
    }
    let has_dist_header =
        flags.contains(DFlag::DistHdrAtomCache) || flags.contains(DFlag::Fragments);
    let dist_prefix_len: usize = if has_dist_header { 3 } else { 2 };
    let control_len = spawn_reply_control_len(reply);
    let body_budget = max_prepared_body_len()
        .checked_sub(dist_prefix_len + control_len)
        .ok_or(PreparedDistSpawnReplyFailureKind::FrameTooLarge)?;
    Ok(body_budget)
}

/// One source-conserving spawn request whose variable ETF terms are encoded.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedDistSpawnRequest {
    request_id: Ref,
    from: Pid,
    group_leader: Pid,
    module: Atom,
    function: Atom,
    arity: u32,
    options: PreencodedEtfTerm,
    trace_token: Option<PreencodedEtfTerm>,
    arguments: PreencodedEtfTerm,
}

/// One source-conserving spawn reply whose control tuple is framed before any
/// connection relationship state becomes visible.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedDistSpawnReply {
    request_id: Ref,
    to: Pid,
    flags: SpawnReplyFlags,
    result: SpawnResult,
    trace_token: Option<PreencodedEtfTerm>,
}

impl PreparedDistSpawnReply {
    /// Construct one unframed reply without mutating connection state.
    pub fn new(request_id: Ref, to: Pid, flags: SpawnReplyFlags, result: SpawnResult) -> Self {
        Self {
            request_id,
            to,
            flags,
            result,
            trace_token: None,
        }
    }

    /// Retain the original sequence-trace token as a separate control segment.
    pub fn with_trace_token(mut self, trace_token: PreencodedEtfTerm) -> Self {
        self.trace_token = Some(trace_token);
        self
    }
}

impl PreparedDistSpawnRequest {
    /// Construct a request without encoding or copying either variable term.
    #[allow(clippy::too_many_arguments)] // The fields are the op-29 wire tuple.
    pub fn new(
        request_id: Ref,
        from: Pid,
        group_leader: Pid,
        module: Atom,
        function: Atom,
        arity: u32,
        options: PreencodedEtfTerm,
        arguments: PreencodedEtfTerm,
    ) -> Self {
        Self {
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
            options,
            trace_token: None,
            arguments,
        }
    }

    /// Retain the original sequence-trace token after the options control term.
    pub fn with_trace_token(mut self, trace_token: PreencodedEtfTerm) -> Self {
        self.trace_token = Some(trace_token);
        self
    }
}

/// Why a [`PreparedDistSpawnRequest`] could not be framed.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedDistSpawnRequestFailureKind {
    /// The runtime adapter no longer owns a live negotiated connection.
    ConnectionClosed,
    /// The peer did not negotiate distributed spawning.
    FeatureNotNegotiated(DFlag),
    /// The complete distribution frame body exceeds the `u32` wire width.
    FrameTooLarge,
    /// The bounded scalar control-prefix allocation could not be admitted.
    Allocation,
}

/// Why a [`PreparedDistSpawnReply`] could not be framed.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedDistSpawnReplyFailureKind {
    /// The runtime adapter no longer owns a live negotiated connection.
    ConnectionClosed,
    /// Distributed spawning was not negotiated on this connection.
    FeatureNotNegotiated(DFlag),
    /// The complete distribution frame body exceeds the `u32` wire width.
    FrameTooLarge,
    /// The bounded control-frame allocation could not be admitted.
    Allocation,
}

/// A failed spawn-request preparation with the exact source returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedDistSpawnRequestFailure {
    kind: PreparedDistSpawnRequestFailureKind,
    request: PreparedDistSpawnRequest,
}

/// A failed spawn-reply preparation with the exact source returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedDistSpawnReplyFailure {
    kind: PreparedDistSpawnReplyFailureKind,
    reply: PreparedDistSpawnReply,
}

impl PreparedDistSpawnReplyFailure {
    /// Return an exact source when an adapter has no live connection.
    pub fn connection_closed(reply: PreparedDistSpawnReply) -> Self {
        Self {
            kind: PreparedDistSpawnReplyFailureKind::ConnectionClosed,
            reply,
        }
    }

    /// Consume the failure into its reason and unchanged reply.
    pub fn into_parts(self) -> (PreparedDistSpawnReplyFailureKind, PreparedDistSpawnReply) {
        (self.kind, self.reply)
    }
}

impl PreparedDistSpawnRequestFailure {
    /// Return an exact source when an adapter has no live connection.
    pub fn connection_closed(request: PreparedDistSpawnRequest) -> Self {
        Self {
            kind: PreparedDistSpawnRequestFailureKind::ConnectionClosed,
            request,
        }
    }

    /// Consume the failure into its reason and unchanged request.
    pub fn into_parts(
        self,
    ) -> (
        PreparedDistSpawnRequestFailureKind,
        PreparedDistSpawnRequest,
    ) {
        (self.kind, self.request)
    }
}

impl PreparedDistSend {
    /// Construct a prepared-send source without encoding or copying either term.
    pub fn new(
        from: Pid,
        target: PreparedDistSendTarget,
        trace_token: Option<PreencodedEtfTerm>,
        message: PreencodedEtfTerm,
    ) -> Self {
        Self {
            from,
            target,
            trace_token,
            message,
        }
    }
}

/// Why a [`PreparedDistSend`] could not be framed.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedDistSendFailureKind {
    /// The runtime adapter no longer owns a live negotiated connection.
    ConnectionClosed,
    /// The target requires a distribution capability the peer did not negotiate.
    FeatureNotNegotiated(DFlag),
    /// The complete distribution frame body exceeds the `u32` wire width.
    FrameTooLarge,
    /// The bounded control-prefix allocation could not be admitted.
    Allocation,
}

/// A failed frame preparation with the exact send source returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedDistSendFailure {
    kind: PreparedDistSendFailureKind,
    send: PreparedDistSend,
}

/// Why a runtime adapter refused a complete prepared frame.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreparedFrameAdmissionFailureKind {
    /// The connection is already closed.
    Closed,
    /// The frame was prepared by a different negotiated connection.
    ForeignConnection,
    /// Older queued output must drain before this FIFO head can be admitted.
    QueueBusy {
        /// Bytes already queued ahead of the frame.
        pending_bytes: usize,
    },
}

/// A refused adapter admission with the exact prepared frame returned.
#[doc(hidden)]
#[derive(Debug)]
pub struct PreparedFrameAdmissionFailure {
    kind: PreparedFrameAdmissionFailureKind,
    frame: PreparedDistFrame,
}

/// A prepared frame that failed admission or its final caller publication.
#[doc(hidden)]
#[derive(Debug)]
pub enum PreparedFrameCommitFailure<PublicationError> {
    /// Adapter admission rejected the exact frame.
    Admission(PreparedFrameAdmissionFailure),
    /// Caller publication rejected after admission preflight and before install.
    Publication {
        /// Caller-selected publication rejection.
        error: PublicationError,
        /// Exact frame that was never installed.
        frame: PreparedDistFrame,
    },
}

impl PreparedFrameAdmissionFailure {
    /// Construct a source-preserving admission failure.
    pub fn new(kind: PreparedFrameAdmissionFailureKind, frame: PreparedDistFrame) -> Self {
        Self { kind, frame }
    }

    /// Consume the failure into its reason and unchanged frame.
    pub fn into_parts(self) -> (PreparedFrameAdmissionFailureKind, PreparedDistFrame) {
        (self.kind, self.frame)
    }
}

impl PreparedDistSendFailure {
    /// Return an exact source when an adapter has no live connection.
    pub fn connection_closed(send: PreparedDistSend) -> Self {
        Self {
            kind: PreparedDistSendFailureKind::ConnectionClosed,
            send,
        }
    }

    /// Consume the failure into its reason and unchanged source.
    pub fn into_parts(self) -> (PreparedDistSendFailureKind, PreparedDistSend) {
        (self.kind, self.send)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparedFramePhase {
    Prefix,
    ControlTail,
    TraceToken,
    PayloadVersion,
    Payload,
    Done,
}

/// Unforgeable ownership qualification shared only by one negotiated
/// connection and the frames it prepares.
#[derive(Debug)]
pub(crate) struct PreparedFrameOwner;

struct PreparedTraceControl {
    offset: usize,
    plain_opcode: u8,
    altact: bool,
}

/// A complete length-prefixed distribution frame held as retained segments.
///
/// The control prefix is small and owned by this value. The preencoded token
/// and message chunks remain separate and are never flattened. Runtime adapters
/// advance only the current front segment, which gives a durable FIFO head and
/// a natural bounded-write checkpoint.
#[doc(hidden)]
pub struct PreparedDistFrame {
    owner: Arc<PreparedFrameOwner>,
    prefix: Vec<u8>,
    control_tail: Option<PreencodedEtfTerm>,
    trace_token: Option<PreencodedEtfTerm>,
    trace_control: Option<PreparedTraceControl>,
    payload_version: bool,
    message: Option<PreencodedEtfTerm>,
    phase: PreparedFramePhase,
    chunk_index: usize,
    chunk_offset: usize,
    remaining: usize,
}

impl fmt::Debug for PreparedDistFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedDistFrame")
            .field("phase", &self.phase)
            .field("remaining", &self.remaining)
            .field("control_tail", &self.control_tail.is_some())
            .field("trace_token", &self.trace_token.is_some())
            .field(
                "message_chunks",
                &self
                    .message
                    .as_ref()
                    .map_or(0, PreencodedEtfTerm::segment_count),
            )
            .finish()
    }
}

impl PreparedDistFrame {
    pub(crate) fn belongs_to(&self, owner: &Arc<PreparedFrameOwner>) -> bool {
        Arc::ptr_eq(&self.owner, owner)
    }

    /// Remove an obsolete sequence token before any frame bytes are written.
    ///
    /// The original encoded control tail and payload remain in this frame.
    /// No encoding or caller publication hook is repeated. The returned token
    /// retains its original encoded byte owners for caller-controlled retirement.
    /// Returns `None` without mutation when the frame has no token or writing
    /// has already consumed any prefix byte.
    ///
    /// # Panics
    ///
    /// Panics if the private frame factory's control shape or validated frame
    /// width is inconsistent. Callers cannot construct either invariant.
    pub fn take_trace_token_before_write(&mut self) -> Option<PreencodedEtfTerm> {
        if self.phase != PreparedFramePhase::Prefix
            || self.chunk_offset != 0
            || self.chunk_index != 0
        {
            return None;
        }
        let token = self.trace_token.take()?;
        let control = self
            .trace_control
            .take()
            .expect("a traced frame retains its factory control shape");
        self.prefix[control.offset + 1] -= 1;
        self.prefix[control.offset + 3] = control.plain_opcode;
        if control.altact {
            self.prefix[control.offset + 5] &= !0x02;
        }
        self.remaining -= token.len();
        let body_len = u32::try_from(self.remaining - 4)
            .expect("removing a term preserves the validated frame width");
        self.prefix[..4].copy_from_slice(&body_len.to_be_bytes());
        Some(token)
    }

    /// Total bytes that have not yet been written.
    pub fn remaining_len(&self) -> usize {
        self.remaining
    }

    /// Whether the complete frame has been written.
    pub fn is_empty(&self) -> bool {
        self.remaining == 0
    }

    /// Borrow the current front segment.
    pub fn front_chunk(&self) -> &[u8] {
        match self.phase {
            PreparedFramePhase::Prefix => &self.prefix[self.chunk_offset..],
            PreparedFramePhase::ControlTail => &self
                .control_tail
                .as_ref()
                .expect("control-tail phase has term")
                .segment(self.chunk_index)[self.chunk_offset..],
            PreparedFramePhase::TraceToken => &self
                .trace_token
                .as_ref()
                .expect("trace-token phase has token")
                .segment(self.chunk_index)[self.chunk_offset..],
            PreparedFramePhase::PayloadVersion => &[ETF_VERSION],
            PreparedFramePhase::Payload => &self
                .message
                .as_ref()
                .expect("payload phase has message")
                .segment(self.chunk_index)[self.chunk_offset..],
            PreparedFramePhase::Done => &[],
        }
    }

    /// Advance within the current front segment after a successful write.
    ///
    /// # Panics
    ///
    /// Panics when `written` exceeds [`Self::front_chunk`]. Runtime adapters
    /// pass exactly the byte count returned by their write operation.
    pub fn advance_front(&mut self, written: usize) {
        assert!(written <= self.front_chunk().len());
        self.remaining -= written;
        self.chunk_offset += written;
        if self.chunk_offset != self.current_segment_len() {
            return;
        }
        self.chunk_offset = 0;
        match self.phase {
            PreparedFramePhase::Prefix => {
                self.phase = if self.control_tail.is_some() {
                    PreparedFramePhase::ControlTail
                } else if self.trace_token.is_some() {
                    PreparedFramePhase::TraceToken
                } else if self.payload_version {
                    PreparedFramePhase::PayloadVersion
                } else if self.message.is_some() {
                    PreparedFramePhase::Payload
                } else {
                    PreparedFramePhase::Done
                };
            }
            PreparedFramePhase::ControlTail => {
                self.chunk_index += 1;
                let tail_len = self
                    .control_tail
                    .as_ref()
                    .expect("control-tail phase has term")
                    .segment_count();
                if self.chunk_index == tail_len {
                    self.chunk_index = 0;
                    self.phase = if self.trace_token.is_some() {
                        PreparedFramePhase::TraceToken
                    } else if self.payload_version {
                        PreparedFramePhase::PayloadVersion
                    } else if self.message.is_some() {
                        PreparedFramePhase::Payload
                    } else {
                        PreparedFramePhase::Done
                    };
                }
            }
            PreparedFramePhase::TraceToken => {
                self.chunk_index += 1;
                let token_len = self
                    .trace_token
                    .as_ref()
                    .expect("trace-token phase has token")
                    .segment_count();
                if self.chunk_index == token_len {
                    self.chunk_index = 0;
                    self.phase = if self.payload_version {
                        PreparedFramePhase::PayloadVersion
                    } else if self.message.is_some() {
                        PreparedFramePhase::Payload
                    } else {
                        PreparedFramePhase::Done
                    };
                }
            }
            PreparedFramePhase::PayloadVersion => {
                self.phase = if self.message.is_some() {
                    PreparedFramePhase::Payload
                } else {
                    PreparedFramePhase::Done
                };
            }
            PreparedFramePhase::Payload => {
                self.chunk_index += 1;
                if self.chunk_index
                    == self
                        .message
                        .as_ref()
                        .expect("payload phase has message")
                        .segment_count()
                {
                    self.chunk_index = 0;
                    self.phase = PreparedFramePhase::Done;
                }
            }
            PreparedFramePhase::Done => {}
        }
        debug_assert_eq!(self.remaining == 0, self.phase == PreparedFramePhase::Done);
    }

    fn current_segment_len(&self) -> usize {
        match self.phase {
            PreparedFramePhase::Prefix => self.prefix.len(),
            PreparedFramePhase::ControlTail => self
                .control_tail
                .as_ref()
                .expect("control-tail phase has term")
                .segment(self.chunk_index)
                .len(),
            PreparedFramePhase::TraceToken => self
                .trace_token
                .as_ref()
                .expect("trace-token phase has token")
                .segment(self.chunk_index)
                .len(),
            PreparedFramePhase::PayloadVersion => 1,
            PreparedFramePhase::Payload => self
                .message
                .as_ref()
                .expect("payload phase has message")
                .segment(self.chunk_index)
                .len(),
            PreparedFramePhase::Done => 0,
        }
    }

    /// Iterate over the remaining wire segments without flattening them.
    pub fn chunks(&self) -> PreparedDistFrameChunks<'_> {
        PreparedDistFrameChunks {
            frame: self,
            phase: self.phase,
            chunk_index: self.chunk_index,
            chunk_offset: self.chunk_offset,
        }
    }
}

/// Borrowed iteration over a prepared frame's remaining segments.
#[doc(hidden)]
pub struct PreparedDistFrameChunks<'a> {
    frame: &'a PreparedDistFrame,
    phase: PreparedFramePhase,
    chunk_index: usize,
    chunk_offset: usize,
}

impl<'a> Iterator for PreparedDistFrameChunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        match self.phase {
            PreparedFramePhase::Prefix => {
                let offset = std::mem::take(&mut self.chunk_offset);
                self.phase = if self.frame.control_tail.is_some() {
                    PreparedFramePhase::ControlTail
                } else if self.frame.trace_token.is_some() {
                    PreparedFramePhase::TraceToken
                } else if self.frame.payload_version {
                    PreparedFramePhase::PayloadVersion
                } else if self.frame.message.is_some() {
                    PreparedFramePhase::Payload
                } else {
                    PreparedFramePhase::Done
                };
                Some(&self.frame.prefix[offset..])
            }
            PreparedFramePhase::ControlTail => {
                let tail = self
                    .frame
                    .control_tail
                    .as_ref()
                    .expect("control-tail iterator phase has term");
                let chunk = &tail.segment(self.chunk_index)[self.chunk_offset..];
                self.chunk_index += 1;
                self.chunk_offset = 0;
                if self.chunk_index == tail.segment_count() {
                    self.chunk_index = 0;
                    self.phase = if self.frame.trace_token.is_some() {
                        PreparedFramePhase::TraceToken
                    } else if self.frame.payload_version {
                        PreparedFramePhase::PayloadVersion
                    } else if self.frame.message.is_some() {
                        PreparedFramePhase::Payload
                    } else {
                        PreparedFramePhase::Done
                    };
                }
                Some(chunk)
            }
            PreparedFramePhase::TraceToken => {
                let token = self
                    .frame
                    .trace_token
                    .as_ref()
                    .expect("trace-token iterator phase has token");
                let chunk = &token.segment(self.chunk_index)[self.chunk_offset..];
                self.chunk_index += 1;
                self.chunk_offset = 0;
                if self.chunk_index == token.segment_count() {
                    self.chunk_index = 0;
                    self.phase = if self.frame.payload_version {
                        PreparedFramePhase::PayloadVersion
                    } else if self.frame.message.is_some() {
                        PreparedFramePhase::Payload
                    } else {
                        PreparedFramePhase::Done
                    };
                }
                Some(chunk)
            }
            PreparedFramePhase::PayloadVersion => {
                self.chunk_offset = 0;
                self.phase = if self.frame.message.is_some() {
                    PreparedFramePhase::Payload
                } else {
                    PreparedFramePhase::Done
                };
                Some(&[ETF_VERSION])
            }
            PreparedFramePhase::Payload => {
                let message = self
                    .frame
                    .message
                    .as_ref()
                    .expect("payload iterator phase has message");
                let chunk = &message.segment(self.chunk_index)[self.chunk_offset..];
                self.chunk_index += 1;
                self.chunk_offset = 0;
                if self.chunk_index == message.segment_count() {
                    self.phase = PreparedFramePhase::Done;
                }
                Some(chunk)
            }
            PreparedFramePhase::Done => None,
        }
    }
}

#[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
pub(crate) fn prepare_dist_send(
    flags: DFlags,
    owner: Arc<PreparedFrameOwner>,
    send: PreparedDistSend,
) -> Result<PreparedDistFrame, PreparedDistSendFailure> {
    if matches!(send.target, PreparedDistSendTarget::Alias { .. })
        && !flags.contains(DFlag::AltactSig)
        && !flags.contains(DFlag::Alias)
    {
        return Err(PreparedDistSendFailure {
            kind: PreparedDistSendFailureKind::FeatureNotNegotiated(DFlag::Alias),
            send,
        });
    }

    let has_dist_header =
        flags.contains(DFlag::DistHdrAtomCache) || flags.contains(DFlag::Fragments);
    let control_len = control_prefix_len(flags, &send);
    let dist_prefix_len: usize = if has_dist_header { 3 } else { 2 };
    let payload_version_len = usize::from(!has_dist_header);
    let token_len = send.trace_token.as_ref().map_or(0, PreencodedEtfTerm::len);
    let Some((body_len, remaining)) = dist_prefix_len
        .checked_add(control_len)
        .and_then(|len| len.checked_add(token_len))
        .and_then(|len| len.checked_add(payload_version_len))
        .and_then(|len| len.checked_add(send.message.len()))
        .and_then(|len| Some((u32::try_from(len).ok()?, len.checked_add(4)?)))
    else {
        return Err(PreparedDistSendFailure {
            kind: PreparedDistSendFailureKind::FrameTooLarge,
            send,
        });
    };

    let prefix_len = 4 + dist_prefix_len + control_len;
    let mut prefix = Vec::new();
    if prefix.try_reserve_exact(prefix_len).is_err() {
        return Err(PreparedDistSendFailure {
            kind: PreparedDistSendFailureKind::Allocation,
            send,
        });
    }
    prefix.extend_from_slice(&body_len.to_be_bytes());
    if has_dist_header {
        prefix.extend_from_slice(&[ETF_VERSION, TAG_DIST_HEADER, 0]);
    } else {
        prefix.extend_from_slice(&[TAG_PASSTHROUGH, ETF_VERSION]);
    }
    let control = write_control_prefix(flags, &send, &mut prefix);
    debug_assert_eq!(prefix.len(), prefix_len);

    Ok(PreparedDistFrame {
        owner,
        prefix,
        control_tail: None,
        trace_control: send.trace_token.as_ref().map(|_| control),
        trace_token: send.trace_token,
        payload_version: !has_dist_header,
        message: Some(send.message),
        phase: PreparedFramePhase::Prefix,
        chunk_index: 0,
        chunk_offset: 0,
        remaining,
    })
}

#[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
pub(crate) fn prepare_dist_spawn_request(
    flags: DFlags,
    owner: Arc<PreparedFrameOwner>,
    request: PreparedDistSpawnRequest,
) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure> {
    if !flags.contains(DFlag::Spawn) {
        return Err(PreparedDistSpawnRequestFailure {
            kind: PreparedDistSpawnRequestFailureKind::FeatureNotNegotiated(DFlag::Spawn),
            request,
        });
    }

    let has_dist_header =
        flags.contains(DFlag::DistHdrAtomCache) || flags.contains(DFlag::Fragments);
    let control_len = spawn_control_prefix_len(&request);
    let dist_prefix_len: usize = if has_dist_header { 3 } else { 2 };
    let payload_version_len = usize::from(!has_dist_header);
    let Some((body_len, remaining)) = dist_prefix_len
        .checked_add(control_len)
        .and_then(|len| len.checked_add(request.options.len()))
        .and_then(|len| {
            len.checked_add(
                request
                    .trace_token
                    .as_ref()
                    .map_or(0, PreencodedEtfTerm::len),
            )
        })
        .and_then(|len| len.checked_add(payload_version_len))
        .and_then(|len| len.checked_add(request.arguments.len()))
        .and_then(|len| Some((u32::try_from(len).ok()?, len.checked_add(4)?)))
    else {
        return Err(PreparedDistSpawnRequestFailure {
            kind: PreparedDistSpawnRequestFailureKind::FrameTooLarge,
            request,
        });
    };

    let prefix_len = 4 + dist_prefix_len + control_len;
    let mut prefix = Vec::new();
    if prefix.try_reserve_exact(prefix_len).is_err() {
        return Err(PreparedDistSpawnRequestFailure {
            kind: PreparedDistSpawnRequestFailureKind::Allocation,
            request,
        });
    }
    prefix.extend_from_slice(&body_len.to_be_bytes());
    if has_dist_header {
        prefix.extend_from_slice(&[ETF_VERSION, TAG_DIST_HEADER, 0]);
    } else {
        prefix.extend_from_slice(&[TAG_PASSTHROUGH, ETF_VERSION]);
    }
    write_spawn_control_prefix(&request, &mut prefix);
    debug_assert_eq!(prefix.len(), prefix_len);

    Ok(PreparedDistFrame {
        owner,
        prefix,
        control_tail: Some(request.options),
        trace_control: request.trace_token.as_ref().map(|_| PreparedTraceControl {
            offset: 4 + dist_prefix_len,
            plain_opcode: 29,
            altact: false,
        }),
        trace_token: request.trace_token,
        payload_version: !has_dist_header,
        message: Some(request.arguments),
        phase: PreparedFramePhase::Prefix,
        chunk_index: 0,
        chunk_offset: 0,
        remaining,
    })
}

#[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
pub(crate) fn prepare_dist_spawn_reply(
    flags: DFlags,
    owner: Arc<PreparedFrameOwner>,
    reply: PreparedDistSpawnReply,
) -> Result<PreparedDistFrame, PreparedDistSpawnReplyFailure> {
    if !flags.contains(DFlag::Spawn) {
        return Err(PreparedDistSpawnReplyFailure {
            kind: PreparedDistSpawnReplyFailureKind::FeatureNotNegotiated(DFlag::Spawn),
            reply,
        });
    }

    let has_dist_header =
        flags.contains(DFlag::DistHdrAtomCache) || flags.contains(DFlag::Fragments);
    let dist_prefix_len: usize = if has_dist_header { 3 } else { 2 };
    let control_len = spawn_reply_control_len(&reply);
    let Some((body_len, remaining)) = dist_prefix_len
        .checked_add(control_len)
        .and_then(|len| {
            len.checked_add(reply.trace_token.as_ref().map_or(0, PreencodedEtfTerm::len))
        })
        .and_then(|len| Some((u32::try_from(len).ok()?, len.checked_add(4)?)))
    else {
        return Err(PreparedDistSpawnReplyFailure {
            kind: PreparedDistSpawnReplyFailureKind::FrameTooLarge,
            reply,
        });
    };
    let prefix_len = 4 + dist_prefix_len + control_len;
    let mut prefix = Vec::new();
    if prefix.try_reserve_exact(prefix_len).is_err() {
        return Err(PreparedDistSpawnReplyFailure {
            kind: PreparedDistSpawnReplyFailureKind::Allocation,
            reply,
        });
    }
    prefix.extend_from_slice(&body_len.to_be_bytes());
    if has_dist_header {
        prefix.extend_from_slice(&[ETF_VERSION, TAG_DIST_HEADER, 0]);
    } else {
        prefix.extend_from_slice(&[TAG_PASSTHROUGH, ETF_VERSION]);
    }
    write_spawn_reply_control(&reply, &mut prefix);
    debug_assert_eq!(prefix.len(), prefix_len);

    Ok(PreparedDistFrame {
        owner,
        prefix,
        control_tail: None,
        trace_control: reply.trace_token.as_ref().map(|_| PreparedTraceControl {
            offset: 4 + dist_prefix_len,
            plain_opcode: 31,
            altact: false,
        }),
        trace_token: reply.trace_token,
        payload_version: false,
        message: None,
        phase: PreparedFramePhase::Prefix,
        chunk_index: 0,
        chunk_offset: 0,
        remaining,
    })
}

fn spawn_reply_control_len(reply: &PreparedDistSpawnReply) -> usize {
    2 + 2
        + ref_encoded_len(&reply.request_id)
        + pid_encoded_len(&reply.to)
        + u64_encoded_len(reply.flags.to_raw())
        + match &reply.result {
            SpawnResult::Spawned(pid) => pid_encoded_len(pid),
            SpawnResult::Error(atom) => atom_encoded_len(atom),
        }
}

fn write_spawn_reply_control(reply: &PreparedDistSpawnReply, out: &mut Vec<u8>) {
    let traced = reply.trace_token.is_some();
    out.extend_from_slice(&[
        TAG_SMALL_TUPLE_EXT,
        if traced { 6 } else { 5 },
        TAG_SMALL_INTEGER_EXT,
        if traced { 32 } else { 31 },
    ]);
    write_ref(&reply.request_id, out);
    write_pid(&reply.to, out);
    write_u64(reply.flags.to_raw(), out);
    match &reply.result {
        SpawnResult::Spawned(pid) => write_pid(pid, out),
        SpawnResult::Error(atom) => write_atom(atom, out),
    }
}

fn spawn_control_prefix_len(request: &PreparedDistSpawnRequest) -> usize {
    spawn_control_prefix_len_parts(
        &request.request_id,
        &request.from,
        &request.group_leader,
        &request.module,
        &request.function,
        request.arity,
    )
}

fn spawn_control_prefix_len_parts(
    request_id: &Ref,
    from: &Pid,
    group_leader: &Pid,
    module: &Atom,
    function: &Atom,
    arity: u32,
) -> usize {
    2 + 2
        + ref_encoded_len(request_id)
        + pid_encoded_len(from)
        + pid_encoded_len(group_leader)
        + 2
        + atom_encoded_len(module)
        + atom_encoded_len(function)
        + u32_encoded_len(arity)
}

fn write_spawn_control_prefix(request: &PreparedDistSpawnRequest, out: &mut Vec<u8>) {
    let traced = request.trace_token.is_some();
    out.extend_from_slice(&[
        TAG_SMALL_TUPLE_EXT,
        if traced { 7 } else { 6 },
        TAG_SMALL_INTEGER_EXT,
        if traced { 30 } else { 29 },
    ]);
    write_ref(&request.request_id, out);
    write_pid(&request.from, out);
    write_pid(&request.group_leader, out);
    out.extend_from_slice(&[TAG_SMALL_TUPLE_EXT, 3]);
    write_atom(&request.module, out);
    write_atom(&request.function, out);
    write_u32(request.arity, out);
}

fn control_prefix_len(flags: DFlags, send: &PreparedDistSend) -> usize {
    control_prefix_len_parts(flags, &send.from, &send.target, send.trace_token.is_some())
}

fn control_prefix_len_parts(
    flags: DFlags,
    from: &Pid,
    target: &PreparedDistSendTarget,
    traced: bool,
) -> usize {
    let tuple_and_op = 2 + 2;
    let _ = traced;
    match target {
        PreparedDistSendTarget::Pid {
            pid: to,
            priority: true,
        } if flags.contains(DFlag::AltactSig) => {
            tuple_and_op + 2 + pid_encoded_len(from) + pid_encoded_len(to)
        }
        PreparedDistSendTarget::RegName {
            name,
            priority: true,
        } if flags.contains(DFlag::AltactSig) => {
            tuple_and_op + 2 + pid_encoded_len(from) + atom_encoded_len(name)
        }
        PreparedDistSendTarget::Pid {
            pid: to,
            priority: _,
        } if flags.contains(DFlag::SendSender) => {
            tuple_and_op + pid_encoded_len(from) + pid_encoded_len(to)
        }
        PreparedDistSendTarget::Pid {
            pid: to,
            priority: _,
        } => tuple_and_op + 2 + pid_encoded_len(to),
        PreparedDistSendTarget::RegName { name, priority: _ } => {
            tuple_and_op + pid_encoded_len(from) + 2 + atom_encoded_len(name)
        }
        PreparedDistSendTarget::Alias { alias, .. } if flags.contains(DFlag::AltactSig) => {
            tuple_and_op + 2 + pid_encoded_len(from) + ref_encoded_len(alias)
        }
        PreparedDistSendTarget::Alias { alias, .. } => {
            tuple_and_op + pid_encoded_len(from) + ref_encoded_len(alias)
        }
    }
}

fn write_control_prefix(
    flags: DFlags,
    send: &PreparedDistSend,
    out: &mut Vec<u8>,
) -> PreparedTraceControl {
    let offset = out.len();
    let traced = send.trace_token.is_some();
    let uses_altact = flags.contains(DFlag::AltactSig)
        && match &send.target {
            PreparedDistSendTarget::Pid { priority, .. }
            | PreparedDistSendTarget::RegName { priority, .. } => *priority,
            PreparedDistSendTarget::Alias { .. } => true,
        };
    let arity = match (&send.target, uses_altact, traced) {
        (PreparedDistSendTarget::RegName { .. }, false, true) => 5,
        (PreparedDistSendTarget::RegName { .. }, false, false) => 4,
        (_, true, true) => 5,
        (_, true, false) | (_, false, true) => 4,
        (_, false, false) => 3,
    };
    out.extend_from_slice(&[TAG_SMALL_TUPLE_EXT, arity, TAG_SMALL_INTEGER_EXT]);
    let plain_opcode = match &send.target {
        PreparedDistSendTarget::Pid {
            pid: to,
            priority: true,
        } if flags.contains(DFlag::AltactSig) => {
            out.push(37);
            let signal_flags = 0x01 | if traced { 0x02 } else { 0 };
            out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, signal_flags]);
            write_pid(&send.from, out);
            write_pid(to, out);
            37
        }
        PreparedDistSendTarget::RegName {
            name,
            priority: true,
        } if flags.contains(DFlag::AltactSig) => {
            out.push(37);
            let signal_flags = 0x01 | 0x08 | if traced { 0x02 } else { 0 };
            out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, signal_flags]);
            write_pid(&send.from, out);
            write_atom(name, out);
            37
        }
        PreparedDistSendTarget::Pid {
            pid: to,
            priority: _,
        } if flags.contains(DFlag::SendSender) => {
            out.push(if traced { 23 } else { 22 });
            write_pid(&send.from, out);
            write_pid(to, out);
            22
        }
        PreparedDistSendTarget::Pid {
            pid: to,
            priority: _,
        } => {
            out.push(if traced { 12 } else { 2 });
            out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, 0]);
            write_pid(to, out);
            2
        }
        PreparedDistSendTarget::RegName { name, priority: _ } => {
            out.push(if traced { 16 } else { 6 });
            write_pid(&send.from, out);
            out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, 0]);
            write_atom(name, out);
            6
        }
        PreparedDistSendTarget::Alias { alias, priority } if flags.contains(DFlag::AltactSig) => {
            out.push(37);
            let mut signal_flags = 0x04;
            if *priority {
                signal_flags |= 0x01;
            }
            if traced {
                signal_flags |= 0x02;
            }
            out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, signal_flags]);
            write_pid(&send.from, out);
            write_ref(alias, out);
            37
        }
        PreparedDistSendTarget::Alias { alias, .. } => {
            out.push(if traced { 34 } else { 33 });
            write_pid(&send.from, out);
            write_ref(alias, out);
            33
        }
    };
    PreparedTraceControl {
        offset,
        plain_opcode,
        altact: uses_altact,
    }
}

fn atom_encoded_len(atom: &Atom) -> usize {
    if atom.as_bytes().len() <= u8::MAX as usize {
        2 + atom.as_bytes().len()
    } else {
        3 + atom.as_bytes().len()
    }
}

fn write_atom(atom: &Atom, out: &mut Vec<u8>) {
    let bytes = atom.as_bytes();
    if let Ok(len) = u8::try_from(bytes.len()) {
        out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, len]);
    } else {
        let len = u16::try_from(bytes.len()).expect("validated atom byte length fits ETF u16");
        out.push(TAG_ATOM_UTF8_EXT);
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(bytes);
}

fn pid_encoded_len(pid: &Pid) -> usize {
    1 + atom_encoded_len(pid.node()) + 12
}

fn write_pid(pid: &Pid, out: &mut Vec<u8>) {
    out.push(TAG_NEW_PID_EXT);
    write_atom(pid.node(), out);
    out.extend_from_slice(&pid.id().to_be_bytes());
    out.extend_from_slice(&pid.serial().to_be_bytes());
    out.extend_from_slice(&pid.creation().to_be_bytes());
}

fn ref_encoded_len(reference: &Ref) -> usize {
    1 + 2 + atom_encoded_len(reference.node()) + 4 + 4 * reference.ids().len()
}

fn write_ref(reference: &Ref, out: &mut Vec<u8>) {
    out.push(TAG_NEWER_REFERENCE_EXT);
    let len = u16::try_from(reference.ids().len()).expect("reference id count fits ETF u16");
    out.extend_from_slice(&len.to_be_bytes());
    write_atom(reference.node(), out);
    out.extend_from_slice(&reference.creation().to_be_bytes());
    for id in reference.ids() {
        out.extend_from_slice(&id.to_be_bytes());
    }
}

fn u32_encoded_len(value: u32) -> usize {
    if value <= u8::MAX as u32 {
        2
    } else if i32::try_from(value).is_ok() {
        5
    } else {
        7
    }
}

fn u64_encoded_len(value: u64) -> usize {
    if value <= u8::MAX as u64 {
        2
    } else if i32::try_from(value).is_ok() {
        5
    } else {
        let digits = ((u64::BITS - value.leading_zeros()) as usize).div_ceil(8);
        3 + digits
    }
}

fn write_u32(value: u32, out: &mut Vec<u8>) {
    if let Ok(value) = u8::try_from(value) {
        out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, value]);
    } else if let Ok(value) = i32::try_from(value) {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&value.to_be_bytes());
    } else {
        out.extend_from_slice(&[TAG_SMALL_BIG_EXT, 4, 0]);
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn write_u64(value: u64, out: &mut Vec<u8>) {
    if let Ok(value) = u8::try_from(value) {
        out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, value]);
    } else if let Ok(value) = i32::try_from(value) {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&value.to_be_bytes());
    } else {
        let bytes = value.to_le_bytes();
        let digits = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(1, |index| index + 1);
        out.extend_from_slice(&[TAG_SMALL_BIG_EXT, digits as u8, 0]);
        out.extend_from_slice(&bytes[..digits]);
    }
}

#[cfg(test)]
mod retained_segment_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Source {
        bytes: Box<[u8]>,
        drops: Arc<AtomicUsize>,
    }
    impl AsRef<[u8]> for Source {
        fn as_ref(&self) -> &[u8] {
            &self.bytes
        }
    }
    impl Drop for Source {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn retained_segment_preserves_window_and_rejected_term_returns_source() {
        let drops = Arc::new(AtomicUsize::new(0));
        let source = Source {
            bytes: vec![1, 2, 3].into_boxed_slice(),
            drops: drops.clone(),
        };
        let original = source.bytes.as_ptr();
        let segment = EncodedEtfChunk::try_from_owner(source)
            .unwrap_or_else(|_| panic!("source seat admission"));
        let term = PreencodedEtfTerm::try_from_segments(vec![segment]).unwrap();
        assert_eq!(term.segment(0), &[1, 2, 3]);
        assert_eq!(term.segment(0).as_ptr(), original);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(term);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let source = Source {
            bytes: Box::default(),
            drops: drops.clone(),
        };
        let segment = EncodedEtfChunk::try_from_owner(source)
            .unwrap_or_else(|_| panic!("empty source seat admission"));
        let (kind, segments) = PreencodedEtfTerm::try_from_segments(vec![segment])
            .unwrap_err()
            .into_parts();
        assert_eq!(kind, PreencodedEtfTermRejectionKind::Empty);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        drop(segments);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn chunks_after_partial_prefix_advance_matches_front_chunks() {
        let node = Atom::from_static("a@127.0.0.1");
        let pid = Pid::new(node.clone(), 1, 0, 1);
        let owner = Arc::new(PreparedFrameOwner);

        // Exercise Prefix -> PayloadVersion -> Payload (without DistHdrAtomCache/Fragments)
        let msg =
            PreencodedEtfTerm::try_from_chunks(vec![vec![97, 42].into_boxed_slice()]).unwrap();
        let send = PreparedDistSend::new(
            pid.clone(),
            PreparedDistSendTarget::Pid {
                pid: pid.clone(),
                priority: false,
            },
            None,
            msg,
        );
        let mut frame = prepare_dist_send(DFlags::from_bits(0), Arc::clone(&owner), send).unwrap();
        let full: Vec<u8> = frame.chunks().flat_map(|c| c.iter().copied()).collect();
        frame.advance_front(5);
        let via_chunks: Vec<u8> = frame.chunks().flat_map(|c| c.iter().copied()).collect();
        assert_eq!(via_chunks, full[5..]);

        // Exercise Prefix -> ControlTail -> TraceToken -> Payload
        let req = PreparedDistSpawnRequest::new(
            Ref::new(node, 1, &[1, 2, 3]).unwrap(),
            pid.clone(),
            pid,
            Atom::from_static("erlang"),
            Atom::from_static("self"),
            0,
            PreencodedEtfTerm::try_from_chunks(vec![vec![106].into_boxed_slice()]).unwrap(),
            PreencodedEtfTerm::try_from_chunks(vec![vec![106].into_boxed_slice()]).unwrap(),
        )
        .with_trace_token(
            PreencodedEtfTerm::try_from_chunks(vec![vec![97, 7].into_boxed_slice()]).unwrap(),
        );
        let mut spawn_frame = prepare_dist_spawn_request(DFlags::default(), owner, req).unwrap();
        let full_spawn: Vec<u8> = spawn_frame
            .chunks()
            .flat_map(|c| c.iter().copied())
            .collect();
        spawn_frame.advance_front(6);
        let spawn_via_chunks: Vec<u8> = spawn_frame
            .chunks()
            .flat_map(|c| c.iter().copied())
            .collect();
        assert_eq!(spawn_via_chunks, full_spawn[6..]);
    }
}
