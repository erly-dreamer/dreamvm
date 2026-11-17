//! Erlang's external-term-format BIFs.
//!
//! `dreamvm-etf` owns encoding, decoding, safe atom checks, and resource
//! limits. This module parses BEAM option lists, applies compression, updates
//! the node atom table, validates safe external funs against loaded code, and
//! maps failures to Erlang exceptions.
//!
//! `term_to_binary/2` supports OTP's compression and minor-version options.
//! `external_size/1,2` measures the uncompressed form through the same semantic
//! writer, without retaining encoded bytes or publishing MagicRef recovery.
//! `binary_to_term/2` supports `safe` and `used`, plus DREAM's
//! `{max_term_depth, N}` and `{max_term_size, N}` limits. OTP's external-term
//! implementation is the behavioral authority.

use crate::extensions::dream_extensions_enabled;
use dreamvm_bif_traits::ExportLookup;

use dreamvm_bif_traits::{
    BifArgs, FragmentBigIntSign, FunKind, NativeCall, NifCallTermDocument, TermDocument,
    TermDocumentParts, TermFunHeader, TermNode, TermNodeId, TermNodeKind, TermRange,
};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingEtfDecodeOptions, YieldingEtfEncodeOptions, YieldingEtfMinorVersion, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

use dreamvm_term::VmIdentityDomain;

use num_traits::ToPrimitive;

use std::collections::VecDeque;

use std::sync::Arc;

// ---------------------------------------------------------------------------
// BIFs
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "../tests/support/resident.rs"]
mod test_resident;

mod cursor_decode;
pub use cursor_decode::{
    SelectedEtfCursorBuild, try_build_etf_in_young_cursor,
    try_build_etf_in_young_cursor_premeasured,
};
mod encode;
use encode::Frame as SelectedEtfEncodeFrame;

const SELECTED_ETF_WORK_PER_SLICE: u32 = 256;

#[derive(Clone, Copy)]
enum SelectedEtfPurpose {
    Encode,
    Decode,
}

struct SelectedEtfSeed {
    purpose: SelectedEtfPurpose,
    has_options: bool,
    iovec: bool,
    premeasured: Option<dreamvm_error::YieldingEtfPremeasure>,
}

impl YieldingBifSeed for SelectedEtfSeed {
    fn root_seed_count(&self) -> usize {
        usize::from(self.has_options) + 1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (source, options) = match (self.has_options, roots) {
            (false, [source]) => (*source, None),
            (true, [source, options]) => (*source, Some(*options)),
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        Ok(Box::new(SelectedEtfContinuation {
            purpose: self.purpose,
            iovec: self.iovec,
            source,
            options,
            option: None,
            option_key: None,
            option_value: None,
            encode: YieldingEtfEncodeOptions::default(),
            decode: YieldingEtfDecodeOptions::default(),
            premeasured: self.premeasured,
            iovec_sources: Vec::new(),
            iovec_output_roots: Vec::new(),
            iovec_segments: Vec::new(),
            encode_finish_retirement: None,
            runtime: SelectedEtfRuntime::New { budget: None },
            billed_units: 0,
            unit_remainder: 0,
            decode_budget: None,
            base_reduction_pending: matches!(self.purpose, SelectedEtfPurpose::Decode),
        }))
    }
}

#[derive(Default)]
struct SelectedEtfOutputCursor {
    chunk: usize,
    offset: usize,
    wire_position: usize,
}

fn copy_iovec_output_window(
    bytes: &dreamvm_etf::SelectedEtfEncodedBytes,
    cursor: &mut SelectedEtfOutputCursor,
    start: usize,
    len: usize,
    copied: &mut Vec<u8>,
) -> Result<usize, YieldingResumeFailure> {
    if start < cursor.wire_position {
        return Err(YieldingResumeFailure::BackendInvariant);
    }
    match bytes {
        dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) => {
            let end = start
                .checked_add(len)
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            copied.extend_from_slice(
                bytes
                    .get(start..end)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?,
            );
            cursor.wire_position = end;
            Ok(len)
        }
        dreamvm_etf::SelectedEtfEncodedBytes::Chunks(chunks) => {
            let mut copied_now = 0;
            let mut visited = 0;
            while copied_now < len && visited < SELECTED_ETF_WORK_PER_SLICE as usize {
                let chunk = chunks
                    .get(cursor.chunk)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let available = chunk
                    .len()
                    .checked_sub(cursor.offset)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let skip = start.saturating_sub(cursor.wire_position).min(available);
                cursor.offset += skip;
                cursor.wire_position += skip;
                if cursor.wire_position >= start {
                    let take = (available - skip).min(len - copied_now);
                    copied.extend_from_slice(&chunk.as_ref()[cursor.offset..cursor.offset + take]);
                    cursor.offset += take;
                    cursor.wire_position += take;
                    copied_now += take;
                }
                if cursor.offset == chunk.len() {
                    cursor.chunk += 1;
                    cursor.offset = 0;
                    visited += 1;
                }
            }
            Ok(copied_now)
        }
    }
}

// Each existing scatter output role starts as an inert source coordinate.
// Only completed traversal may replace it with a canonical result-build role.
struct SelectedEtfIovecSource {
    range: dreamvm_term::RetainedBinaryRange,
    origin: SelectedEtfIovecSourceOrigin,
}

enum SelectedEtfIovecSourceOrigin {
    Raw(dreamvm_term::RegionSetEtfEncodeValue),
    Existing(usize),
    Backing,
}

struct SelectedEtfContinuation {
    purpose: SelectedEtfPurpose,
    iovec: bool,
    source: YieldingRootId,
    options: Option<YieldingRootId>,
    option: Option<YieldingRootId>,
    option_key: Option<YieldingRootId>,
    option_value: Option<YieldingRootId>,
    encode: YieldingEtfEncodeOptions,
    decode: YieldingEtfDecodeOptions,
    premeasured: Option<dreamvm_error::YieldingEtfPremeasure>,
    iovec_sources: Vec<SelectedEtfIovecSource>,
    iovec_output_roots: Vec<YieldingRootId>,
    iovec_segments: Vec<dreamvm_etf::SelectedEtfIovecSegment>,
    // One completed original finalizer keeps only retirement-sensitive owners
    // until this same body reaches scheduler post-lease destruction.
    encode_finish_retirement: Option<dreamvm_etf::SelectedEtfEncodeFinishSession>,
    runtime: SelectedEtfRuntime,
    /// Work units the codec has walked and not yet converted to reductions.
    billed_units: usize,
    /// Units left over from the last whole reduction.
    unit_remainder: usize,
    base_reduction_pending: bool,
    decode_budget: Option<dreamvm_etf::SelectedEtfDecodeBudget>,
}

/// Unsettled work in one actual OTP encoding invocation. Host-only retention
/// carries this receipt unchanged instead of opening another reduction budget.
enum SelectedEtfEncodeBudget {
    Active {
        initial: i64,
        remaining: i64,
        trap_reductions: u32,
    },
    Remainder(u8),
    Compression {
        remaining: u32,
    },
}

impl SelectedEtfEncodeBudget {
    fn new(remaining: u32) -> Self {
        let units = i64::from(remaining) * 32;
        Self::Active {
            initial: units,
            remaining: units,
            trap_reductions: remaining,
        }
    }

    /// Rejoin actual current fcalls without replenishing a host-retained
    /// allowance after the scheduler physically hands out a fresh quantum.
    fn rejoin(self, current: u32) -> Result<Self, (u32, Self)> {
        if let Self::Compression { remaining } = self {
            return if current == 0 {
                Err((0, Self::Remainder(0)))
            } else {
                Ok(Self::Compression {
                    remaining: remaining.min(current),
                })
            };
        }
        let capacity = i64::from(current) * 32;
        let (worked, allowed, trap_reductions) = match self {
            Self::Remainder(units) => (i64::from(units), capacity, current),
            Self::Compression { .. } => unreachable!("compression was rejoined above"),
            Self::Active {
                initial,
                remaining,
                trap_reductions,
            } => (
                (initial - remaining).max(0),
                remaining,
                trap_reductions.min(current),
            ),
        };
        if current == 0 || (worked >= capacity && worked >= 32) {
            // Control work can exhaust the real invocation after these units
            // executed. Settle actual work, including signed-fcalls overshoot,
            // then keep only its fraction for the next real invocation.
            return Err((
                u32::try_from(worked / 32).unwrap_or(u32::MAX),
                Self::Remainder((worked % 32) as u8),
            ));
        }
        let remaining = allowed.min(capacity - worked);
        Ok(Self::Active {
            initial: worked + remaining,
            remaining,
            trap_reductions,
        })
    }

    fn parts(&self) -> (i64, i64, u32) {
        match *self {
            Self::Active {
                initial,
                remaining,
                trap_reductions,
            } => (initial, remaining, trap_reductions),
            Self::Remainder(units) => (i64::from(units), 0, 0),
            Self::Compression { remaining } => (0, 0, remaining),
        }
    }

    /// OTP settles the loop/hash floor before compression and starts its
    /// output-byte formula separately. A host handoff cannot refill the
    /// unspent original reduction allowance at this phase boundary.
    fn begin_compression(self, current: u32) -> (u32, Option<Self>) {
        let reductions = self.completed_reductions();
        let cap = match self {
            Self::Active {
                trap_reductions, ..
            } => trap_reductions,
            Self::Remainder(_) => current,
            Self::Compression { remaining } => remaining,
        };
        let remaining = cap.min(current).saturating_sub(reductions);
        (
            reductions,
            (remaining != 0).then_some(Self::Compression { remaining }),
        )
    }

    fn compression_allowance(&self) -> Option<u32> {
        match *self {
            Self::Compression { remaining } => Some(remaining),
            _ => None,
        }
    }

    fn compression_byte_budget(&self, output_remaining: usize) -> Option<usize> {
        const CHUNK: usize = 1 << 18;
        let allowance = self.compression_allowance()? as usize;
        let chunk = output_remaining.min(CHUNK);
        let maximum = allowance.saturating_mul(CHUNK) / 4000;
        Some(if maximum < chunk { maximum + 1 } else { chunk })
    }

    fn compression_completed_reductions(produced: usize) -> u32 {
        u32::try_from(produced.saturating_mul(4000) / (1 << 18)).unwrap_or(u32::MAX)
    }

    fn completed_reductions(&self) -> u32 {
        let (initial, remaining, _) = self.parts();
        u32::try_from((initial - remaining).max(0) / 32).unwrap_or(u32::MAX)
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the move-only encoder continuation stays inline so state transitions do not add allocations"
)]
enum SelectedEtfRuntime {
    New {
        budget: Option<SelectedEtfEncodeBudget>,
    },
    Encoding {
        stream: dreamvm_etf::SelectedEtfEncodeStream,
        frames: Vec<SelectedEtfEncodeFrame>,
        output: Option<dreamvm_etf::SelectedEtfEncodeStream>,
        entry_paid: bool,
        simple: bool,
        budget: Option<SelectedEtfEncodeBudget>,
    },
    EncodeOutputAdmission {
        stream: dreamvm_etf::SelectedEtfEncodeStream,
        budget: Option<SelectedEtfEncodeBudget>,
        simple: bool,
    },
    EncodeFinish {
        session: dreamvm_etf::SelectedEtfEncodeFinishSession,
        budget: Option<SelectedEtfEncodeBudget>,
        simple: bool,
    },
    EncodeBufferReady {
        bytes: Vec<u8>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
    },
    EncodeReady {
        chunks: Vec<dreamvm_etf::EncodedEtfChunk>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        next: usize,
        total: usize,
    },
    EncodeFlatten {
        chunks: VecDeque<dreamvm_etf::EncodedEtfChunk>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        bytes: Vec<u8>,
        chunk_offset: usize,
    },
    EncodeTerminal {
        bytes: dreamvm_etf::SelectedEtfEncodedBytes,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
    },
    EncodeIovecCopiedBuffer {
        bytes: dreamvm_etf::SelectedEtfEncodedBytes,
        copied: Vec<u8>,
        next_segment: usize,
        segment_offset: usize,
        cursor: SelectedEtfOutputCursor,
    },
    EncodeIovecBuild {
        copied_source: dreamvm_term::PreparedResidentBinaryMatchSource,
    },
    EncodeInstall {
        bytes: dreamvm_term::RetainedBinaryRange,
    },
    EncodeMagicSave {
        bytes: dreamvm_etf::SelectedEtfEncodedBytes,
        reference: dreamvm_term::Ref,
        payload: dreamvm_term::MagicPayload,
        remaining: dreamvm_etf::SelectedEtfMagicSaveCursor,
    },
    DecodeCopy {
        bytes: Vec<u8>,
        copied: usize,
        target_len: usize,
        charge_alignment: bool,
    },
    Decoding(dreamvm_etf::SelectedEtfDecodeSession),
    DecodeReady {
        recipe: dreamvm_etf::SelectedEtfTermBuildRecipe,
        session: dreamvm_etf::SelectedEtfPlanSession,
    },
}

enum SelectedEtfEncodeAdvance {
    Advanced,
    Retry,
    Trapped,
    Complete,
    Badarg,
    Badopt,
    SystemLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedEtfOptionStep {
    Advanced,
    Retained,
    Ready,
    Badarg,
}

/// A completed owned phase may be coalesced; retained work surrenders custody.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectedEtfResumeFlow {
    Continue,
    Return,
}

