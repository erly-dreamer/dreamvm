//! Prepared distribution sends over already encoded ETF term bodies.
//!
//! This module supplies a narrow seam for runtimes that already own a
//! bounded, validated ETF encoder. The distribution layer still chooses and
//! constructs the control tuple, validates negotiated capabilities, and owns
//! framing. The caller supplies only the message and optional sequence-trace
//! token term bodies, split into retained chunks.

use core::fmt;
use std::sync::Arc;

use erly_symbols::{Atom, Pid, Ref};

use crate::{DFlag, DFlags};

const ETF_VERSION: u8 = 131;
const TAG_DIST_HEADER: u8 = b'D';
const TAG_PASSTHROUGH: u8 = b'p';
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_SMALL_TUPLE_EXT: u8 = 104;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;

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
    chunks: Vec<Box<[u8]>>,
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
            chunks,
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
            chunks,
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
            return &self.chunks[index];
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

/// The destination of a prepared distribution send.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub enum PreparedDistSendTarget {
    /// A remote process identifier.
    Pid(Pid),
    /// A remote process alias.
    Alias {
        /// Remote process alias.
        alias: Ref,
        /// EEP-76 priority-send request.
        priority: bool,
    },
}

/// Compute the exact combined ETF token-plus-payload budget for one prepared
/// send under a negotiated connection and adapter frame limit.
#[doc(hidden)]
pub fn prepared_dist_send_term_budget(
    flags: DFlags,
    from: &Pid,
    target: &PreparedDistSendTarget,
    traced: bool,
    max_frame_bytes: usize,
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
    let fixed = 4usize
        .checked_add(dist_prefix_len)
        .and_then(|len| len.checked_add(control_len))
        .and_then(|len| len.checked_add(payload_version_len))
        .ok_or(PreparedDistSendFailureKind::FrameTooLarge)?;
    let adapter_budget = max_frame_bytes
        .checked_sub(fixed)
        .ok_or(PreparedDistSendFailureKind::FrameTooLarge)?;
    let body_budget = (u32::MAX as usize)
        .checked_sub(dist_prefix_len + control_len + payload_version_len)
        .ok_or(PreparedDistSendFailureKind::FrameTooLarge)?;
    Ok(adapter_budget.min(body_budget))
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
    /// The frame itself exceeds the adapter's configured output bound.
    FrameExceedsLimit {
        /// Complete length-prefixed frame size.
        frame_bytes: usize,
        /// Configured output-buffer limit.
        limit: usize,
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
    TraceToken,
    PayloadVersion,
    Payload,
    Done,
}

/// Unforgeable ownership qualification shared only by one negotiated
/// connection and the frames it prepares.
#[derive(Debug)]
pub(crate) struct PreparedFrameOwner;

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
    trace_token: Option<PreencodedEtfTerm>,
    payload_version: bool,
    message: PreencodedEtfTerm,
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
            .field("trace_token", &self.trace_token.is_some())
            .field("message_chunks", &self.message.segment_count())
            .finish()
    }
}