impl SelectedEtfContinuation {
    fn admit_iovec_output_sources(
        &mut self,
        reader: &dreamvm_term::RegionSetTermReadLoan<'_>,
        admit: &mut dreamvm_error::YieldingEtfOutputRootAdmission<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let pending = self
            .iovec_sources
            .iter()
            .filter(|source| matches!(source.origin, SelectedEtfIovecSourceOrigin::Raw(_)))
            .count();
        let mut words = Vec::new();
        words
            .try_reserve_exact(pending)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        for source in &mut self.iovec_sources {
            let SelectedEtfIovecSourceOrigin::Raw(raw) = &source.origin else {
                continue;
            };
            let word = reader
                .etf_encode_output_source(raw)
                .map_err(|error| match error {
                    dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                        YieldingResumeFailure::Allocation
                    }
                    _ => YieldingResumeFailure::Projection,
                })?;
            words.push(word);
        }
        if !words.is_empty() {
            admit(&words, &mut self.iovec_output_roots)?;
        }
        // Every output is owned before raw coordinates disappear. Publication
        // is followed only by allocation-free local state changes.
        let mut index = 0;
        for source in &mut self.iovec_sources {
            if matches!(source.origin, SelectedEtfIovecSourceOrigin::Raw(_)) {
                source.origin = SelectedEtfIovecSourceOrigin::Existing(index);
                index += 1;
            }
        }
        Ok(())
    }

    #[inline]
    fn push_encode_event(
        stream: &mut dreamvm_etf::SelectedEtfEncodeStream,
        event: dreamvm_etf::SelectedEtfEncodeEvent,
    ) -> SelectedEtfEncodeAdvance {
        Self::encode_event_result(stream.push(event))
    }

    #[inline]
    fn encode_event_result(
        result: Result<(), dreamvm_etf::SelectedEtfEncodeFailure>,
    ) -> SelectedEtfEncodeAdvance {
        match result {
            Ok(()) => SelectedEtfEncodeAdvance::Advanced,
            Err(dreamvm_etf::SelectedEtfEncodeFailure::Capacity) => SelectedEtfEncodeAdvance::Retry,
            Err(
                dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                | dreamvm_etf::SelectedEtfEncodeFailure::Compression,
            ) => SelectedEtfEncodeAdvance::SystemLimit,
            Err(
                dreamvm_etf::SelectedEtfEncodeFailure::BadOption(_)
                | dreamvm_etf::SelectedEtfEncodeFailure::Etf(_),
            ) => SelectedEtfEncodeAdvance::Badarg,
        }
    }

    fn retain_option_tuple_children(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if self.option_key.is_none() {
            match context.retain_tuple_element(option, 0) {
                Ok(root) => self.option_key = Some(root),
                Err(YieldingResumeFailure::Allocation) => {
                    return Ok(SelectedEtfOptionStep::Retained);
                }
                Err(error) => return Err(error),
            }
        }
        if self.option_value.is_none() {
            match context.retain_tuple_element(option, 1) {
                Ok(root) => self.option_value = Some(root),
                Err(YieldingResumeFailure::Allocation) => {
                    return Ok(SelectedEtfOptionStep::Retained);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn clear_option_roots(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(root) = self.option_key.take() {
            context.release_root(root)?;
        }
        if let Some(root) = self.option_value.take() {
            context.release_root(root)?;
        }
        if let Some(root) = self.option.take() {
            context.release_root(root)?;
        }
        Ok(())
    }

    fn parse_encode_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if let Some(atom) = context.atom_identity(option)? {
            match atom.as_str() {
                "compressed" => self.encode.compression = Some(6),
                "deterministic" => self.encode.deterministic = true,
                "local" => self.encode.local = true,
                _ => return Ok(SelectedEtfOptionStep::Badarg),
            }
            return Ok(SelectedEtfOptionStep::Ready);
        }
        if context.tuple_arity(option)? != Some(2) {
            return Ok(SelectedEtfOptionStep::Badarg);
        }
        if self.retain_option_tuple_children(context, option)? == SelectedEtfOptionStep::Retained {
            return Ok(SelectedEtfOptionStep::Retained);
        }
        let key = self.option_key.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let value = self
            .option_value
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let Some(key) = context.atom_identity(key)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        let Some(value) = context.small_integer(value)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        match (key.as_str(), value) {
            ("compressed", level @ 0..=9) => self.encode.compression = Some(level as u8),
            ("minor_version", 0) => self.encode.minor_version = YieldingEtfMinorVersion::V0,
            ("minor_version", 1) => self.encode.minor_version = YieldingEtfMinorVersion::V1,
            ("minor_version", 2) => self.encode.minor_version = YieldingEtfMinorVersion::V2,
            _ => return Ok(SelectedEtfOptionStep::Badarg),
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn parse_decode_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if let Some(atom) = context.atom_identity(option)? {
            match atom.as_str() {
                "safe" => self.decode.safe = true,
                "used" => self.decode.used = true,
                _ => return Ok(SelectedEtfOptionStep::Badarg),
            }
            return Ok(SelectedEtfOptionStep::Ready);
        }
        if !dream_extensions_enabled() || context.tuple_arity(option)? != Some(2) {
            return Ok(SelectedEtfOptionStep::Badarg);
        }
        if self.retain_option_tuple_children(context, option)? == SelectedEtfOptionStep::Retained {
            return Ok(SelectedEtfOptionStep::Retained);
        }
        let key = self.option_key.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let value = self
            .option_value
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let Some(key) = context.atom_identity(key)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        let Some(value) = context.small_integer(value)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        match (key.as_str(), value) {
            ("max_term_depth", value) if value > 0 && value <= i64::from(u32::MAX) => {
                self.decode.max_term_depth = value as u32;
            }
            ("max_term_size", value) if value > 0 => match usize::try_from(value) {
                Ok(value) => self.decode.max_term_size = value,
                Err(_) => return Ok(SelectedEtfOptionStep::Badarg),
            },
            _ => return Ok(SelectedEtfOptionStep::Badarg),
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn parse_one_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        let Some(cursor) = self.options else {
            return Ok(SelectedEtfOptionStep::Ready);
        };
        if self.option.is_none() {
            match context.pop_list_root(cursor)? {
                YieldingListCell::Cons { head } => self.option = Some(head),
                YieldingListCell::Nil => {
                    context.release_root(cursor)?;
                    self.options = None;
                    if self.encode.deterministic && self.encode.local {
                        return Ok(SelectedEtfOptionStep::Badarg);
                    }
                    return Ok(SelectedEtfOptionStep::Ready);
                }
                YieldingListCell::Improper => return Ok(SelectedEtfOptionStep::Badarg),
            }
        }
        let option = self.option.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let step = match self.purpose {
            SelectedEtfPurpose::Encode => self.parse_encode_option(context, option)?,
            SelectedEtfPurpose::Decode => self.parse_decode_option(context, option)?,
        };
        if step == SelectedEtfOptionStep::Ready {
            self.clear_option_roots(context)?;
            Ok(SelectedEtfOptionStep::Advanced)
        } else {
            Ok(step)
        }
    }

    /// Count work the codec has walked, in OTP's units: one per term in each
    /// of encoding's two passes, and for decoding one per term in the size pass
    /// plus one per term and per element in the decode pass.
    fn bill(&mut self, units: usize) {
        self.billed_units = self.billed_units.saturating_add(units);
    }

    /// Whole reductions for the units billed so far.
    ///
    /// OTP bumps the process by `units / B2T_BYTES_PER_REDUCTION` (128) for
    /// `binary_to_term/1` and by `units / TERM_TO_BINARY_LOOP_FACTOR` (32) for
    /// `term_to_binary/1` and `erlang:external_size/1`
    /// (`erts/emulator/beam/external.c`). The slice length is bounded by work
    /// units, independently of what is billed.
    fn take_billed_reductions(&mut self) -> u32 {
        let per_reduction = match self.purpose {
            SelectedEtfPurpose::Decode => 128,
            SelectedEtfPurpose::Encode => 32,
        };
        let total = self.unit_remainder.saturating_add(self.billed_units);
        self.billed_units = 0;
        self.unit_remainder = total % per_reduction;
        u32::try_from(total / per_reduction).unwrap_or(u32::MAX)
    }

    fn raise_system_limit(
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        context.raise_system_limit()
    }

    fn raise_bad_option(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        match self.purpose {
            SelectedEtfPurpose::Encode => context.raise_badarg(),
            SelectedEtfPurpose::Decode => context.raise_badopt(),
        }
    }

    fn encode_options(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<dreamvm_etf::SelectedEtfEncodeOptions, SelectedEtfEncodeAdvance> {
        let minor = match self.encode.minor_version {
            YieldingEtfMinorVersion::V0 => dreamvm_etf::MinorVersion::V0,
            YieldingEtfMinorVersion::V1 => dreamvm_etf::MinorVersion::V1,
            YieldingEtfMinorVersion::V2 => dreamvm_etf::MinorVersion::V2,
        };
        let compression = self.encode.compression.map_or(
            dreamvm_etf::SelectedEtfCompression::Disabled,
            dreamvm_etf::SelectedEtfCompression::Level,
        );
        let local = if self.encode.local {
            Some(
                context
                    .etf_identity_domain()
                    .map_err(|_| SelectedEtfEncodeAdvance::SystemLimit)?,
            )
        } else {
            None
        };
        dreamvm_etf::SelectedEtfEncodeOptions::new(
            minor,
            self.encode.deterministic,
            local,
            compression,
        )
        .map_err(|error| match error {
            dreamvm_etf::SelectedEtfEncodeFailure::Capacity
            | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
            | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                SelectedEtfEncodeAdvance::SystemLimit
            }
            dreamvm_etf::SelectedEtfEncodeFailure::BadOption(_) => SelectedEtfEncodeAdvance::Badopt,
            dreamvm_etf::SelectedEtfEncodeFailure::Etf(_) => SelectedEtfEncodeAdvance::Badarg,
        })
    }

    fn start_encode(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<SelectedEtfRuntime, SelectedEtfEncodeAdvance> {
        let size_options = self.encode_options(context)?;
        let options = self.encode_options(context)?;
        let output = if self.iovec {
            dreamvm_etf::SelectedEtfEncodeStream::new_iovec(options, u32::MAX as usize)
        } else {
            dreamvm_etf::SelectedEtfEncodeStream::new(options, u32::MAX as usize)
        };
        Ok(SelectedEtfRuntime::Encoding {
            stream: dreamvm_etf::SelectedEtfEncodeStream::new_external_size(size_options),
            frames: Vec::new(),
            output: Some(output),
            entry_paid: false,
            simple: false,
            budget: None,
        })
    }

    fn resume_codec(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        flow: &mut SelectedEtfResumeFlow,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let runtime =
            core::mem::replace(&mut self.runtime, SelectedEtfRuntime::New { budget: None });
        match runtime {
            SelectedEtfRuntime::New { budget } => match self.purpose {
                SelectedEtfPurpose::Encode => match self.start_encode(context) {
                    Ok(mut runtime) => {
                        let SelectedEtfRuntime::Encoding {
                            budget: output_budget,
                            ..
                        } = &mut runtime
                        else {
                            unreachable!("encode setup prepares its original encoding receipt")
                        };
                        *output_budget = budget;
                        self.runtime = runtime;
                        *flow = SelectedEtfResumeFlow::Continue;
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    Err(SelectedEtfEncodeAdvance::Retry) => {
                        self.runtime = SelectedEtfRuntime::New { budget };
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    Err(SelectedEtfEncodeAdvance::Badarg) => {
                        context.raise_badarg()?;
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                    Err(SelectedEtfEncodeAdvance::Badopt) => {
                        self.raise_bad_option(context)?;
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                    Err(SelectedEtfEncodeAdvance::SystemLimit) => {
                        Self::raise_system_limit(context)?;
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                    Err(
                        SelectedEtfEncodeAdvance::Advanced
                        | SelectedEtfEncodeAdvance::Trapped
                        | SelectedEtfEncodeAdvance::Complete,
                    ) => Err(YieldingResumeFailure::BackendInvariant),
                },
                SelectedEtfPurpose::Decode => {
                    let Some(len) = context.binary_len(self.source)? else {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    };
                    if let Some(input) = context.retain_binary_input(self.source, usize::MAX)? {
                        match context.try_decode_etf_in_young_cursor_premeasured(
                            &input,
                            self.decode,
                            self.premeasured,
                        )? {
                            dreamvm_error::YieldingEtfCursorDecode::Unsupported => {}
                            dreamvm_error::YieldingEtfCursorDecode::Returned { work_charged } => {
                                self.bill(work_charged);
                                return Ok(YieldingBifStep::Complete { reductions: 1 });
                            }
                            dreamvm_error::YieldingEtfCursorDecode::Badarg => {
                                context.raise_badarg()?;
                                return Ok(YieldingBifStep::Complete { reductions: 1 });
                            }
                            dreamvm_error::YieldingEtfCursorDecode::SystemLimit => {
                                context.raise_system_limit()?;
                                return Ok(YieldingBifStep::Complete { reductions: 1 });
                            }
                            dreamvm_error::YieldingEtfCursorDecode::Retry(premeasure) => {
                                self.premeasured = premeasure;
                                self.runtime = SelectedEtfRuntime::New { budget: None };
                                return Ok(YieldingBifStep::BudgetExhausted { reductions: 0 });
                            }
                        }
                        let options = dreamvm_etf::SelectedEtfDecodeOptions::new(
                            self.decode.safe,
                            self.decode.used,
                        );
                        let limits = dreamvm_etf::SelectedEtfTermBuildLimits::new(
                            self.decode.max_term_size,
                            usize::MAX,
                        );
                        let decode_limits = dreamvm_etf::DecodeLimits {
                            max_depth: self.decode.max_term_depth,
                            max_size_bytes: self.decode.max_term_size,
                        };
                        self.runtime = SelectedEtfRuntime::Decoding(
                            dreamvm_etf::SelectedEtfDecodeSession::new_retained_bounded(
                                input,
                                options,
                                context.etf_identity_domain()?,
                                limits,
                                decode_limits,
                            ),
                        );
                        return Ok(YieldingBifStep::Yielded { reductions: 0 });
                    }
                    // OTP B2TPrepare bills a copy only for an unaligned
                    // source. Other reasons to decline retained input do not
                    // authorize that fee. Keep only the qualified scalar.
                    let charge_alignment = context
                        .etf_iovec_binary_source(self.source)?
                        .is_some_and(|source| !source.is_byte_aligned());
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(len).is_err() {
                        self.runtime = SelectedEtfRuntime::New { budget: None };
                        return Ok(YieldingBifStep::Yielded { reductions: 0 });
                    }
                    // Reserve once while empty, then populate only one charged
                    // window per scheduler activation.
                    self.runtime = SelectedEtfRuntime::DecodeCopy {
                        bytes,
                        copied: 0,
                        target_len: len,
                        charge_alignment,
                    };
                    Ok(YieldingBifStep::Yielded { reductions: 0 })
                }
            },
            SelectedEtfRuntime::Encoding {
                stream,
                mut frames,
                mut output,
                mut entry_paid,
                mut simple,
                mut budget,
            } => {
                let mut stream = Some(stream);
                let mut completed = None;
                let mut failure = None;
                let mut reductions = 0;
                let source = self.source;
                let read_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    context.with_etf_encode_reader(
                        source,
                        &mut |reader, word, remaining, _admit_output| {
                            if remaining == 0 {
                                if let Some(receipt) = budget.take() {
                                    let (initial, units, _) = receipt.parts();
                                    let worked = (initial - units).max(0);
                                    reductions = u32::try_from(worked / 32).unwrap_or(u32::MAX);
                                    budget = Some(SelectedEtfEncodeBudget::Remainder(
                                        (worked % 32) as u8,
                                    ));
                                }
                                return Ok(!frames.is_empty());
                            }
                            let receipt = budget
                                .take()
                                .unwrap_or_else(|| SelectedEtfEncodeBudget::new(remaining));
                            let receipt = match receipt.rejoin(remaining) {
                                Ok(receipt) => receipt,
                                Err((settled, receipt)) => {
                                    reductions = settled;
                                    budget = Some(receipt);
                                    return Ok(!frames.is_empty());
                                }
                            };
                            let (initial, mut units, trap_reductions) = receipt.parts();
                            if frames.is_empty() {
                                if frames.try_reserve(32).is_err() && frames.try_reserve(1).is_err()
                                {
                                    failure = Some(SelectedEtfEncodeAdvance::SystemLimit);
                                    return Ok(false);
                                }
                                frames.push(SelectedEtfEncodeFrame::Value(
                                    reader
                                        .etf_encode_source(word)
                                        .map_err(|_| YieldingResumeFailure::Projection)?,
                                ));
                            }
                            let mut host_steps = 0usize;
                            loop {
                                // An empty traversal still needs its constant-time
                                // Complete step before another reader can seed a root.
                                // Sizing can then seed output at this same boundary.
                                if host_steps >= 256 && !frames.is_empty() {
                                    budget = Some(SelectedEtfEncodeBudget::Active {
                                        initial,
                                        remaining: units,
                                        trap_reductions,
                                    });
                                    return Ok(true);
                                }
                                let sizing = output.is_some();
                                if !encode::admit_entry(
                                    &frames,
                                    sizing,
                                    &mut entry_paid,
                                    &mut units,
                                ) {
                                    reductions = trap_reductions;
                                    return Ok(true);
                                }
                                let max_batch = 256usize.saturating_sub(host_steps).clamp(1, 64);
                                let mut step_work = 1usize;
                                match encode::advance_bounded(
                                    reader,
                                    stream
                                        .as_mut()
                                        .ok_or(YieldingResumeFailure::BackendInvariant)?,
                                    &mut frames,
                                    &mut self.iovec_sources,
                                    sizing,
                                    self.encode.deterministic,
                                    &mut units,
                                    max_batch,
                                    &mut step_work,
                                ) {
                                    Ok(SelectedEtfEncodeAdvance::Advanced) => {
                                        host_steps = host_steps.saturating_add(step_work);
                                    }
                                    Ok(SelectedEtfEncodeAdvance::Trapped) => {
                                        reductions = trap_reductions;
                                        return Ok(true);
                                    }
                                    Ok(SelectedEtfEncodeAdvance::Complete) if sizing => {
                                        let counted = stream
                                            .take()
                                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                                        let sized_body_len = match counted.finish_external_size() {
                                            Ok(size) => {
                                                simple = size <= 64
                                                    && (!self.iovec
                                                        || self
                                                            .encode
                                                            .compression
                                                            .is_some_and(|level| level > 0));
                                                size
                                            }
                                            Err(_) => {
                                                failure =
                                                    Some(SelectedEtfEncodeAdvance::SystemLimit);
                                                return Ok(false);
                                            }
                                        };
                                        stream = output.take();
                                        if !self.iovec
                                            && let Some(active) = stream.as_mut()
                                        {
                                            active.reserve_single_buffer(sized_body_len);
                                        }
                                        frames.push(SelectedEtfEncodeFrame::Value(
                                            reader
                                                .etf_encode_source(word)
                                                .map_err(|_| YieldingResumeFailure::Projection)?,
                                        ));
                                        // The selected small result uses OTP's synchronous
                                        // simple encoder, without context work checks.
                                        units = if simple { i64::MAX } else { units.max(0) };
                                        entry_paid = true;
                                    }
                                    Ok(SelectedEtfEncodeAdvance::Complete) => {
                                        if let Err(error) =
                                            self.admit_iovec_output_sources(reader, _admit_output)
                                        {
                                            if error == YieldingResumeFailure::Allocation {
                                                completed = Some(Ok(
                                                    SelectedEtfRuntime::EncodeOutputAdmission {
                                                        stream: stream.take().ok_or(
                                                            YieldingResumeFailure::BackendInvariant,
                                                        )?,
                                                        budget: Some(
                                                            SelectedEtfEncodeBudget::Active {
                                                                initial,
                                                                remaining: units,
                                                                trap_reductions,
                                                            },
                                                        ),
                                                        simple,
                                                    },
                                                ));
                                                return Ok(true);
                                            }
                                            return Err(error);
                                        }
                                        completed = Some(
                                            stream
                                                .as_mut()
                                                .ok_or(YieldingResumeFailure::BackendInvariant)?
                                                .finish_in_place()
                                                .map(|session| SelectedEtfRuntime::EncodeFinish {
                                                    session,
                                                    budget: Some(SelectedEtfEncodeBudget::Active {
                                                        initial,
                                                        remaining: units,
                                                        trap_reductions,
                                                    }),
                                                    simple,
                                                }),
                                        );
                                        return Ok(false);
                                    }
                                    Ok(error) => {
                                        frames.clear();
                                        failure = Some(error);
                                        return Ok(false);
                                    }
                                    Err(error) => {
                                        frames.clear();
                                        failure = Some(match error {
                                            YieldingResumeFailure::Allocation => {
                                                SelectedEtfEncodeAdvance::SystemLimit
                                            }
                                            _ => SelectedEtfEncodeAdvance::Badarg,
                                        });
                                        return Ok(false);
                                    }
                                }
                            }
                        },
                    )
                }));
                match read_result {
                    Ok(Ok(())) => {}
                    result => {
                        // Preserve the original owning stream while the scheduler
                        // clears inert traversal and releases the joined claim.
                        self.runtime = match completed.take() {
                            Some(Ok(runtime)) => runtime,
                            _ => SelectedEtfRuntime::Encoding {
                                stream: stream
                                    .take()
                                    .expect("an interrupted reader retains its stream"),
                                frames,
                                output,
                                entry_paid,
                                simple,
                                budget,
                            },
                        };
                        match result {
                            Ok(Err(error)) => return Err(error),
                            Err(incident) => std::panic::resume_unwind(incident),
                            Ok(Ok(())) => unreachable!(),
                        }
                    }
                }
                if let Some(result) = completed {
                    match result {
                        Ok(runtime) => {
                            self.runtime = runtime;
                            if !matches!(
                                self.runtime,
                                SelectedEtfRuntime::EncodeOutputAdmission { .. }
                            ) {
                                *flow = SelectedEtfResumeFlow::Continue;
                            }
                            return Ok(YieldingBifStep::Yielded { reductions });
                        }
                        Err(error) => {
                            self.runtime = SelectedEtfRuntime::Encoding {
                                stream: stream
                                    .take()
                                    .ok_or(YieldingResumeFailure::BackendInvariant)?,
                                frames,
                                output,
                                entry_paid,
                                simple,
                                budget,
                            };
                            match error {
                                dreamvm_etf::SelectedEtfEncodeFailure::Capacity
                                | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                                | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                                    Self::raise_system_limit(context)?
                                }
                                _ => context.raise_badarg()?,
                            }
                        }
                    }
                    return Ok(YieldingBifStep::Complete { reductions });
                }
                if let Some(error) = failure {
                    self.runtime = SelectedEtfRuntime::Encoding {
                        stream: stream
                            .take()
                            .ok_or(YieldingResumeFailure::BackendInvariant)?,
                        frames,
                        output,
                        entry_paid,
                        simple,
                        budget,
                    };
                    match error {
                        SelectedEtfEncodeAdvance::Badarg => context.raise_badarg()?,
                        SelectedEtfEncodeAdvance::Badopt => self.raise_bad_option(context)?,
                        SelectedEtfEncodeAdvance::Retry | SelectedEtfEncodeAdvance::SystemLimit => {
                            Self::raise_system_limit(context)?
                        }
                        _ => return Err(YieldingResumeFailure::BackendInvariant),
                    }
                    return Ok(YieldingBifStep::Complete { reductions });
                }
                self.runtime = SelectedEtfRuntime::Encoding {
                    stream: stream.ok_or(YieldingResumeFailure::BackendInvariant)?,
                    frames,
                    output,
                    entry_paid,
                    simple,
                    budget,
                };
                Ok(YieldingBifStep::Yielded { reductions })
            }
            SelectedEtfRuntime::EncodeOutputAdmission {
                mut stream,
                budget,
                simple,
            } => {
                let mut completed = None;
                let admitted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    context.with_etf_encode_reader(
                        self.source,
                        &mut |reader, _word, _remaining, admit| match self
                            .admit_iovec_output_sources(reader, admit)
                        {
                            Ok(()) => {
                                completed = Some(stream.finish_in_place());
                                Ok(false)
                            }
                            Err(YieldingResumeFailure::Allocation) => Ok(true),
                            Err(error) => Err(error),
                        },
                    )
                }));
                let failure = completed.as_ref().is_some_and(Result::is_err);
                self.runtime = match completed {
                    Some(Ok(session)) => SelectedEtfRuntime::EncodeFinish {
                        session,
                        budget,
                        simple,
                    },
                    Some(Err(_)) | None => SelectedEtfRuntime::EncodeOutputAdmission {
                        stream,
                        budget,
                        simple,
                    },
                };
                match admitted {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return Err(error),
                    Err(incident) => std::panic::resume_unwind(incident),
                }
                if failure {
                    Self::raise_system_limit(context)?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                if matches!(self.runtime, SelectedEtfRuntime::EncodeFinish { .. }) {
                    *flow = SelectedEtfResumeFlow::Continue;
                }
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeFinish {
                session,
                budget,
                simple,
            } => {
                use dreamvm_etf::SelectedEtfEncodeFinishWork as Work;
                let kind = session.work_kind();
                // The destination query can unwind too. Keep all original
                // finalizer owners in the body until that boundary returns.
                self.runtime = SelectedEtfRuntime::EncodeFinish {
                    session,
                    budget,
                    simple,
                };
                let mut remaining = 0;
                context.with_etf_encode_reader(
                    self.source,
                    &mut |_reader, _word, current, _admit_output| {
                        remaining = current;
                        Ok(false)
                    },
                )?;
                let SelectedEtfRuntime::EncodeFinish {
                    mut session,
                    mut budget,
                    simple,
                } = core::mem::replace(&mut self.runtime, SelectedEtfRuntime::New { budget: None })
                else {
                    unreachable!("the budget query preserves the original finalizer")
                };
                {
                    if let Some(receipt) = budget.take() {
                        match receipt.rejoin(remaining) {
                            Ok(receipt) => budget = Some(receipt),
                            Err((reductions, receipt)) => {
                                self.runtime = SelectedEtfRuntime::EncodeFinish {
                                    session,
                                    budget: Some(receipt),
                                    simple,
                                };
                                return Ok(YieldingBifStep::Yielded { reductions });
                            }
                        }
                    }
                }
                if remaining == 0 && kind == Work::LocalHash && !simple {
                    self.runtime = SelectedEtfRuntime::EncodeFinish {
                        session,
                        budget,
                        simple,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions: 0 });
                }
                // external.c settles (initial_reds - reds) / 32 before
                // compression's independent produced-output-byte formula.
                if kind == Work::Compression {
                    let loop_receipt = budget
                        .as_ref()
                        .is_some_and(|receipt| receipt.compression_allowance().is_none());
                    if loop_receipt {
                        let receipt = budget.take().expect("the loop receipt was inspected");
                        let (reductions, compression) = receipt.begin_compression(remaining);
                        self.runtime = SelectedEtfRuntime::EncodeFinish {
                            session,
                            budget: if simple { None } else { compression },
                            simple,
                        };
                        *flow = SelectedEtfResumeFlow::Continue;
                        return Ok(YieldingBifStep::Yielded {
                            reductions: if simple { 1 } else { reductions },
                        });
                    }
                    if !simple && budget.is_none() {
                        if remaining == 0 {
                            self.runtime = SelectedEtfRuntime::EncodeFinish {
                                session,
                                budget,
                                simple,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        budget = Some(SelectedEtfEncodeBudget::Compression { remaining });
                    }
                }
                let byte_budget = match kind {
                    Work::Copy => SELECTED_ETF_WORK_PER_SLICE as usize * 8,
                    Work::LocalHash if simple => usize::MAX,
                    Work::LocalHash => {
                        let receipt =
                            budget.get_or_insert_with(|| SelectedEtfEncodeBudget::new(remaining));
                        usize::try_from(receipt.parts().1.max(0))
                            .unwrap_or(usize::MAX)
                            .saturating_mul(128)
                    }
                    Work::Compression if simple => usize::MAX,
                    Work::Compression => budget
                        .as_ref()
                        .and_then(|receipt| {
                            receipt.compression_byte_budget(session.compression_output_remaining())
                        })
                        .ok_or(YieldingResumeFailure::BackendInvariant)?,
                };
                let advanced = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    session.resume_in_place(byte_budget)
                }));
                let result = match advanced {
                    Ok(result) => result,
                    Err(incident) => {
                        self.runtime = SelectedEtfRuntime::EncodeFinish {
                            session,
                            budget,
                            simple,
                        };
                        std::panic::resume_unwind(incident);
                    }
                };
                let work = match &result {
                    Ok((_, work)) | Err((_, work)) => *work,
                };
                if kind == Work::LocalHash && !simple {
                    let receipt = budget
                        .as_mut()
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    let (initial, remaining, trap_reductions) = receipt.parts();
                    *receipt = SelectedEtfEncodeBudget::Active {
                        initial,
                        remaining: remaining - i64::try_from(work / 128).unwrap_or(i64::MAX),
                        trap_reductions,
                    };
                }
                match result {
                    Ok((None, _)) => {
                        if session.work_kind() != kind {
                            *flow = SelectedEtfResumeFlow::Continue;
                        }
                        let reductions = match kind {
                            Work::Copy => 0,
                            Work::LocalHash if session.work_kind() != Work::LocalHash => 0,
                            Work::LocalHash | Work::Compression if !simple => {
                                if kind == Work::LocalHash {
                                    let reductions = budget
                                        .as_ref()
                                        .map_or(remaining, |receipt| receipt.parts().2);
                                    budget = None;
                                    reductions
                                } else {
                                    let reductions = budget
                                        .as_ref()
                                        .and_then(SelectedEtfEncodeBudget::compression_allowance)
                                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                                    budget = None;
                                    reductions
                                }
                            }
                            _ => 0,
                        };
                        self.runtime = SelectedEtfRuntime::EncodeFinish {
                            session,
                            budget,
                            simple,
                        };
                        Ok(YieldingBifStep::Yielded { reductions })
                    }
                    Ok((Some(encoded), _)) => {
                        assert!(
                            self.encode_finish_retirement.is_none(),
                            "one original finalizer retires with its body"
                        );
                        self.encode_finish_retirement = Some(session);
                        let reductions = if kind == Work::Compression && !simple {
                            SelectedEtfEncodeBudget::compression_completed_reductions(work)
                        } else if simple && budget.is_some() {
                            1
                        } else {
                            budget
                                .as_ref()
                                .map_or(0, SelectedEtfEncodeBudget::completed_reductions)
                        };
                        let (bytes, magic, segments) = encoded.into_buffered_iovec_parts();
                        self.iovec_segments = segments;
                        *flow = SelectedEtfResumeFlow::Continue;
                        self.runtime = match bytes {
                            dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) => {
                                SelectedEtfRuntime::EncodeBufferReady {
                                    bytes,
                                    magic: Some(magic),
                                }
                            }
                            dreamvm_etf::SelectedEtfEncodedBytes::Chunks(chunks) => {
                                SelectedEtfRuntime::EncodeReady {
                                    chunks,
                                    magic: Some(magic),
                                    next: 0,
                                    total: 0,
                                }
                            }
                        };
                        Ok(YieldingBifStep::Yielded { reductions })
                    }
                    Err((error, _)) => {
                        let reductions = budget
                            .as_ref()
                            .map_or(0, SelectedEtfEncodeBudget::completed_reductions);
                        // Keep failed owned output in the same body until its
                        // scheduler retires it outside all resident guards.
                        self.runtime = SelectedEtfRuntime::EncodeFinish {
                            session,
                            budget,
                            simple,
                        };
                        match error {
                            dreamvm_etf::SelectedEtfEncodeFailure::Capacity
                            | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                            | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                                Self::raise_system_limit(context)?
                            }
                            _ => context.raise_badarg()?,
                        }
                        Ok(YieldingBifStep::Complete { reductions })
                    }
                }
            }
            SelectedEtfRuntime::EncodeBufferReady { bytes, magic } => {
                self.runtime = SelectedEtfRuntime::EncodeTerminal {
                    bytes: dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes),
                    magic,
                };
                *flow = SelectedEtfResumeFlow::Continue;
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeReady {
                chunks,
                magic,
                mut next,
                mut total,
            } => {
                if self.iovec && !self.iovec_segments.is_empty() {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal {
                        bytes: dreamvm_etf::SelectedEtfEncodedBytes::Chunks(chunks),
                        magic,
                    };
                    *flow = SelectedEtfResumeFlow::Continue;
                    return Ok(YieldingBifStep::Yielded { reductions: 0 });
                }
                let mut measured = 0;
                while next < chunks.len() && measured < SELECTED_ETF_WORK_PER_SLICE as usize {
                    let Some(next_total) = total.checked_add(chunks[next].len()) else {
                        self.runtime = SelectedEtfRuntime::EncodeReady {
                            chunks,
                            magic,
                            next,
                            total,
                        };
                        return match Self::raise_system_limit(context) {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
                            Err(error) => Err(error),
                        };
                    };
                    total = next_total;
                    next += 1;
                    measured += 1;
                }
                if next < chunks.len() {
                    self.runtime = SelectedEtfRuntime::EncodeReady {
                        chunks,
                        magic,
                        next,
                        total,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions: 0 });
                }
                let mut bytes = Vec::new();
                if bytes.try_reserve_exact(total).is_err() {
                    self.runtime = SelectedEtfRuntime::EncodeReady {
                        chunks,
                        magic,
                        next,
                        total,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions: 0 });
                }
                self.runtime = SelectedEtfRuntime::EncodeFlatten {
                    chunks: chunks.into(),
                    magic,
                    bytes,
                    chunk_offset: 0,
                };
                *flow = SelectedEtfResumeFlow::Continue;
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeFlatten {
                mut chunks,
                magic,
                mut bytes,
                mut chunk_offset,
            } => {
                let mut copied = 0;
                let mut visited = 0;
                let byte_budget = SELECTED_ETF_WORK_PER_SLICE as usize * 128;
                while !chunks.is_empty()
                    && copied < byte_budget
                    && visited < SELECTED_ETF_WORK_PER_SLICE as usize
                {
                    let chunk = chunks.front().expect("nonempty encoded chunk queue");
                    let take = (chunk.len() - chunk_offset).min(byte_budget - copied);
                    let end = chunk_offset + take;
                    bytes.extend_from_slice(&chunk.as_ref()[chunk_offset..end]);
                    copied += take;
                    chunk_offset = end;
                    if chunk_offset == chunk.len() {
                        chunks.pop_front();
                        chunk_offset = 0;
                        visited += 1;
                    }
                }
                if chunks.is_empty() {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal {
                        bytes: dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes),
                        magic,
                    };
                    *flow = SelectedEtfResumeFlow::Continue;
                } else {
                    self.runtime = SelectedEtfRuntime::EncodeFlatten {
                        chunks,
                        magic,
                        bytes,
                        chunk_offset,
                    };
                }
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeTerminal { bytes, mut magic } => {
                if let Some(cursor) = magic.take() {
                    match cursor.take_next() {
                        dreamvm_etf::SelectedEtfMagicSaveStep::Complete => {}
                        dreamvm_etf::SelectedEtfMagicSaveStep::Request { request, remaining } => {
                            let (reference, payload) = request.into_parts();
                            self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                                bytes,
                                reference,
                                payload,
                                remaining,
                            };
                            *flow = SelectedEtfResumeFlow::Continue;
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                    }
                }
                if self.iovec && !self.iovec_segments.is_empty() {
                    self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                        bytes,
                        copied: Vec::new(),
                        next_segment: 0,
                        segment_offset: 0,
                        cursor: SelectedEtfOutputCursor::default(),
                    };
                    *flow = SelectedEtfResumeFlow::Continue;
                    return Ok(YieldingBifStep::Yielded { reductions: 0 });
                }
                let bytes = match bytes {
                    dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) => bytes,
                    bytes => {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic };
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                };
                let mut bytes = bytes;
                let retained =
                    match dreamvm_term::RetainedBinaryRange::try_from_prepared_bytes_in_place(
                        &mut bytes,
                    ) {
                        Ok(retained) => retained,
                        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                            self.runtime = SelectedEtfRuntime::EncodeTerminal {
                                bytes: dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes),
                                magic,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                    };
                self.runtime = SelectedEtfRuntime::EncodeInstall { bytes: retained };
                *flow = SelectedEtfResumeFlow::Continue;
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                bytes,
                copied,
                next_segment,
                segment_offset,
                cursor,
            } => {
                // Borrow the original output in place. A retained byte source
                // can unwind while lending its window; no owning state leaves
                // the body during that callback or copied-arena admission.
                self.runtime = SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                    bytes,
                    copied,
                    next_segment,
                    segment_offset,
                    cursor,
                };
                let SelectedEtfRuntime::EncodeIovecCopiedBuffer {
                    bytes,
                    copied,
                    next_segment,
                    segment_offset,
                    cursor,
                } = &mut self.runtime
                else {
                    unreachable!("the original iovec output was restored before reading")
                };
                if *next_segment == self.iovec_segments.len() {
                    if let dreamvm_etf::SelectedEtfEncodedBytes::Chunks(chunks) = bytes
                        && !chunks.is_empty()
                    {
                        self.encode_finish_retirement
                            .as_mut()
                            .ok_or(YieldingResumeFailure::BackendInvariant)?
                            .retain_completed_iovec_chunks(chunks)
                            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                    }
                    let source = dreamvm_term::PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes_in_place(copied);
                    return match source {
                        Ok(copied_source) => {
                            self.runtime = SelectedEtfRuntime::EncodeIovecBuild { copied_source };
                            *flow = SelectedEtfResumeFlow::Continue;
                            Ok(YieldingBifStep::Yielded { reductions: 0 })
                        }
                        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                            Ok(YieldingBifStep::Yielded { reductions: 0 })
                        }
                        Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                            Self::raise_system_limit(context)?;
                            Ok(YieldingBifStep::Complete { reductions: 0 })
                        }
                        Err(_) => Err(YieldingResumeFailure::BackendInvariant),
                    };
                }
                match *self
                    .iovec_segments
                    .get(*next_segment)
                    .ok_or(YieldingResumeFailure::BackendInvariant)?
                {
                    dreamvm_etf::SelectedEtfIovecSegment::Copied { start, len } => {
                        let start = start
                            .checked_add(*segment_offset)
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        let remaining = len
                            .checked_sub(*segment_offset)
                            .ok_or(YieldingResumeFailure::BackendInvariant)?;
                        let take = remaining.min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                        if copied.try_reserve(take).is_err() {
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        let copied_now =
                            copy_iovec_output_window(bytes, cursor, start, take, copied)?;
                        *segment_offset += copied_now;
                        if *segment_offset == len {
                            *next_segment += 1;
                            *segment_offset = 0;
                        }
                    }
                    dreamvm_etf::SelectedEtfIovecSegment::Scattered { .. } => {
                        *next_segment += 1;
                    }
                }
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeIovecBuild { copied_source } => {
                self.runtime = SelectedEtfRuntime::EncodeIovecBuild { copied_source };
                let SelectedEtfRuntime::EncodeIovecBuild { copied_source } = &self.runtime else {
                    unreachable!("the original copied arena is retained before building")
                };
                let copied_len = self
                    .iovec_segments
                    .iter()
                    .try_fold(0usize, |total, segment| match segment {
                        dreamvm_etf::SelectedEtfIovecSegment::Copied { len, .. } => {
                            total.checked_add(*len)
                        }
                        dreamvm_etf::SelectedEtfIovecSegment::Scattered { .. } => Some(total),
                    })
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let plan = dreamvm_term::PreparedTermBuildPlan::build(
                    self.iovec_output_roots.len(),
                    |builder, roots| {
                        let mut tail = builder.nil()?;
                        let mut copied_end = copied_len;
                        for segment in self.iovec_segments.iter().rev() {
                            let head = match *segment {
                                dreamvm_etf::SelectedEtfIovecSegment::Copied { len, .. } => {
                                    copied_end = copied_end.checked_sub(len).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?;
                                    builder.etf_iovec_copied_window(
                                        copied_source,
                                        copied_end,
                                        len,
                                    )?
                                }
                                dreamvm_etf::SelectedEtfIovecSegment::Scattered {
                                    len,
                                    source_index,
                                    ..
                                } => {
                                    let source = self.iovec_sources.get(source_index).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?;
                                    match &source.origin {
                                    SelectedEtfIovecSourceOrigin::Existing(index) => builder.existing(roots.get(*index).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?)?,
                                    SelectedEtfIovecSourceOrigin::Backing => {
                                        let range = source.range.checked_driver_byte_subrange(0, len)?;
                                        builder.retained_binary_range(&range)?
                                    }
                                    SelectedEtfIovecSourceOrigin::Raw(_) => return Err(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    ),
                                }
                                }
                            };
                            tail = builder.cons(head, tail)?;
                        }
                        builder.select_result(tail)
                    },
                );
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        return Ok(YieldingBifStep::Yielded { reductions: 0 });
                    }
                    Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                        Self::raise_system_limit(context)?;
                        return Ok(YieldingBifStep::Complete { reductions: 0 });
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                };
                match context.return_prepared_term_plan_with_sources(
                    plan,
                    &self.iovec_output_roots,
                    &[],
                ) {
                    Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
                    Err(
                        YieldingResumeFailure::Allocation
                        | YieldingResumeFailure::Build
                        | YieldingResumeFailure::RootInventory,
                    ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
                    Err(error) => Err(error),
                }
            }
            SelectedEtfRuntime::EncodeInstall { bytes } => {
                self.runtime = SelectedEtfRuntime::EncodeInstall { bytes };
                let SelectedEtfRuntime::EncodeInstall { bytes } = &self.runtime else {
                    unreachable!()
                };
                let iovec = self.iovec;
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let binary = builder.prepared_binary_bytes(bytes)?;
                    if iovec {
                        let nil = builder.nil()?;
                        let list = builder.cons(binary, nil)?;
                        builder.select_result(list)
                    } else {
                        builder.select_result(binary)
                    }
                });
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        return Ok(YieldingBifStep::Yielded { reductions: 0 });
                    }
                    Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                        return match Self::raise_system_limit(context) {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
                            Err(error) => Err(error),
                        };
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        return Ok(YieldingBifStep::Yielded { reductions: 0 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete { reductions: 0 })
            }
            SelectedEtfRuntime::EncodeMagicSave {
                bytes,
                reference,
                payload,
                remaining,
            } => {
                // The original body owns the request throughout the effect,
                // including an incident unwinding from the destination.
                self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                    bytes,
                    reference,
                    payload,
                    remaining,
                };
                let SelectedEtfRuntime::EncodeMagicSave {
                    reference, payload, ..
                } = &self.runtime
                else {
                    unreachable!("the original magic request was restored before publication")
                };
                match context.save_etf_magic_reference(reference, payload) {
                    Ok(true) => {
                        let SelectedEtfRuntime::EncodeMagicSave {
                            bytes, remaining, ..
                        } = std::mem::replace(
                            &mut self.runtime,
                            SelectedEtfRuntime::New { budget: None },
                        )
                        else {
                            unreachable!("publication preserves the original request")
                        };
                        self.runtime = SelectedEtfRuntime::EncodeTerminal {
                            bytes,
                            magic: Some(remaining),
                        };
                        *flow = SelectedEtfResumeFlow::Continue;
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    Ok(false) => match context.raise_badarg() {
                        Ok(()) => Ok(YieldingBifStep::Complete { reductions: 0 }),
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => Ok(YieldingBifStep::Yielded { reductions: 0 }),
                        Err(error) => Err(error),
                    },
                    Err(error) => {
                        if matches!(
                            error,
                            YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory
                        ) {
                            Ok(YieldingBifStep::Yielded { reductions: 0 })
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            SelectedEtfRuntime::DecodeCopy {
                mut bytes,
                copied,
                target_len,
                charge_alignment,
            } => {
                let take = (target_len - copied).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                let end = copied + take;
                if take != 0 {
                    let copied_window = context
                        .with_binary_window(self.source, copied, take, |source| {
                            bytes.extend_from_slice(source);
                        })
                        // Match the copy adapter's source allocation-refusal path.
                        .map(|window| window.is_some())
                        .map_err(|failure| match failure {
                            YieldingResumeFailure::Allocation => YieldingResumeFailure::Projection,
                            failure => failure,
                        });
                    match copied_window {
                        Ok(true) => {}
                        Ok(false) => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete { reductions: 1 });
                        }
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            self.runtime = SelectedEtfRuntime::DecodeCopy {
                                bytes,
                                copied,
                                target_len,
                                charge_alignment,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 0 });
                        }
                        Err(error) => {
                            return Err(error);
                        }
                    }
                }
                if charge_alignment {
                    let charged = self
                        .decode_budget
                        .as_mut()
                        .ok_or(YieldingResumeFailure::BackendInvariant)?
                        .consume(end / 8 - copied / 8);
                    self.bill(charged);
                }
                let reductions = 0;
                if end < target_len {
                    self.runtime = SelectedEtfRuntime::DecodeCopy {
                        bytes,
                        copied: end,
                        target_len,
                        charge_alignment,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions });
                }
                let domain = context.etf_identity_domain()?;
                let options =
                    dreamvm_etf::SelectedEtfDecodeOptions::new(self.decode.safe, self.decode.used);
                // Every decoded term consumes at least one ETF byte. Bound
                // term count by the same first-term byte envelope instead of
                // rejecting valid, compact lists at an unrelated node count.
                let limits = dreamvm_etf::SelectedEtfTermBuildLimits::new(
                    self.decode.max_term_size,
                    // Atom references share canonical text independently of wire width.
                    // The decoder enforces the selected encoded/inflated byte bound.
                    usize::MAX,
                );
                let decode_limits = dreamvm_etf::DecodeLimits {
                    max_depth: self.decode.max_term_depth,
                    max_size_bytes: self.decode.max_term_size,
                };
                self.runtime = SelectedEtfRuntime::Decoding(
                    dreamvm_etf::SelectedEtfDecodeSession::new_bounded(
                        bytes.into_boxed_slice(),
                        options,
                        domain,
                        limits,
                        decode_limits,
                    ),
                );
                let receipt = self
                    .decode_budget
                    .as_mut()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                if receipt.is_spent() {
                    receipt.request_refill();
                    return Ok(YieldingBifStep::BudgetExhausted { reductions });
                }
                Ok(YieldingBifStep::Yielded { reductions })
            }
            SelectedEtfRuntime::Decoding(session) => {
                let receipt = self
                    .decode_budget
                    .as_mut()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                match session
                    .resume_with_budget(SELECTED_ETF_WORK_PER_SLICE as usize * 128, receipt)
                {
                    dreamvm_etf::SelectedEtfDecodeProgress::Pending {
                        session,
                        work_charged,
                    } => {
                        self.bill(work_charged);
                        self.runtime = SelectedEtfRuntime::Decoding(session);
                        if self
                            .decode_budget
                            .as_ref()
                            .is_some_and(|budget| budget.needs_refill())
                        {
                            Ok(YieldingBifStep::BudgetExhausted { reductions: 0 })
                        } else {
                            Ok(YieldingBifStep::Yielded { reductions: 0 })
                        }
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::NeedEffect {
                        request,
                        work_charged,
                    } => {
                        self.bill(work_charged);
                        use dreamvm_etf::{
                            SelectedEtfDecodeAdmission as Admission,
                            SelectedEtfDecodeEffect as Effect,
                            SelectedEtfDecodeEffectResolution as Resolution,
                        };
                        let resolution = match request.effect() {
                            Effect::Atom { atom, admission } => {
                                let admission = match admission {
                                    Admission::ExistingOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ExistingOnly
                                    }
                                    Admission::ActiveOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ActiveOnly
                                    }
                                    Admission::Admit => dreamvm_error::YieldingEtfAdmission::Admit,
                                };
                                if context.resolve_etf_atom(atom, admission)? {
                                    Resolution::Accepted
                                } else {
                                    Resolution::Rejected
                                }
                            }
                            Effect::Export {
                                module,
                                function,
                                arity,
                                admission,
                            } => {
                                let admission = match admission {
                                    Admission::ExistingOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ExistingOnly
                                    }
                                    Admission::ActiveOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ActiveOnly
                                    }
                                    Admission::Admit => dreamvm_error::YieldingEtfAdmission::Admit,
                                };
                                // OTP's safe EXPORT_EXT accepts a builtin
                                // without a loaded code-index entry. Match
                                // the NIF adapter before querying the
                                // separate active-export registry.
                                if crate::process::is_builtin_atoms(module, function, *arity)
                                    || context
                                        .resolve_etf_export(module, function, *arity, admission)?
                                {
                                    Resolution::Accepted
                                } else {
                                    Resolution::Rejected
                                }
                            }
                            Effect::RecoverMagic { reference } => {
                                Resolution::Recovered(context.recover_etf_magic(reference)?)
                            }
                        };
                        let session = request
                            .resolve(resolution)
                            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                        self.runtime = SelectedEtfRuntime::Decoding(session);
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::Ready {
                        decoded,
                        work_charged,
                    } => {
                        self.bill(work_charged);
                        let (recipe, _) = decoded.into_parts();
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        self.bill(work_charged);
                        match error {
                            dreamvm_etf::SelectedEtfDecodeFailure::Badarg(_) => {
                                context.raise_badarg()?
                            }
                            dreamvm_etf::SelectedEtfDecodeFailure::SystemLimit
                            | dreamvm_etf::SelectedEtfDecodeFailure::Capacity => {
                                Self::raise_system_limit(context)?
                            }
                        }
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                }
            }
            SelectedEtfRuntime::DecodeReady {
                recipe,
                mut session,
            } => {
                // Diagnostic: compile a bounded recipe through the existing
                // whole-plan builder. Slice fairness and exact debit need
                // separate qualification; effects and installation stay original.
                let prepared = if recipe
                    .compilation_work()
                    .is_ok_and(|work| work <= 64 * 1024)
                {
                    recipe.prepare_plan().map(|plan| (Some(plan), 0))
                } else {
                    recipe.resume_plan_session(&mut session, SELECTED_ETF_WORK_PER_SLICE as usize)
                };
                let (plan, work) = match prepared {
                    Ok(progress) => progress,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(_) => {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return match context.raise_badarg() {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    }
                };
                // The size pass was billed when the decoder finished. Building the
                // plan from the recipe is the engine's own work, not OTP's.
                let _ = work;
                let Some(plan) = plan else {
                    self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                    return Ok(YieldingBifStep::Yielded { reductions: 0 });
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

impl YieldingBifContinuation for SelectedEtfContinuation {
    fn uses_otp_encode_accounting(&self) -> bool {
        matches!(self.purpose, SelectedEtfPurpose::Encode)
    }

    fn clear_etf_encode_traversal(&mut self) {
        for source in &mut self.iovec_sources {
            if matches!(source.origin, SelectedEtfIovecSourceOrigin::Raw(_)) {
                source.origin = SelectedEtfIovecSourceOrigin::Backing;
            }
        }
        if let SelectedEtfRuntime::Encoding { frames, .. } = &mut self.runtime {
            frames.clear();
        }
    }

    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // The codec's stages between its bounded walks charge nothing, as in
        // OTP, where the whole call is one BIF. They run in the same resume,
        // up to a fixed number. Only completed encode phases coalesce. A
        // host boundary or output refusal immediately returns custody without
        // charging a synthetic reduction or spinning on the same installer.
        const STAGES_PER_RESUME: usize = 1024;
        let mut base_reductions = u32::from(core::mem::take(&mut self.base_reduction_pending));
        let mut stages = 0;
        loop {
            let mut flow = if matches!(self.purpose, SelectedEtfPurpose::Decode) {
                SelectedEtfResumeFlow::Continue
            } else {
                SelectedEtfResumeFlow::Return
            };
            let step = self.resume_once(context, base_reductions, &mut flow)?;
            base_reductions = 0;
            stages += 1;
            match step {
                YieldingBifStep::Yielded { reductions: 0 }
                    if flow == SelectedEtfResumeFlow::Continue && stages < STAGES_PER_RESUME => {}
                step => return Ok(step),
            }
        }
    }
}

impl SelectedEtfContinuation {
    fn resume_once(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        base_reductions: u32,
        flow: &mut SelectedEtfResumeFlow,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if matches!(self.purpose, SelectedEtfPurpose::Encode)
            && let SelectedEtfRuntime::New { budget } = &mut self.runtime
            && budget.is_none()
        {
            // Reading fcalls does not inspect the source. OTP validates
            // all options before starting source sizing or disabling GC.
            *budget = Some(SelectedEtfEncodeBudget::new(
                context.reductions_remaining()?,
            ));
        }
        if self.options.is_some() {
            match self.parse_one_option(context)? {
                SelectedEtfOptionStep::Advanced => {
                    *flow = SelectedEtfResumeFlow::Continue;
                    return Ok(YieldingBifStep::Yielded {
                        reductions: base_reductions,
                    });
                }
                SelectedEtfOptionStep::Retained => {
                    *flow = if matches!(self.purpose, SelectedEtfPurpose::Encode) {
                        SelectedEtfResumeFlow::Return
                    } else {
                        SelectedEtfResumeFlow::Continue
                    };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: base_reductions,
                    });
                }
                SelectedEtfOptionStep::Badarg => {
                    self.raise_bad_option(context)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: base_reductions.max(1),
                    });
                }
                SelectedEtfOptionStep::Ready => {}
            }
        }
        if matches!(
            self.runtime,
            SelectedEtfRuntime::DecodeCopy { .. } | SelectedEtfRuntime::Decoding(_)
        ) {
            // Entry has reached the scheduler before semantic work starts.
            // Fractional units already executed reduce this actual allowance.
            let units = (context.reductions_remaining()? as usize)
                .saturating_mul(128)
                .saturating_sub(self.unit_remainder);
            if let Some(receipt) = &mut self.decode_budget {
                receipt.rejoin(units);
            } else {
                self.decode_budget = Some(dreamvm_etf::SelectedEtfDecodeBudget::new(units));
            }
        }
        let step = self.resume_codec(context, flow)?;
        let billed = self.take_billed_reductions();
        let extra = base_reductions.saturating_add(billed);
        Ok(match step {
            YieldingBifStep::Yielded { reductions } => YieldingBifStep::Yielded {
                reductions: reductions.saturating_add(extra),
            },
            YieldingBifStep::Complete { reductions } => YieldingBifStep::Complete {
                reductions: reductions.saturating_add(extra),
            },
            YieldingBifStep::Trap { future, reductions } => YieldingBifStep::Trap {
                future,
                reductions: reductions.saturating_add(extra),
            },
            YieldingBifStep::BudgetExhausted { reductions } => YieldingBifStep::BudgetExhausted {
                reductions: reductions.saturating_add(extra),
            },
            YieldingBifStep::DisplayStringTrap { .. }
            | YieldingBifStep::RegexTrap { .. }
            | YieldingBifStep::BeamTailCall { .. } => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
        })
    }
}

fn start_selected_etf(purpose: SelectedEtfPurpose, has_options: bool) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose,
        has_options,
        iovec: false,
        premeasured: None,
    })
}

/// Rejoin the original rooted decoder after a synchronous cursor decline.
#[doc(hidden)]
pub fn start_selected_binary_to_term(has_options: bool) -> YieldingBifStart {
    start_selected_binary_to_term_premeasured(has_options, None)
}

/// Rejoin the original rooted decoder while carrying a validated cursor
/// measurement across young-heap GC.
#[doc(hidden)]
pub fn start_selected_binary_to_term_premeasured(
    has_options: bool,
    premeasured: Option<dreamvm_error::YieldingEtfPremeasure>,
) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose: SelectedEtfPurpose::Decode,
        has_options,
        iovec: false,
        premeasured,
    })
}

fn synchronous_binary_to_term<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_options: bool,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    let mut options = YieldingEtfDecodeOptions::default();
    if has_options {
        let mut valid = true;
        let visited = args.with_term_ref(1, |list| {
            list.visit_list(32, |item| {
                let dreamvm_bif_traits::TermRefListItem::Element(option) = item else {
                    valid = false;
                    return false;
                };
                match option
                    .as_atom()
                    .ok()
                    .flatten()
                    .as_ref()
                    .map(erly_symbols::Atom::as_str)
                {
                    Some("safe") => options.safe = true,
                    Some("used") => options.used = true,
                    _ => valid = false,
                }
                valid
            })
        });
        if !valid
            || !matches!(
                visited,
                Ok(Ok(dreamvm_term::RegionSetListVisit::Proper { .. }))
            )
        {
            return None;
        }
    }
    let input = match args.with_term_ref(0, |term| term.retain_binary_input(usize::MAX)) {
        Ok(Ok(Some(input))) => input,
        _ => return None,
    };
    call.try_return_etf_decode(args, input, options, has_options)
        .expect("decode staging retains its original call brand and terminal")
}