impl PreparedDistFrame {
    pub(crate) fn belongs_to(&self, owner: &Arc<PreparedFrameOwner>) -> bool {
        Arc::ptr_eq(&self.owner, owner)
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
            PreparedFramePhase::TraceToken => &self
                .trace_token
                .as_ref()
                .expect("trace-token phase has token")
                .segment(self.chunk_index)[self.chunk_offset..],
            PreparedFramePhase::PayloadVersion => &[ETF_VERSION],
            PreparedFramePhase::Payload => {
                &self.message.segment(self.chunk_index)[self.chunk_offset..]
            }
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
                self.phase = if self.trace_token.is_some() {
                    PreparedFramePhase::TraceToken
                } else if self.payload_version {
                    PreparedFramePhase::PayloadVersion
                } else {
                    PreparedFramePhase::Payload
                };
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
                    } else {
                        PreparedFramePhase::Payload
                    };
                }
            }
            PreparedFramePhase::PayloadVersion => {
                self.phase = PreparedFramePhase::Payload;
            }
            PreparedFramePhase::Payload => {
                self.chunk_index += 1;
                if self.chunk_index == self.message.segment_count() {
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
            PreparedFramePhase::TraceToken => self
                .trace_token
                .as_ref()
                .expect("trace-token phase has token")
                .segment(self.chunk_index)
                .len(),
            PreparedFramePhase::PayloadVersion => 1,
            PreparedFramePhase::Payload => self.message.segment(self.chunk_index).len(),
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
                self.phase = if self.frame.trace_token.is_some() {
                    PreparedFramePhase::TraceToken
                } else if self.frame.payload_version {
                    PreparedFramePhase::PayloadVersion
                } else {
                    PreparedFramePhase::Payload
                };
                Some(&self.frame.prefix[self.chunk_offset..])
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
                    } else {
                        PreparedFramePhase::Payload
                    };
                }
                Some(chunk)
            }
            PreparedFramePhase::PayloadVersion => {
                self.phase = PreparedFramePhase::Payload;
                Some(&[ETF_VERSION])
            }
            PreparedFramePhase::Payload => {
                let chunk = &self.frame.message.segment(self.chunk_index)[self.chunk_offset..];
                self.chunk_index += 1;
                self.chunk_offset = 0;
                if self.chunk_index == self.frame.message.segment_count() {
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
    let Some(body_len) = dist_prefix_len
        .checked_add(control_len)
        .and_then(|len| len.checked_add(token_len))
        .and_then(|len| len.checked_add(payload_version_len))
        .and_then(|len| len.checked_add(send.message.len()))
        .and_then(|len| u32::try_from(len).ok())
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
    write_control_prefix(flags, &send, &mut prefix);
    debug_assert_eq!(prefix.len(), prefix_len);

    let remaining = 4 + body_len as usize;
    Ok(PreparedDistFrame {
        owner,
        prefix,
        trace_token: send.trace_token,
        payload_version: !has_dist_header,
        message: send.message,
        phase: PreparedFramePhase::Prefix,
        chunk_index: 0,
        chunk_offset: 0,
        remaining,
    })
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
        PreparedDistSendTarget::Pid(to) if flags.contains(DFlag::SendSender) => {
            tuple_and_op + pid_encoded_len(from) + pid_encoded_len(to)
        }
        PreparedDistSendTarget::Pid(to) => tuple_and_op + 2 + pid_encoded_len(to),
        PreparedDistSendTarget::Alias { alias, .. } if flags.contains(DFlag::AltactSig) => {
            tuple_and_op + 2 + pid_encoded_len(from) + ref_encoded_len(alias)
        }
        PreparedDistSendTarget::Alias { alias, .. } => {
            tuple_and_op + pid_encoded_len(from) + ref_encoded_len(alias)
        }
    }
}

fn write_control_prefix(flags: DFlags, send: &PreparedDistSend, out: &mut Vec<u8>) {
    let traced = send.trace_token.is_some();
    let alias_uses_altact = matches!(send.target, PreparedDistSendTarget::Alias { .. })
        && flags.contains(DFlag::AltactSig);
    let arity = match (alias_uses_altact, traced) {
        (true, true) => 5,
        (true, false) | (false, true) => 4,
        (false, false) => 3,
    };
    out.extend_from_slice(&[TAG_SMALL_TUPLE_EXT, arity, TAG_SMALL_INTEGER_EXT]);
    match &send.target {
        PreparedDistSendTarget::Pid(to) if flags.contains(DFlag::SendSender) => {
            out.push(if traced { 23 } else { 22 });
            write_pid(&send.from, out);
            write_pid(to, out);
        }
        PreparedDistSendTarget::Pid(to) => {
            out.push(if traced { 12 } else { 2 });
            out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, 0]);
            write_pid(to, out);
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
        }
        PreparedDistSendTarget::Alias { alias, .. } => {
            out.push(if traced { 34 } else { 33 });
            write_pid(&send.from, out);
            write_ref(alias, out);
        }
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