fn start_selected_iovec(has_options: bool) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose: SelectedEtfPurpose::Encode,
        has_options,
        iovec: true,
        premeasured: None,
    })
}

fn synchronous_encode_options(
    args: BifArgs<'_>,
    has_options: bool,
    maximum_options: usize,
) -> Result<YieldingEtfEncodeOptions, ()> {
    let mut options = YieldingEtfEncodeOptions::default();
    if !has_options {
        return Ok(options);
    }
    let mut valid = true;
    let visited = args.with_term_ref(1, |list| {
        list.visit_list(maximum_options, |item| {
            let dreamvm_bif_traits::TermRefListItem::Element(option) = item else {
                valid = false;
                return false;
            };
            if let Some(atom) = option.as_atom().ok().flatten() {
                match atom.as_str() {
                    "compressed" => options.compression = Some(6),
                    "deterministic" => options.deterministic = true,
                    "local" => options.local = true,
                    _ => valid = false,
                }
            } else if option.tuple_arity().ok().flatten() == Some(2) {
                let key = option
                    .with_tuple_element(0, |key| key.as_atom().ok().flatten())
                    .ok()
                    .flatten()
                    .flatten();
                let value = option
                    .with_tuple_element(1, |value| value.as_small())
                    .ok()
                    .flatten()
                    .flatten();
                match (key.as_ref().map(erly_symbols::Atom::as_str), value) {
                    (Some("compressed"), Some(level @ 0..=9)) => {
                        options.compression = Some(level as u8)
                    }
                    (Some("minor_version"), Some(0)) => {
                        options.minor_version = YieldingEtfMinorVersion::V0
                    }
                    (Some("minor_version"), Some(1)) => {
                        options.minor_version = YieldingEtfMinorVersion::V1
                    }
                    (Some("minor_version"), Some(2)) => {
                        options.minor_version = YieldingEtfMinorVersion::V2
                    }
                    _ => valid = false,
                }
            } else {
                valid = false;
            }
            valid
        })
    });
    if valid
        && matches!(
            visited,
            Ok(Ok(dreamvm_term::RegionSetListVisit::Proper { .. }))
        )
        && !(options.local && options.deterministic)
    {
        Ok(options)
    } else {
        Err(())
    }
}

// Fence and refusal laws exercise the retained continuation deliberately.
// Their scheduler hooks run after admission, so they must select that path
// before a fitting synchronous encode can complete.
#[cfg(feature = "test-observability")]
thread_local! {
    static SYNCHRONOUS_ENCODE_ADMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_set_etf_encode_synchronous_admission(admitted: bool) {
    SYNCHRONOUS_ENCODE_ADMITTED.with(|state| state.set(admitted));
}

fn synchronous_term_to_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_options: bool,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    #[cfg(feature = "test-observability")]
    if !SYNCHRONOUS_ENCODE_ADMITTED.with(std::cell::Cell::get) {
        return None;
    }
    let remaining = call.reductions_remaining();
    if remaining <= 1 {
        return None;
    }
    let options = synchronous_encode_options(args, has_options, 32).ok()?;
    let encoded = args.with_term_ref(0, |term| {
        term.with_etf_encode_reader(|reader, source| {
            let minor = match options.minor_version {
                YieldingEtfMinorVersion::V0 => dreamvm_etf::MinorVersion::V0,
                YieldingEtfMinorVersion::V1 => dreamvm_etf::MinorVersion::V1,
                YieldingEtfMinorVersion::V2 => dreamvm_etf::MinorVersion::V2,
            };
            let local = if options.local {
                Some(reader.etf_encode_identity_domain().ok()?)
            } else {
                None
            };
            let normalized = || {
                dreamvm_etf::SelectedEtfEncodeOptions::new(
                    minor,
                    options.deterministic,
                    local.clone(),
                    options.compression.map_or(
                        dreamvm_etf::SelectedEtfCompression::Disabled,
                        dreamvm_etf::SelectedEtfCompression::Level,
                    ),
                )
                .ok()
            };
            encode::synchronous_bounded(
                reader,
                source,
                normalized()?,
                normalized()?,
                options.deterministic,
                remaining,
                65_536,
            )
        })
    });
    let (bytes, reductions) = match encoded {
        Ok(Ok(Some(encoded))) => encoded,
        _ => return None,
    };
    let returned = call.return_binary(args, bytes).ok()?;
    // Call/apply entry already charged the base reduction; bill only the
    // completion/work fee beyond entry, matching the yielding path.
    call.charge_extra_reductions(reductions.saturating_sub(1));
    Some(returned)
}

fn synchronous_external_size<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_bif_traits::ExceptionSpec;
    let options = match synchronous_encode_options(args, has_options, usize::MAX) {
        Ok(options) => options,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("size option refusal leaves its exception terminal available");
        }
    };
    let size = args.with_term_ref(0, |term| {
        term.with_etf_encode_reader(|reader, source| {
            let minor = match options.minor_version {
                YieldingEtfMinorVersion::V0 => dreamvm_etf::MinorVersion::V0,
                YieldingEtfMinorVersion::V1 => dreamvm_etf::MinorVersion::V1,
                YieldingEtfMinorVersion::V2 => dreamvm_etf::MinorVersion::V2,
            };
            let local = if options.local {
                Some(
                    reader
                        .etf_encode_identity_domain()
                        .map_err(|_| SelectedEtfEncodeAdvance::Badarg)?,
                )
            } else {
                None
            };
            let normalized = dreamvm_etf::SelectedEtfEncodeOptions::new(
                minor,
                options.deterministic,
                local,
                options.compression.map_or(
                    dreamvm_etf::SelectedEtfCompression::Disabled,
                    dreamvm_etf::SelectedEtfCompression::Level,
                ),
            )
            .map_err(|_| SelectedEtfEncodeAdvance::Badopt)?;
            encode::external_size(reader, source, normalized)
        })
    });
    let size = match size {
        Ok(Ok(Ok(size))) => size,
        Ok(Ok(Err(SelectedEtfEncodeAdvance::Badarg | SelectedEtfEncodeAdvance::Badopt))) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("size failure retains its exception terminal");
        }
        _ => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("size refusal retains its exception terminal");
        }
    };
    let result = if let Ok(size) = i64::try_from(size) {
        call.return_small(args, size)
    } else {
        call.return_built(args, &[], |builder| {
            let size = builder.unsigned_integer(size as u64)?;
            builder.select(size)
        })
    };
    result.unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("size result refusal leaves its exception terminal available")
    })
}

/// Size the uncompressed ETF representation synchronously without retaining
/// encoded output, trapping, or charging traversal reductions.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "external_size",
    arity = 1,
    cost = 0,
    charge_owner = "descriptor"
)]
pub fn bif_external_size_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    synchronous_external_size(call, args, false)
}

/// Validate term-to-binary options, then size the uncompressed ETF form.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "external_size",
    arity = 2,
    cost = 0,
    charge_owner = "descriptor"
)]
pub fn bif_external_size_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    synchronous_external_size(call, args, true)
}

/// Selected `erlang:term_to_binary/1` through the resident encoder.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_binary",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_binary_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    synchronous_term_to_binary(call, args, false).unwrap_or_else(|| {
        dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
            SelectedEtfPurpose::Encode,
            false,
        ))
    })
}

/// Selected `erlang:term_to_binary/2` through the resident encoder.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_binary",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    synchronous_term_to_binary(call, args, true).unwrap_or_else(|| {
        dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
            SelectedEtfPurpose::Encode,
            true,
        ))
    })
}

/// Decode one ETF term without a default size or nesting-depth policy limit.
///
/// Work yields in bounded slices. ETF wire widths, checked arithmetic and
/// fallible allocation still constrain what the VM can represent.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_term_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    synchronous_binary_to_term(call, args, false).unwrap_or_else(|| {
        dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_binary_to_term(false))
    })
}

/// Selected `erlang:binary_to_term/2` under the original process owner.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_term_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    synchronous_binary_to_term(call, args, true).unwrap_or_else(|| {
        dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_binary_to_term(true))
    })
}

// ---------------------------------------------------------------------------
// erlang:term_to_iovec/1,2
// ---------------------------------------------------------------------------
//
// OTP source: `erts/preloaded/src/erlang.erl` - `term_to_iovec/1` and
// `term_to_iovec/2` are NIF stubs (`erlang:nif_error(undefined)`). The C
// implementation can scatter large off-heap refc binaries directly into the
// iovec rather than copying them into the output binary.
//
// The selected path retains OTP's aligned refc-binary payload split, builds
// one list element per copied or scattered iov segment, and preserves the
// common backing of every copied result segment. Its LOCAL_EXT hash follows
// the segmented hash boundary used by the pinned C implementation.

/// Encode the exact source and return OTP's segmented iovec in the caller.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_iovec_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_iovec(false))
}

/// The options variant retains the selected encoder's bounded traversal and
/// exact output bytes. OTP rejects the `iovec` atom in this BIF's options.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_iovec_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_iovec(true))
}

// ---------------------------------------------------------------------------
// Rustler NIF compatibility safe-export walk
// ---------------------------------------------------------------------------

fn append_nif_call_document_node(
    parts: &mut TermDocumentParts,
    kind: TermNodeKind,
    children: &[TermNodeId],
) -> Option<TermNodeId> {
    parts.nodes.try_reserve(1).ok()?;
    let node = TermNodeId(parts.nodes.len());
    parts.nodes.push(TermNode {
        kind,
        parent: None,
        first_child: children.first().copied(),
        last_child: children.last().copied(),
        next_sibling: None,
    });
    for (index, child) in children.iter().enumerate() {
        let child_node = parts.nodes.get_mut(child.0)?;
        child_node.parent = Some(node);
        child_node.next_sibling = children.get(index + 1).copied();
    }
    Some(node)
}

fn extend_nif_call_document_bytes(storage: &mut Vec<u8>, bytes: &[u8]) -> Option<TermRange> {
    let start = storage.len();
    storage.try_reserve(bytes.len()).ok()?;
    storage.extend_from_slice(bytes);
    Some(TermRange::new(start, storage.len()))
}

fn build_nif_call_document(
    recipe: &dreamvm_etf::SelectedEtfTermBuildRecipe,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> Option<Arc<NifCallTermDocument>> {
    use dreamvm_etf::SelectedEtfTermBuildOp as Op;
    let mut native_record_atom_indices = Vec::new();
    let mut parts = TermDocumentParts {
        nodes: Vec::new(),
        root: TermNodeId(0),
        limbs: Vec::new(),
        bytes: Vec::new(),
        native_field_names: Vec::new(),
    };
    let mut values: Vec<TermNodeId> = Vec::new();
    for op in recipe.operations() {
        let mut children = 0;
        let kind = match op {
            Op::Nil => TermNodeKind::Nil,
            Op::Small(value) => TermNodeKind::Small(*value),
            Op::BigInt(sign, digits) => {
                let sign = match sign {
                    erly_etf::Sign::Positive => num_bigint::Sign::Plus,
                    erly_etf::Sign::Negative => num_bigint::Sign::Minus,
                };
                let value = num_bigint::BigInt::from_bytes_le(sign, digits);
                if let Some(value) = value.to_i64() {
                    TermNodeKind::Small(value)
                } else {
                    let (sign, limbs) = value.to_u64_digits();
                    let start = parts.limbs.len();
                    parts.limbs.try_reserve(limbs.len()).ok()?;
                    parts.limbs.extend(limbs);
                    TermNodeKind::BigInt {
                        sign: if sign == num_bigint::Sign::Minus {
                            FragmentBigIntSign::Negative
                        } else {
                            FragmentBigIntSign::Positive
                        },
                        limbs: TermRange::new(start, parts.limbs.len()),
                    }
                }
            }
            Op::Float(value) => TermNodeKind::Float(value.to_bits()),
            Op::Atom(atom) => TermNodeKind::Atom(atom.clone()),
            Op::Binary(bytes) => TermNodeKind::Binary {
                bytes: extend_nif_call_document_bytes(&mut parts.bytes, bytes)?,
                bit_len: u64::try_from(bytes.len()).ok()?.checked_mul(8)?,
            },
            Op::BitBinary(bytes, bit_len) => TermNodeKind::Binary {
                bytes: extend_nif_call_document_bytes(&mut parts.bytes, bytes)?,
                bit_len: *bit_len,
            },
            Op::Pid(pid) => TermNodeKind::Pid(pid.clone()),
            Op::Port(port) => TermNodeKind::Port(port.clone()),
            Op::Reference(reference) => TermNodeKind::Reference(reference.clone()),
            // NIF decoding deliberately resolves RecoverMagic to None. Do not
            // silently discard an allocation edge if that policy ever changes.
            Op::MagicReference(..) => return None,
            Op::Tuple(count) => {
                children = *count;
                TermNodeKind::Tuple { arity: *count }
            }
            Op::List(count) => {
                let start = values.len().checked_sub(count.checked_add(1)?)?;
                let mut tail = values.pop()?;
                for index in (start..values.len()).rev() {
                    tail = append_nif_call_document_node(
                        &mut parts,
                        TermNodeKind::Cons,
                        &[values[index], tail],
                    )?;
                }
                values.truncate(start);
                values.try_reserve(1).ok()?;
                values.push(tail);
                continue;
            }
            Op::Map(count) => {
                children = count.checked_mul(2)?;
                TermNodeKind::Map { pair_count: *count }
            }
            Op::NativeRecord {
                module,
                name,
                is_exported,
                field_names,
            } => {
                children = field_names.len();
                let start = parts.native_field_names.len();
                parts.native_field_names.try_reserve(children).ok()?;
                parts.native_field_names.extend(field_names.iter().cloned());
                let mut indices = Vec::new();
                indices.try_reserve_exact(children).ok()?;
                for field in field_names {
                    indices.push(atom_table.existing(field.as_str())?.index());
                }
                native_record_atom_indices.try_reserve(1).ok()?;
                native_record_atom_indices.push((TermNodeId(parts.nodes.len()), indices));
                TermNodeKind::NativeRecord {
                    module: module.clone(),
                    name: name.clone(),
                    is_exported: *is_exported,
                    field_names: TermRange::new(start, parts.native_field_names.len()),
                }
            }
            Op::ExternalFun {
                module,
                function,
                arity,
            } => TermNodeKind::Fun(TermFunHeader {
                kind: FunKind::External,
                module: module.clone(),
                function: function.clone(),
                arity: *arity,
                fun_label: u32::MAX,
                index: 0,
                old_index: 0,
                old_uniq: 0,
                new_uniq: None,
                creator: None,
                env_len: 0,
            }),
            Op::LocalFun {
                module,
                creator,
                arity,
                index,
                old_index,
                old_uniq,
                new_uniq,
                environment_count,
            } => {
                children = *environment_count;
                TermNodeKind::Fun(TermFunHeader {
                    kind: FunKind::Local,
                    module: module.clone(),
                    function: module.clone(),
                    arity: *arity,
                    fun_label: u32::MAX,
                    index: *index,
                    old_index: *old_index,
                    old_uniq: *old_uniq,
                    new_uniq: Some(*new_uniq),
                    creator: Some(creator.clone()),
                    env_len: *environment_count,
                })
            }
        };
        let start = values.len().checked_sub(children)?;
        let node = append_nif_call_document_node(&mut parts, kind, &values[start..])?;
        values.truncate(start);
        values.try_reserve(1).ok()?;
        values.push(node);
    }
    if values.len() != 1 {
        return None;
    }
    // Recipes are postfix; bounded documents publish dense preorder nodes.
    // Derive that permutation from the original child links before changing
    // any ordinal, preserving definition-order children and source map pairs.
    let mut preorder = Vec::new();
    preorder.try_reserve_exact(parts.nodes.len()).ok()?;
    preorder.resize(parts.nodes.len(), usize::MAX);
    values.try_reserve(parts.nodes.len()).ok()?;
    let mut next = 0;
    while let Some(node) = values.pop() {
        preorder[node.0] = next;
        next += 1;
        let start = values.len();
        let mut child = parts.nodes[node.0].first_child;
        while let Some(node) = child {
            values.push(node);
            child = parts.nodes[node.0].next_sibling;
        }
        values[start..].reverse();
    }
    if next != parts.nodes.len() {
        return None;
    }
    for node in &mut parts.nodes {
        node.parent = node.parent.map(|node| TermNodeId(preorder[node.0]));
        node.first_child = node.first_child.map(|node| TermNodeId(preorder[node.0]));
        node.last_child = node.last_child.map(|node| TermNodeId(preorder[node.0]));
        node.next_sibling = node.next_sibling.map(|node| TermNodeId(preorder[node.0]));
    }
    for (node, _) in &mut native_record_atom_indices {
        node.0 = preorder[node.0];
    }
    for index in 0..preorder.len() {
        while preorder[index] != index {
            let destination = preorder[index];
            parts.nodes.swap(index, destination);
            preorder.swap(index, destination);
        }
    }
    parts.root = TermNodeId(0);
    let mut document = TermDocument::from_bounded_visit(parts);
    for (node, indices) in native_record_atom_indices {
        document
            .attach_native_record_atom_indices(node, indices)
            .ok()?;
    }
    let document = Arc::new(document);
    Some(Arc::new(NifCallTermDocument::Bounded {
        node: document.root(),
        document,
    }))
}

fn decode_selected_nif_etf_recipe(
    prefix: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<(dreamvm_etf::SelectedEtfTermBuildRecipe, usize)> {
    use dreamvm_etf::{
        SelectedEtfDecodeAdmission as Admission, SelectedEtfDecodeEffect as Effect,
        SelectedEtfDecodeEffectResolution as Resolution, SelectedEtfDecodeProgress as Progress,
    };

    let mut raw = Vec::new();
    raw.try_reserve_exact(prefix.len()).ok()?;
    raw.extend_from_slice(prefix);
    let mut session = dreamvm_etf::SelectedEtfDecodeSession::new_bounded(
        raw.into_boxed_slice(),
        dreamvm_etf::SelectedEtfDecodeOptions::new(safe, false),
        identity_domain.clone(),
        dreamvm_etf::SelectedEtfTermBuildLimits::unlimited(),
        dreamvm_etf::DecodeLimits::default(),
    );
    loop {
        match session.resume(32 * 1024) {
            Progress::Pending { session: next, .. } => session = next,
            Progress::NeedEffect { request, .. } => {
                let resolution = match request.effect() {
                    Effect::Atom { atom, admission } => {
                        let accepted = match admission {
                            Admission::ExistingOnly | Admission::ActiveOnly => {
                                atom_table.existing(atom.as_str()).is_some()
                            }
                            Admission::Admit => atom_table.intern(atom.as_str()).is_ok(),
                        };
                        if accepted {
                            Resolution::Accepted
                        } else {
                            Resolution::Rejected
                        }
                    }
                    Effect::Export {
                        module,
                        function,
                        arity,
                        admission,
                    } => {
                        let accepted = if crate::process::is_builtin_atoms(module, function, *arity)
                        {
                            true
                        } else {
                            match admission {
                                Admission::ExistingOnly | Admission::ActiveOnly => export_lookup
                                    .is_some_and(|lookup| {
                                        lookup.is_etf_export_entry_active(module, function, *arity)
                                    }),
                                Admission::Admit => {
                                    if let Some(lookup) = export_lookup {
                                        lookup.stage_etf_export_entries(&[(
                                            module.clone(),
                                            function.clone(),
                                            *arity,
                                        )]);
                                    }
                                    true
                                }
                            }
                        };
                        if accepted {
                            Resolution::Accepted
                        } else {
                            Resolution::Rejected
                        }
                    }
                    Effect::RecoverMagic { .. } => Resolution::Recovered(None),
                };
                session = request.resolve(resolution).ok()?;
            }
            Progress::Ready { decoded, .. } => {
                return Some(decoded.into_parts());
            }
            Progress::Failed { .. } => return None,
        }
    }
}

/// Decode one Rustler callback ETF value into an immutable selected document.
#[doc(hidden)]
pub fn decode_nif_external_term_selected(
    data: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<(Arc<NifCallTermDocument>, usize)> {
    if data.first() != Some(&131) || data.get(1) == Some(&80) {
        return None;
    }
    let (recipe, prefix_len) =
        decode_selected_nif_etf_recipe(data, safe, atom_table, export_lookup, identity_domain)?;
    let document = build_nif_call_document(&recipe, atom_table)?;
    Some((document, prefix_len))
}

#[cfg(test)]
mod nif_export_tests;

#[cfg(test)]
mod selected_tests {
    #[test]
    fn encode_host_retention_keeps_original_allowance_after_slot_refill() {
        let receipt = SelectedEtfEncodeBudget::Active {
            initial: 100 * 32,
            remaining: 7 * 32,
            trap_reductions: 100,
        };
        let receipt = receipt.rejoin(4000).ok().expect("host retention rejoins");
        assert_eq!(receipt.parts(), (100 * 32, 7 * 32, 100));
        assert_eq!(receipt.completed_reductions(), 93);
    }

    #[test]
    fn encode_control_exhaustion_settles_work_and_keeps_only_fraction() {
        let receipt = SelectedEtfEncodeBudget::Active {
            initial: 100 * 32,
            remaining: 7 * 32 - 17,
            trap_reductions: 100,
        };
        let (settled, remainder) = receipt.rejoin(80).err().expect("control spent allowance");
        assert_eq!(settled, 93);
        assert_eq!(remainder.parts(), (17, 0, 0));
        let fresh = remainder.rejoin(4000).ok().expect("next actual invocation");
        assert_eq!(fresh.parts(), (4000 * 32, 4000 * 32 - 17, 4000));
        assert_eq!(fresh.completed_reductions(), 0);
    }

    #[test]
    fn encode_control_caps_future_work_without_rebilling_previous_work() {
        let receipt = SelectedEtfEncodeBudget::Active {
            initial: 100 * 32,
            remaining: 50 * 32,
            trap_reductions: 100,
        };
        let receipt = receipt
            .rejoin(80)
            .ok()
            .expect("control leaves useful budget");
        assert_eq!(receipt.parts(), (80 * 32, 30 * 32, 80));
        assert_eq!(receipt.completed_reductions(), 50);
        let receipt = receipt
            .rejoin(4000)
            .ok()
            .expect("physical handoff does not refill");
        assert_eq!(receipt.parts(), (80 * 32, 30 * 32, 80));
    }

    #[test]
    fn encode_compression_keeps_tiny_allowance_after_copy_refill_and_controls() {
        let receipt = SelectedEtfEncodeBudget::Active {
            initial: 7 * 32,
            remaining: 7 * 32 - 17,
            trap_reductions: 7,
        };
        let receipt = receipt.rejoin(4000).ok().unwrap();
        let (settled, receipt) = receipt.begin_compression(4000);
        assert_eq!(
            settled, 0,
            "the loop fraction does not become compression work"
        );
        let receipt = receipt.unwrap();
        assert_eq!(receipt.compression_allowance(), Some(7));
        assert_eq!(receipt.compression_byte_budget(1 << 20), Some(459));
        let receipt = receipt.rejoin(4000).ok().unwrap();
        assert_eq!(receipt.compression_allowance(), Some(7));
        assert_eq!(
            receipt.completed_reductions(),
            0,
            "the loop is already settled"
        );
        let receipt = receipt.rejoin(3).ok().unwrap();
        assert_eq!(receipt.compression_allowance(), Some(3));
        assert_eq!(receipt.compression_byte_budget(1 << 20), Some(197));
        assert_eq!(
            SelectedEtfEncodeBudget::compression_completed_reductions(100),
            1
        );
        let (settled, spent) = receipt.rejoin(0).err().unwrap();
        assert_eq!(settled, 0, "controls already pay their actual costs");
        let (_, fresh) = spent.begin_compression(4000);
        assert_eq!(fresh.unwrap().compression_allowance(), Some(4000));
    }

    #[test]
    fn encode_compression_real_pending_uses_original_cap_after_host_copy() {
        use dreamvm_etf::{SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishWork as Work};
        let options = dreamvm_etf::SelectedEtfEncodeOptions::new(
            dreamvm_etf::MinorVersion::V2,
            false,
            None,
            dreamvm_etf::SelectedEtfCompression::Level(6),
        )
        .unwrap();
        let mut stream = dreamvm_etf::SelectedEtfEncodeStream::new(options, usize::MAX);
        stream.push(Event::BeginString { byte_len: 65535 }).unwrap();
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let bytes = (0..65535)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect::<Vec<_>>();
        stream
            .push(Event::StringChunk(bytes.into_boxed_slice()))
            .unwrap();
        stream.push(Event::EndString).unwrap();
        let mut finish = stream.finish_in_place().unwrap();
        let mut receipt = SelectedEtfEncodeBudget::new(7);
        let mut copies = 0;
        while finish.work_kind() == Work::Copy {
            let (output, _) = finish.resume_in_place(1024).unwrap();
            assert!(output.is_none());
            receipt = receipt.rejoin(4000).ok().unwrap();
            copies += 1;
        }
        assert!(
            copies > 1,
            "actual host-only copy retention precedes compression"
        );
        let (settled, receipt) = receipt.begin_compression(4000);
        assert_eq!(settled, 0);
        let receipt = receipt.unwrap();
        let budget = receipt
            .compression_byte_budget(finish.compression_output_remaining())
            .unwrap();
        let (output, produced) = finish.resume_in_place(budget).unwrap();
        assert!(
            output.is_none(),
            "real output-budget exhaustion retains the compressor"
        );
        assert_eq!(produced, budget);
        assert_eq!(
            receipt.compression_allowance(),
            Some(7),
            "pending pays only the original invocation cap"
        );
        assert!(receipt.compression_allowance().unwrap() < 4000);
        let fresh = SelectedEtfEncodeBudget::Compression { remaining: 4000 };
        let (output, produced) = finish
            .resume_in_place(
                fresh
                    .compression_byte_budget(finish.compression_output_remaining())
                    .unwrap(),
            )
            .unwrap();
        assert!(output.is_some());
        assert_eq!(
            SelectedEtfEncodeBudget::compression_completed_reductions(produced),
            (produced * 4000 / (1 << 18)) as u32
        );
    }

    #[test]
    fn encode_zero_actual_budget_keeps_fraction_without_raw_work() {
        let receipt = SelectedEtfEncodeBudget::Active {
            initial: 100 * 32,
            remaining: 100 * 32 - 13,
            trap_reductions: 100,
        };
        let (settled, remainder) = receipt
            .rejoin(0)
            .err()
            .expect("actual invocation exhausted");
        assert_eq!(settled, 0);
        assert_eq!(remainder.parts(), (13, 0, 0));
    }

    use super::*;
    use dreamvm_atom_table::AtomTable;
    use erly_symbols::{Atom, Pid as ErlPid};

    fn deep_unary_tuple_etf(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(1 + depth * 2 + leaf.len());
        bytes.push(131);
        for _ in 0..depth {
            bytes.extend_from_slice(&[104, 1]);
        }
        bytes.extend_from_slice(leaf);
        bytes
    }

    #[test]
    fn selected_nif_binary_root_has_no_default_size_ceiling() {
        let size = 32 * 1024 * 1024 + 1;
        let mut bytes = vec![131, 109];
        bytes.extend_from_slice(&(size as u32).to_be_bytes());
        bytes.resize(size + 6, 0x5a);
        let used = bytes.len();
        bytes.extend_from_slice(&[0xde, 0xad]);
        let domain = VmIdentityDomain::new();
        let atoms = AtomTable::default();
        for safe in [false, true] {
            let (document, actual_used) =
                decode_nif_external_term_selected(&bytes, safe, &atoms, None, &domain).unwrap();
            assert_eq!(actual_used, used);
            assert_eq!(document.binary_bytes(), Some(&bytes[6..used]));
        }
    }

    #[test]
    fn selected_nif_binary_roots_preserve_prefix_and_nested_admission() {
        let domain = VmIdentityDomain::new();
        for safe in [false, true] {
            let atoms = AtomTable::default();
            for payload in [vec![], vec![0, 131, 109, 255]] {
                let mut bytes =
                    erly_etf::encode_with_prefix(&erly_etf::Term::Binary(payload.clone()));
                let used = bytes.len();
                bytes.extend([255; 4096]);
                let (document, actual_used) =
                    decode_nif_external_term_selected(&bytes, safe, &atoms, None, &domain).unwrap();
                assert_eq!(actual_used, used);
                assert_eq!(document.binary_bytes(), Some(payload.as_slice()));
            }
            for bytes in [&[131, 109, 0, 0, 0, 1][..], &[131, 109, 2, 0, 0, 0][..]] {
                assert!(
                    decode_nif_external_term_selected(bytes, safe, &atoms, None, &domain).is_none()
                );
            }
        }
        let atoms = AtomTable::default();
        let name = "nif_binary_root_nested_admission";
        let bytes = erly_etf::encode_with_prefix(&erly_etf::Term::Tuple(vec![
            erly_etf::Term::Binary(vec![7]),
            erly_etf::Term::Atom(Atom::known(name)),
        ]));
        assert!(decode_nif_external_term_selected(&bytes, true, &atoms, None, &domain).is_none());
        assert!(atoms.existing(name).is_none());
        assert!(
            decode_nif_external_term_selected(
                &bytes[..bytes.len() - 1],
                false,
                &atoms,
                None,
                &domain
            )
            .is_none()
        );
        assert!(atoms.existing(name).is_none());
        assert!(decode_nif_external_term_selected(&bytes, false, &atoms, None, &domain).is_some());
        assert!(atoms.existing(name).is_some());
    }

    #[test]
    fn selected_nif_document_conversion_is_iterative_and_normalizes_new_fun_creator() {
        const DEPTH: usize = 20_000;
        let valid = deep_unary_tuple_etf(DEPTH, &[97, 7]);
        std::thread::Builder::new()
            .name("deep-selected-nif-etf".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let atoms = AtomTable::default();
                let domain = VmIdentityDomain::new();
                let (document, used) =
                    decode_nif_external_term_selected(&valid, false, &atoms, None, &domain)
                        .expect("selected Rustler decode has no semantic depth ceiling");
                assert_eq!(used, valid.len());
                assert_eq!(document.tuple_arity(), Some(1));
            })
            .unwrap()
            .join()
            .unwrap();

        let domain = VmIdentityDomain::new();
        let creator = ErlPid::new(Atom::known("creator@callback.test"), 37, 41, 3);
        let expected = domain
            .mint_pid(0, 0)
            .expect("the receiving VM has an init pid");
        let encoded = erly_etf::encode_with_prefix(&erly_etf::Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 1,
            uniq: [7; 16],
            index: 11,
            module: Atom::known("callback_fun"),
            old_index: 13,
            old_uniq: 17,
            pid: creator,
            free_vars: Vec::new(),
        }));
        let atoms = AtomTable::default();
        let (document, used) =
            decode_nif_external_term_selected(&encoded, false, &atoms, None, &domain)
                .expect("selected Rustler decode accepts a valid NEW_FUN_EXT");
        assert_eq!(used, encoded.len());
        let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
            panic!("ETF input produces a bounded callback document")
        };
        let TermNodeKind::Fun(header) = document.kind(*node).expect("fun root") else {
            panic!("NEW_FUN_EXT produces a fun node")
        };
        assert_eq!(header.creator.as_ref(), Some(&expected));
        assert_eq!(header.module.as_str(), "callback_fun");
        assert_eq!(header.function.as_str(), "callback_fun");
        assert_eq!(header.arity, 1);
        assert_eq!(header.fun_label, u32::MAX);
        assert_eq!(header.index, 11);
        assert_eq!(header.old_index, 13);
        assert_eq!(header.old_uniq, 17);
        assert_eq!(header.new_uniq, Some([7; 16]));
        assert_eq!(header.env_len, 0);

        // OTP accepts the complete 32-bit id of a foreign NEW_PID_EXT.
        // Its internal-pid width limit applies only to this VM's own node.
        let wide_creator = ErlPid::new(Atom::known("creator@callback.test"), 1 << 28, 0, 3);
        let creator_wire = erly_etf::encode_with_prefix(&erly_etf::Term::Pid(wide_creator.clone()));
        let wide = erly_etf::encode_with_prefix(&erly_etf::Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 0,
            uniq: [9; 16],
            index: 1,
            module: Atom::known("callback_fun"),
            old_index: 2,
            old_uniq: 3,
            pid: wide_creator,
            free_vars: Vec::new(),
        }));
        let (wide_document, used) =
            decode_nif_external_term_selected(&wide, false, &atoms, None, &domain)
                .expect("pinned OTP accepts a wide foreign creator before init-pid normalization");
        assert_eq!(used, wide.len());
        let NifCallTermDocument::Bounded { document, node } = wide_document.as_ref() else {
            panic!("ETF input produces a bounded callback document")
        };
        let TermNodeKind::Fun(header) = document.kind(*node).expect("wide-creator fun root") else {
            panic!("NEW_FUN_EXT produces a fun node")
        };
        assert_eq!(header.creator.as_ref(), Some(&expected));

        // Replace the actual creator's NEW_PID_EXT tag with NIL_EXT. OTP
        // rejects this non-pid child, even though it normalizes valid creators.
        let creator_start = wide.len() - (creator_wire.len() - 1);
        assert_eq!(wide[creator_start], 88);
        let mut malformed = wide;
        malformed[creator_start] = 106;
        assert!(
            decode_nif_external_term_selected(&malformed, false, &atoms, None, &domain).is_none(),
            "an invalid wire creator must fail before init-pid normalization"
        );
        let first = Atom::known("callback_record_first");
        let second = Atom::known("callback_record_second");
        let second_index = atoms.intern(second.as_str()).unwrap().index();
        let first_index = atoms.intern(first.as_str()).unwrap().index();
        let record = erly_etf::Term::native_record(erly_etf::NativeRecord {
            module: Atom::known("callback_record_module"),
            name: Atom::known("callback_record"),
            is_exported: true,
            fields: vec![
                (first, erly_etf::Term::Integer(7)),
                (
                    second,
                    erly_etf::Term::native_record(erly_etf::NativeRecord {
                        module: Atom::known("callback_record_module"),
                        name: Atom::known("callback_inner_record"),
                        is_exported: false,
                        fields: vec![(Atom::known("inner"), erly_etf::Term::Integer(11))],
                    }),
                ),
            ],
        });
        let encoded = erly_etf::encode_with_prefix(&record);
        let (document, used) =
            decode_nif_external_term_selected(&encoded, false, &atoms, None, &domain).unwrap();
        assert_eq!(used, encoded.len());
        let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
            panic!("decoded record document");
        };
        assert!(first_index > second_index);
        assert_eq!(
            document.native_record_atom_indices(*node),
            Some((
                [first_index, second_index].as_slice(),
                [first_index, second_index].as_slice()
            ))
        );
        assert_eq!(
            document.kind(document.child_at(*node, 0).unwrap()),
            Some(&TermNodeKind::Small(7))
        );
        let inner = document.child_at(*node, 1).unwrap();
        let inner_index = atoms.existing("inner").unwrap().index();
        assert_eq!(
            document.native_record_atom_indices(inner),
            Some(([inner_index].as_slice(), [inner_index].as_slice()))
        );
        assert_eq!(
            document.kind(document.child_at(inner, 0).unwrap()),
            Some(&TermNodeKind::Small(11))
        );
    }
}

#[cfg(test)]
mod nif_decode_perf;
