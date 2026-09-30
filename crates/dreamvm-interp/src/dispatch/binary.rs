//! Binary opcode construction and scalar OTP sizing rules.
//!
//! Selected matching uses destination-owned match contexts and deferred exact
//! register writes. This module prepares and finishes selected writable binary
//! construction under the caller's rooted holder. Sizing and value validation
//! precede append publication; later failures retain OTP's append boundary.
//!
//! OTP authority: `erl_bits.c` and `beam/emu/ops.tab`.

use dreamvm_ir::{BsConstructSegment, BsFieldFlags, Label, Operand};
use dreamvm_term::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    OtpUtfSizingRole, OwnedBitstringBytes, RegionSetBinarySizeInteger, RegionSetNumber,
    RegionSetTermRef, RegionSetWritableAppendMode, SelectedBinaryBuilderReservationFailure,
};
use crate::{ProcessImpl, SchedulingPolicy, resolve_label};

#[cfg(feature = "test-observability")]
use std::cell::Cell;

/// Exact caller-thread counters for one focused `bs_match` measurement.
///
/// This surface exists only with `test-observability`. Normal builds compile
/// out both the storage and every recording call on the binary-match hot path.
#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BsMatchObservability {
    /// Interpreter or native-shim `bs_match` dispatch entries.
    pub match_attempts: u64,
    /// Entries into the shared command-semantics helper.
    pub helper_core_entries: u64,
    /// Attempts that projected a uniquely owned context for in-place work.
    pub unique_projections: u64,
    /// Attempts that cloned a shared context before running the helper.
    pub shared_fallbacks: u64,
    /// Successful helpers whose advanced cursor became observable.
    pub cursor_commits: u64,
    /// Mismatching helpers that restored the saved cursor.
    pub mismatch_rollbacks: u64,
}

/// One focused binary-match event recorded by interpreter or JIT dispatch.
#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BsMatchObservabilityEvent {
    /// A `bs_match` handler or native shim was entered.
    MatchAttempt,
    /// The shared command helper was entered.
    HelperCoreEntry,
    /// A unique context was projected for in-place mutation.
    UniqueProjection,
    /// A shared context required the clone-and-commit fallback.
    SharedFallback,
    /// A successful command list committed its advanced cursor.
    CursorCommit,
    /// A command mismatch restored the saved cursor.
    MismatchRollback,
}

#[cfg(feature = "test-observability")]
struct BsMatchObservabilityCells {
    match_attempts: Cell<u64>,
    helper_core_entries: Cell<u64>,
    unique_projections: Cell<u64>,
    shared_fallbacks: Cell<u64>,
    cursor_commits: Cell<u64>,
    mismatch_rollbacks: Cell<u64>,
}

#[cfg(feature = "test-observability")]
thread_local! {
    static BS_MATCH_OBSERVABILITY: BsMatchObservabilityCells =
        const { BsMatchObservabilityCells {
            match_attempts: Cell::new(0),
            helper_core_entries: Cell::new(0),
            unique_projections: Cell::new(0),
            shared_fallbacks: Cell::new(0),
            cursor_commits: Cell::new(0),
            mismatch_rollbacks: Cell::new(0),
        } };
}

/// Record one caller-thread event for the focused binary-match probe.
///
/// The JIT shim calls this same surface so interpreter and native execution
/// use one event vocabulary. It is absent when `test-observability` is off.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[inline]
pub fn record_bs_match_observability(event: BsMatchObservabilityEvent) {
    BS_MATCH_OBSERVABILITY.with(|counters| {
        let counter = match event {
            BsMatchObservabilityEvent::MatchAttempt => &counters.match_attempts,
            BsMatchObservabilityEvent::HelperCoreEntry => &counters.helper_core_entries,
            BsMatchObservabilityEvent::UniqueProjection => &counters.unique_projections,
            BsMatchObservabilityEvent::SharedFallback => &counters.shared_fallbacks,
            BsMatchObservabilityEvent::CursorCommit => &counters.cursor_commits,
            BsMatchObservabilityEvent::MismatchRollback => &counters.mismatch_rollbacks,
        };
        counter.set(counter.get().wrapping_add(1));
    });
}

/// Read the focused binary-match counters for the calling thread.
#[cfg(feature = "test-observability")]
#[inline]
pub fn bs_match_observability_snapshot() -> BsMatchObservability {
    BS_MATCH_OBSERVABILITY.with(|counters| BsMatchObservability {
        match_attempts: counters.match_attempts.get(),
        helper_core_entries: counters.helper_core_entries.get(),
        unique_projections: counters.unique_projections.get(),
        shared_fallbacks: counters.shared_fallbacks.get(),
        cursor_commits: counters.cursor_commits.get(),
        mismatch_rollbacks: counters.mismatch_rollbacks.get(),
    })
}

/// Reset the focused binary-match counters for the calling thread.
#[cfg(feature = "test-observability")]
#[inline]
pub fn reset_bs_match_observability() {
    BS_MATCH_OBSERVABILITY.with(|counters| {
        counters.match_attempts.set(0);
        counters.helper_core_entries.set(0);
        counters.unique_projections.set(0);
        counters.shared_fallbacks.set(0);
        counters.cursor_commits.set(0);
        counters.mismatch_rollbacks.set(0);
    });
}


/// Map `dreamvm_ir::BsFieldFlags` onto the construction-side
/// `dreamvm_term::BuildFlags` (drops `signed`, which does not affect layout).
fn build_flags(f: BsFieldFlags) -> BuildFlags {
    BuildFlags {
        little: f.little,
        native: f.native,
    }
}


/// Resolve a fixed combined-command field width without truncation.
///
/// Lowered BEAM commands have already passed this bound. The checked runtime
/// path also keeps hand-built IR and decoded internal artifacts from turning
/// an impossible positive field into a debug panic or a wrapped release read.
fn fixed_bs_match_field_bits(size: u64, unit: u32) -> Option<usize> {
    usize::try_from(u128::from(size) * u128::from(unit)).ok()
}


/// Frozen OTP ptab geometry used only by the UTF-16 sizing pass.
///
/// OTP's JIT compares an unvalidated UTF-16 operand's unsigned `Eterm` word
/// while it sizes the whole construction. Internal pid and port immediates
/// therefore depend on the configured process and port table geometry. The
/// dispatcher snapshots both limits before entering the opcode so this helper
/// never reaches back into scheduler authority during construction. UTF-8 is
/// different: the JIT validates its operand during sizing and can fail before
/// the leading append takes effect.
#[derive(Clone, Copy)]
pub(crate) struct OtpUtfSizingContext {
    process: OtpPtabSizingGeometry,
    port: OtpPtabSizingGeometry,
}

impl OtpUtfSizingContext {
    pub(crate) fn from_limits(process_limit: u32, port_limit: u32) -> Self {
        Self {
            process: OtpPtabSizingGeometry::new(process_limit),
            port: OtpPtabSizingGeometry::new(port_limit),
        }
    }

    pub(crate) fn otp_defaults() -> Self {
        Self::from_limits(
            dreamvm_process::ProcessTable::DEFAULT_MAX_PROCESSES,
            dreamvm_port::PortTable::DEFAULT_MAX_PORTS,
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_small_word(self, value: i64) -> u64 {
        if (OTP_SMALL_MIN..=OTP_SMALL_MAX).contains(&value) {
            otp_small_word(value)
        } else {
            u64::MAX
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_atom_word(self, index: u32) -> u64 {
        (u64::from(index) << 6) | 0x0b
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_pid_data_word(self, id: u32, serial: u32) -> u64 {
        self.process
            .word((u64::from(serial) << 28) | u64::from(id), 0x03)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_port_data_word(self, id: u64) -> u64 {
        self.port.word(id, 0x07)
    }
}

const OTP_SMALL_MIN: i64 = -(1_i64 << 59);
const OTP_SMALL_MAX: i64 = (1_i64 << 59) - 1;

/// OTP's 64-bit `ErtsPTab` cache-line permutation for one configured table.
#[derive(Clone, Copy)]
struct OtpPtabSizingGeometry {
    bits: u32,
}

impl OtpPtabSizingGeometry {
    const MAX_SIZE: u32 = 1 << 27;
    const DATA_MASK: u64 = (1_u64 << 60) - 1;

    fn new(configured_limit: u32) -> Self {
        let normalized = configured_limit
            .max(8)
            .checked_next_power_of_two()
            .unwrap_or(Self::MAX_SIZE)
            .min(Self::MAX_SIZE);
        Self {
            bits: normalized.ilog2(),
        }
    }

    fn word(self, data: u64, tag: u64) -> u64 {
        // Pinned OTP 29 is 64-bit with 64-byte cache lines and 8-byte atomic
        // table entries. Eight indices occupy one cache line, so ptab_init
        // rotates the configured-width low field by three bits.
        let data = data & Self::DATA_MASK;
        let cache_line_index_bits = self.bits - 3;
        let cache_line_mask = (1_u64 << cache_line_index_bits) - 1;
        let index_mask = (1_u64 << self.bits) - 1;
        let physical_index =
            ((data & cache_line_mask) << 3) | ((data >> cache_line_index_bits) & 0x07);
        let physical_data = (data & !index_mask) | physical_index;
        (physical_data << 4) | tag
    }
}


/// How many bits of bitstring payload one reduction buys.
///
/// OTP's `ERL_BITS_PER_REDUCTION` (`erts/emulator/beam/erl_bits.h`): 8 KiB of
/// bits, i.e. 1 KiB of data per reduction. Every OTP path that copies
/// bitstring payload during construction charges at exactly this rate. The
/// `erts_bs_put_binary`, `erts_bs_put_binary_all`, and copying append paths
/// `erts_bs_append_checked` / `erts_bs_private_append_checked` all end in
/// `BUMP_REDS(p, bits / ERL_BITS_PER_REDUCTION)`.
const BITS_PER_REDUCTION: u64 = 8 * 1024;

/// The accumulator allocation `bs_init_writable` takes when its size operand is
/// not a usable hint. OTP's `erts_bs_init_writable` starts from `Uint bin_size
/// = 1024` and only overrides it for a non-negative small.
const DEFAULT_WRITABLE_BYTES: usize = 1024;

/// Select the initial accumulator allocation from OTP's exact small-integer
/// domain.
///
/// DREAM can encode one more magnitude bit directly than OTP. Values in that
/// wider immediate-only band are boxed integers on OTP and therefore take the
/// 1024-byte fallback rather than becoming an allocation hint.
#[must_use]
pub(crate) const fn writable_initial_capacity(small: Option<i64>) -> usize {
    match small {
        Some(value) if value >= 0 && value <= OTP_SMALL_MAX => value as usize,
        _ => DEFAULT_WRITABLE_BYTES,
    }
}

/// Whether a byte hint fits the selected and raw binary construction bound.
#[must_use]
pub(crate) fn writable_initial_capacity_within_system_limit(capacity: usize) -> bool {
    u64::try_from(capacity)
        .ok()
        .and_then(|bytes| bytes.checked_mul(8))
        .is_some_and(BinaryBuilder::bit_capacity_within_system_limit)
}

#[cfg(test)]
mod writable_initial_capacity_tests {
    use super::{
        DEFAULT_WRITABLE_BYTES, OTP_SMALL_MAX, writable_initial_capacity,
        writable_initial_capacity_within_system_limit,
    };

    #[test]
    fn accepts_only_nonnegative_otp_i60_hints() {
        assert_eq!(writable_initial_capacity(Some(0)), 0);
        assert_eq!(
            writable_initial_capacity(Some(OTP_SMALL_MAX)),
            usize::try_from(OTP_SMALL_MAX).expect("OTP small max fits usize")
        );
        assert_eq!(writable_initial_capacity(Some(-1)), DEFAULT_WRITABLE_BYTES);
        assert_eq!(
            writable_initial_capacity(Some(OTP_SMALL_MAX + 1)),
            DEFAULT_WRITABLE_BYTES
        );
        assert_eq!(writable_initial_capacity(None), DEFAULT_WRITABLE_BYTES);
        assert!(writable_initial_capacity_within_system_limit(
            DEFAULT_WRITABLE_BYTES
        ));
        assert!(!writable_initial_capacity_within_system_limit(
            (1_usize << 45) + 1
        ));
    }
}

/// Charge a `bs_create_bin` for the bitstring payload it copied.
///
/// Without this a process could copy an unbounded number of megabytes inside a
/// single reduction and never yield: `<<Big/binary, Big/binary>>` cost one
/// reduction regardless of how large `Big` was, so a process building large
/// binaries held its scheduler far past its slot. That is a scheduling-fairness
/// defect as much as a parity one, and `bs_construct_SUITE:reductions` is the
/// upstream assertion that pins it (it demands at least 2000 reductions for a
/// 2 MB copy; DREAM charged 14 for the whole four-copy battery).
///
/// Only payload copied OUT OF a bitstring source is charged, matching OTP:
/// integer, float, string, and utf segments have no `BUMP_REDS` in
/// `erl_bits.c`, and neither does a `private_append` that merely re-seeds the
/// accumulator without moving its bytes.
pub(crate) fn charge_selected_writable_copy_reductions<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    copied_bits: u64,
) {
    let reds = copied_bits / BITS_PER_REDUCTION;
    if reds > 0 {
        process.charge_reductions(u32::try_from(reds).unwrap_or(u32::MAX));
    }
}


const fn otp_small_word(value: i64) -> u64 {
    ((value as u64) << 4) | 0x0f
}


const fn otp_utf16_sizing_bytes(word: u64) -> usize {
    if word < otp_small_word(0x1_0000) {
        2
    } else {
        4
    }
}


#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedWritableTermRef<'term> {
    Resident(RegionSetTermRef<'term>),
    Activated(dreamvm_term::ActivatedModuleLiteralTermRef<'term>),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedWritableTermRef<'_> {
    fn number(
        &self,
    ) -> Result<Option<RegionSetNumber>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.as_number(),
            Self::Activated(term) => term.as_number(),
        }
    }

    fn bitstring_bit_len(
        &self,
    ) -> Result<Option<u64>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.bitstring_bit_len(),
            Self::Activated(term) => term.bitstring_bit_len(),
        }
    }

    fn small(&self) -> Result<Option<i64>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => Ok(term.as_small()),
            Self::Activated(term) => term.as_small(),
        }
    }

    fn otp_utf_sizing_role(
        &self,
    ) -> Result<OtpUtfSizingRole, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.otp_utf_sizing_role(),
            Self::Activated(term) => term.otp_utf_sizing_role(),
        }
    }

    fn resident_atom_index(&self) -> Option<u32> {
        match self {
            Self::Resident(term) => term.atom_registry_index(),
            Self::Activated(_) => None,
        }
    }

    fn push_bitstring_into(
        &self,
        builder: &mut BinaryBuilder,
        size_bits: Option<usize>,
        unit: u32,
    ) -> Result<Result<u64, BuildError>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.push_bitstring_into(builder, size_bits, unit),
            Self::Activated(term) => term.push_bitstring_into(builder, size_bits, unit),
        }
    }

    fn push_integer_into(
        &self,
        builder: &mut BinaryBuilder,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.push_integer_into(builder, bits, flags),
            Self::Activated(term) => term.push_integer_into(builder, bits, flags),
        }
    }

    fn push_float_into(
        &self,
        builder: &mut BinaryBuilder,
        bits: usize,
        flags: BuildFlags,
    ) -> Result<Result<(), BuildError>, dreamvm_term::RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => term.push_float_into(builder, bits, flags),
            Self::Activated(term) => term.push_float_into(builder, bits, flags),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_projection_failure(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> crate::WritableConstructionSettlementFailure {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            crate::WritableConstructionSettlementFailure::Allocation
        }
        _ => crate::WritableConstructionSettlementFailure::HeapInstall,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn with_selected_writable_operand<R>(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    read: impl for<'term> FnOnce(
        SelectedWritableTermRef<'term>,
    ) -> Result<R, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<R, crate::WritableConstructionSettlementFailure> {
    let locus = holder
        .operands
        .get(operand_index)
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    match (locus, coordinate) {
        (crate::ResidentWritableOperandLocus::Resident(root_ordinal), Operand::Register(_)) => {
            let word = holder
                .roots
                .get(*root_ordinal)
                .copied()
                .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
            let mut output = None;
            let mut read = Some(read);
            terms
                .with_term_ref(word, &mut |term| {
                    let read = read
                        .take()
                        .expect("one resident operand invokes one lexical projection");
                    output = Some(read(SelectedWritableTermRef::Resident(term)));
                })
                .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)?;
            output
                .ok_or(crate::WritableConstructionSettlementFailure::HeapInstall)?
                .map_err(selected_projection_failure)
        }
        (crate::ResidentWritableOperandLocus::Activated, Operand::Literal(value)) => holder
            .owner
            .activated_module()
            .operand(value)
            .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)?
            .with_term_ref(|term| read(SelectedWritableTermRef::Activated(term)))
            .map_err(selected_projection_failure)?
            .map_err(selected_projection_failure),
        _ => Err(crate::WritableConstructionSettlementFailure::StaleRequest),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_number(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<RegionSetNumber>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.number()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_activated_bitstring(
    holder: &crate::ResidentWritableConstructionHolder,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<OwnedBitstringBytes>, crate::WritableConstructionSettlementFailure> {
    let Some(crate::ResidentWritableOperandLocus::Activated) = holder.operands.get(operand_index)
    else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    let Operand::Literal(value) = coordinate else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    holder
        .owner
        .activated_module()
        .operand(value)
        .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)?
        .with_term_ref(|term| term.owned_bitstring_bytes())
        .map_err(selected_projection_failure)?
        .map_err(selected_projection_failure)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_bitstring_bit_len(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<u64>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.bitstring_bit_len()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_push_bitstring(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    builder: &mut BinaryBuilder,
    size_bits: Option<usize>,
    unit: u32,
) -> Result<Result<u64, BuildError>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.push_bitstring_into(builder, size_bits, unit)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_push_integer(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    builder: &mut BinaryBuilder,
    bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.push_integer_into(builder, bits, flags)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_push_float(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    builder: &mut BinaryBuilder,
    bits: usize,
    flags: BuildFlags,
) -> Result<Result<(), BuildError>, crate::WritableConstructionSettlementFailure> {
    if !matches!(bits, 16 | 32 | 64) {
        return Ok(Err(BuildError::Badarg(ValueFail::Invalid)));
    }
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.push_float_into(builder, bits, flags)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_small(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
) -> Result<Option<i64>, crate::WritableConstructionSettlementFailure> {
    with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.small()
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_utf16_word(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    sizing: OtpUtfSizingContext,
) -> Result<u64, crate::WritableConstructionSettlementFailure> {
    if let (Some(crate::ResidentWritableOperandLocus::Activated), Operand::Literal(value)) =
        (holder.operands.get(operand_index), coordinate)
        && let dreamvm_ir::ModuleValue::Atom(index) = value.as_ref()
    {
        return Ok(sizing.selected_atom_word(holder.owner.atom(*index).index()));
    }
    let atom_index =
        with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
            Ok(term.resident_atom_index())
        })?;
    if let Some(index) = atom_index {
        return Ok(sizing.selected_atom_word(index));
    }
    let role = with_selected_writable_operand(holder, terms, operand_index, coordinate, |term| {
        term.otp_utf_sizing_role()
    })?;
    Ok(match role {
        OtpUtfSizingRole::Small(value) => sizing.selected_small_word(value),
        OtpUtfSizingRole::Atom(_) => {
            return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
        }
        OtpUtfSizingRole::Nil => 0x3b,
        OtpUtfSizingRole::InternalPid { id, serial } => sizing.selected_pid_data_word(id, serial),
        OtpUtfSizingRole::InternalPort { id } => sizing.selected_port_data_word(id),
        OtpUtfSizingRole::High => u64::MAX,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_failure(
    segment: usize,
    type_atom: &'static str,
    error_atom: &'static str,
    offender: crate::ResidentWritableFailureOffender,
    system_limit: bool,
) -> crate::ResidentWritableBuildFailure {
    crate::ResidentWritableBuildFailure {
        segment,
        type_atom,
        error_atom,
        offender,
        system_limit,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_size_bits(
    holder: &crate::ResidentWritableConstructionHolder,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    operand_index: usize,
    coordinate: &Operand,
    unit: u32,
    segment: usize,
    type_atom: &'static str,
) -> Result<
    Result<usize, crate::ResidentWritableBuildFailure>,
    crate::WritableConstructionSettlementFailure,
> {
    let Some(number) = selected_writable_number(holder, terms, operand_index, coordinate)? else {
        return Ok(Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            false,
        )));
    };
    let magnitude = match number.binary_size_integer() {
        RegionSetBinarySizeInteger::Nonnegative(value)
            if value <= u64::try_from(OTP_SMALL_MAX).expect("OTP small max is positive") =>
        {
            value
        }
        RegionSetBinarySizeInteger::Nonnegative(_)
        | RegionSetBinarySizeInteger::PositiveOverflow => {
            return Ok(Err(selected_writable_failure(
                segment,
                type_atom,
                "size",
                crate::ResidentWritableFailureOffender::Operand(operand_index),
                true,
            )));
        }
        RegionSetBinarySizeInteger::Negative | RegionSetBinarySizeInteger::NotInteger => {
            return Ok(Err(selected_writable_failure(
                segment,
                type_atom,
                "size",
                crate::ResidentWritableFailureOffender::Operand(operand_index),
                false,
            )));
        }
    };
    let Some(bits) = magnitude.checked_mul(u64::from(unit)) else {
        return Ok(Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            true,
        )));
    };
    if bits >> 63 != 0 {
        return Ok(Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            true,
        )));
    }
    Ok(match usize::try_from(bits) {
        Ok(bits) => Ok(bits),
        Err(_) => Err(selected_writable_failure(
            segment,
            type_atom,
            "size",
            crate::ResidentWritableFailureOffender::Operand(operand_index),
            true,
        )),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_build_failure(
    segment: usize,
    type_atom: &'static str,
    offender: crate::ResidentWritableFailureOffender,
    error: BuildError,
) -> crate::ResidentWritableBuildFailure {
    match error {
        BuildError::Badarg(value) => {
            selected_writable_failure(segment, type_atom, value_fail_atom(value), offender, false)
        }
        BuildError::SystemLimit => {
            selected_writable_failure(segment, type_atom, "size", offender, true)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_writable_zero_payload(
    bits: usize,
) -> Result<OwnedBitstringBytes, crate::WritableConstructionSettlementFailure> {
    let byte_len = bits.div_ceil(8);
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?;
    if bytes.capacity() != byte_len {
        return Err(crate::WritableConstructionSettlementFailure::Allocation);
    }
    bytes.resize(byte_len, 0);
    OwnedBitstringBytes::try_from_vec(
        bytes,
        u64::try_from(bits)
            .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
    )
    .map_err(|_| crate::WritableConstructionSettlementFailure::HeapInstall)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn prepare_selected_writable_construction<P: crate::SchedulingPolicy>(
    process: &mut crate::ProcessImpl<P>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &crate::WritableConstructionSettlementRequest,
) -> Result<crate::WritableConstructionPreparation, crate::WritableConstructionSettlementFailure> {
    let holder = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    if holder.generation != request.generation
        || holder.resume_ip != request.resume_ip
        || holder.live != request.live
        || process.ip != request.resume_ip
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    if matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::SizedReady {
            placeholder: Some(_),
            ..
        }
    ) {
        return Ok(crate::WritableConstructionPreparation::Ready);
    }
    if matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::PreAppendFailure { .. }
    ) {
        return Ok(crate::WritableConstructionPreparation::SemanticFailure);
    }
    if !matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::Admitted
    ) {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    let dreamvm_ir::Instruction::BsCreateBin {
        fail,
        live,
        dst,
        segments,
        ..
    } = holder
        .owner
        .module()
        .instructions
        .get(holder.resume_ip)
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
    else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    if *fail != holder.fail
        || usize::try_from(*live).ok() != Some(holder.live)
        || *dst != holder.destination
        || !process.prepared_operand_destination_matches(*dst, holder.dst)
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }

    let (append, rest) = match segments.first() {
        Some(first @ BsConstructSegment::Append { .. }) => (Some(first), &segments[1..]),
        _ => (None, segments.as_slice()),
    };
    if rest
        .iter()
        .any(|segment| matches!(segment, BsConstructSegment::Append { .. }))
    {
        return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
    }

    let mut operand_index = usize::from(append.is_some());
    let mut total_bits = 0usize;
    let mut resolved_bits = Vec::new();
    resolved_bits
        .try_reserve_exact(segments.len())
        .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?;
    if append.is_some() {
        resolved_bits.push(None);
    }
    let mut reserve_failure = selected_writable_failure(
        0,
        "binary",
        "size",
        crate::ResidentWritableFailureOffender::ResolvedSmall(0),
        true,
    );
    let mut append_source_bits = 0u64;
    let mut append_source_root = None;
    let mut activated_append_source = None;
    let mut append_mode = RegionSetWritableAppendMode::Checked;
    for segment in rest {
        let type_atom = segment_type_atom(segment);
        let segment_number = segment.seg() as usize;
        let (bits, offender) = match segment {
            BsConstructSegment::Integer { size, unit, .. }
            | BsConstructSegment::Float { size, unit, .. }
            | BsConstructSegment::Binary {
                size: Some(size),
                unit,
                ..
            } => {
                let size_index = operand_index;
                let bits = match selected_writable_size_bits(
                    holder,
                    terms,
                    size_index,
                    size,
                    *unit,
                    segment_number,
                    type_atom,
                )? {
                    Ok(bits) => bits,
                    Err(failure) => {
                        process
                            .resident_writable_construction
                            .as_mut()
                            .expect("validated writable holder remains present")
                            .stage =
                            crate::ResidentWritableConstructionStage::PreAppendFailure { failure };
                        return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                    }
                };
                (
                    bits,
                    crate::ResidentWritableFailureOffender::Operand(size_index),
                )
            }
            BsConstructSegment::Binary {
                size: None, value, ..
            } => {
                let value_index = operand_index;
                let Some(bit_len) =
                    selected_writable_bitstring_bit_len(holder, terms, value_index, value)?
                else {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                };
                (
                    usize::try_from(bit_len)
                        .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::Utf8 { value, .. } => {
                let value_index = operand_index;
                let Some(value) = selected_writable_small(holder, terms, value_index, value)?
                else {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                };
                let bytes = if (0..0x80).contains(&value) {
                    Some(1)
                } else if (0x80..0x800).contains(&value) {
                    Some(2)
                } else if (0x800..0x1_0000).contains(&value) && !(0xd800..=0xdfff).contains(&value)
                {
                    Some(3)
                } else if (0x1_0000..=0x10_ffff).contains(&value) {
                    Some(4)
                } else {
                    None
                };
                let Some(bytes) = bytes else {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                };
                (
                    bytes * 8,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::Utf16 { value, .. } => {
                let value_index = operand_index;
                let word = selected_writable_utf16_word(
                    holder,
                    terms,
                    value_index,
                    value,
                    holder.utf_sizing,
                )?;
                (
                    otp_utf16_sizing_bytes(word) * 8,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::Utf32 { value, .. } => {
                let value_index = operand_index;
                let valid = selected_writable_small(holder, terms, value_index, value)?
                    .is_some_and(|value| {
                        (0..=0x10_ffff).contains(&value) && !(0xd800..=0xdfff).contains(&value)
                    });
                if !valid {
                    process
                        .resident_writable_construction
                        .as_mut()
                        .expect("validated writable holder remains present")
                        .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                        failure: selected_writable_failure(
                            segment_number,
                            type_atom,
                            "type",
                            crate::ResidentWritableFailureOffender::Operand(value_index),
                            false,
                        ),
                    };
                    return Ok(crate::WritableConstructionPreparation::SemanticFailure);
                }
                (
                    32,
                    crate::ResidentWritableFailureOffender::Operand(value_index),
                )
            }
            BsConstructSegment::String { bytes, .. } => (
                bytes
                    .len()
                    .checked_mul(8)
                    .ok_or(crate::WritableConstructionSettlementFailure::Allocation)?,
                crate::ResidentWritableFailureOffender::ResolvedSmall(
                    i64::try_from(bytes.len()).unwrap_or(i64::MAX),
                ),
            ),
            BsConstructSegment::Append { .. } => unreachable!(),
        };
        total_bits = match total_bits.checked_add(bits) {
            Some(total) => total,
            None => {
                process
                    .resident_writable_construction
                    .as_mut()
                    .expect("validated writable holder remains present")
                    .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                    failure: selected_writable_failure(
                        segment_number,
                        type_atom,
                        "size",
                        offender,
                        true,
                    ),
                };
                return Ok(crate::WritableConstructionPreparation::SemanticFailure);
            }
        };
        resolved_bits.push(match segment {
            BsConstructSegment::Integer { .. }
            | BsConstructSegment::Float { .. }
            | BsConstructSegment::Binary { size: Some(_), .. } => Some(bits),
            BsConstructSegment::Binary { size: None, .. }
            | BsConstructSegment::Utf8 { .. }
            | BsConstructSegment::Utf16 { .. }
            | BsConstructSegment::Utf32 { .. }
            | BsConstructSegment::String { .. } => None,
            BsConstructSegment::Append { .. } => unreachable!(),
        });
        reserve_failure =
            selected_writable_failure(segment_number, type_atom, "size", offender, true);
        operand_index += match segment {
            BsConstructSegment::Integer { .. } | BsConstructSegment::Float { .. } => 2,
            BsConstructSegment::Binary { size, .. } => 1 + usize::from(size.is_some()),
            BsConstructSegment::Utf8 { .. }
            | BsConstructSegment::Utf16 { .. }
            | BsConstructSegment::Utf32 { .. } => 1,
            BsConstructSegment::String { .. } | BsConstructSegment::Append { .. } => 0,
        };
    }
    if operand_index != holder.operands.len() || resolved_bits.len() != segments.len() {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }

    // OTP completes the full sizing pass before it examines the leading
    // append source. A later dynamic-size or UTF sizing failure therefore
    // wins over an invalid append source without committing append effects.
    if let Some(BsConstructSegment::Append {
        seg,
        value,
        unit,
        private,
    }) = append
    {
        let source_index = 0;
        let Some(source_bits) =
            selected_writable_bitstring_bit_len(holder, terms, source_index, value)?
        else {
            let stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: selected_writable_failure(
                    *seg as usize,
                    "binary",
                    "type",
                    crate::ResidentWritableFailureOffender::Operand(source_index),
                    false,
                ),
            };
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = stage;
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        };
        if !bitstring_fits_unit(source_bits, *unit) {
            let stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: selected_writable_failure(
                    *seg as usize,
                    "binary",
                    "unit",
                    crate::ResidentWritableFailureOffender::Operand(source_index),
                    false,
                ),
            };
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = stage;
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        }
        append_source_bits = source_bits;
        append_mode = if *private {
            RegionSetWritableAppendMode::Private
        } else {
            RegionSetWritableAppendMode::Checked
        };
        let append_failure = selected_writable_failure(
            *seg as usize,
            "binary",
            "size",
            crate::ResidentWritableFailureOffender::Operand(source_index),
            true,
        );
        let full_bits = u64::try_from(total_bits)
            .ok()
            .and_then(|tail_bits| source_bits.checked_add(tail_bits));
        if !full_bits.is_some_and(BinaryBuilder::bit_capacity_within_system_limit) {
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: append_failure,
            };
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        }
        match holder.operands.get(source_index) {
            Some(crate::ResidentWritableOperandLocus::Resident(root)) => {
                append_source_root = Some(*root);
            }
            Some(crate::ResidentWritableOperandLocus::Activated) => {
                // Checked append with an empty tail returns the exact source
                // before OTP copies payload bytes or charges reductions. Keep
                // only the activated owner locus for that terminal. Private
                // append and nonempty checked append need one reversible
                // immutable prefix copy for fresh active-writer construction.
                if append_mode == RegionSetWritableAppendMode::Private || total_bits != 0 {
                    let Some(source) =
                        selected_writable_activated_bitstring(holder, source_index, value)?
                    else {
                        return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
                    };
                    if source.bit_len() != source_bits {
                        return Err(crate::WritableConstructionSettlementFailure::HeapInstall);
                    }
                    activated_append_source = Some(source);
                }
            }
            None => return Err(crate::WritableConstructionSettlementFailure::StaleRequest),
        }
        if rest.is_empty() {
            reserve_failure = append_failure;
        }
    }

    let builder = match BinaryBuilder::try_with_selected_bit_capacity(total_bits) {
        Ok(builder) => builder,
        Err(SelectedBinaryBuilderReservationFailure::SystemLimit) => {
            process
                .resident_writable_construction
                .as_mut()
                .expect("validated writable holder remains present")
                .stage = crate::ResidentWritableConstructionStage::PreAppendFailure {
                failure: reserve_failure,
            };
            return Ok(crate::WritableConstructionPreparation::SemanticFailure);
        }
        Err(SelectedBinaryBuilderReservationFailure::Allocation) => {
            return Err(crate::WritableConstructionSettlementFailure::Allocation);
        }
    };
    let phase_one_copied_bits = activated_append_source
        .as_ref()
        .map_or(0, OwnedBitstringBytes::bit_len);
    let placeholder = if let Some(source) = activated_append_source.as_ref() {
        let full_bits = usize::try_from(
            source
                .bit_len()
                .checked_add(u64::try_from(total_bits).map_err(|_| {
                    crate::WritableConstructionSettlementFailure::PostcommitInvariant
                })?)
                .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?,
        )
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
        let mut prefix =
            BinaryBuilder::try_with_selected_bit_capacity(full_bits).map_err(|failure| {
                match failure {
                    SelectedBinaryBuilderReservationFailure::Allocation => {
                        crate::WritableConstructionSettlementFailure::Allocation
                    }
                    SelectedBinaryBuilderReservationFailure::SystemLimit => {
                        crate::WritableConstructionSettlementFailure::PostcommitInvariant
                    }
                }
            })?;
        prefix
            .push_owned_bitstring(source, None, 1)
            .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
        let (mut bytes, observed_source_bits) = prefix.finish_bits();
        if observed_source_bits != source.bit_len() {
            return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
        }
        bytes.resize(full_bits.div_ceil(8), 0);
        OwnedBitstringBytes::try_from_vec(
            bytes,
            u64::try_from(full_bits)
                .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
        )
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?
    } else {
        selected_writable_zero_payload(total_bits)?
    };
    let (next_segment, next_operand) = if append.is_some() { (1, 1) } else { (0, 0) };
    let leading_append = match (append, append_source_root) {
        (None, None) => crate::WritableConstructionLeadingAppend::None,
        (Some(_), Some(source_root_ordinal)) => {
            crate::WritableConstructionLeadingAppend::Resident {
                source_root_ordinal,
                mode: append_mode,
            }
        }
        (Some(_), None) => {
            crate::WritableConstructionLeadingAppend::Activated { mode: append_mode }
        }
        (None, Some(_)) => {
            return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
        }
    };
    let stage = crate::ResidentWritableConstructionStage::SizedReady {
        leading_append,
        source_bits: append_source_bits,
        tail_bits: u64::try_from(total_bits)
            .map_err(|_| crate::WritableConstructionSettlementFailure::Allocation)?,
        placeholder: Some(placeholder),
        builder,
        resolved_bits,
        next_segment,
        next_operand,
        phase_one_copied_bits,
    };
    process
        .resident_writable_construction
        .as_mut()
        .expect("validated writable holder remains present")
        .stage = stage;
    Ok(crate::WritableConstructionPreparation::Ready)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn settle_selected_writable_failure<P: crate::SchedulingPolicy>(
    process: &mut crate::ProcessImpl<P>,
    request: &crate::WritableConstructionSettlementRequest,
) -> Result<
    crate::WritableConstructionPostAppendOutcome,
    crate::WritableConstructionSettlementFailure,
> {
    let holder = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    if holder.generation != request.generation
        || holder.resume_ip != request.resume_ip
        || holder.live != request.live
        || process.ip != request.resume_ip
        || !matches!(
            holder.stage,
            crate::ResidentWritableConstructionStage::PreAppendFailure { .. }
                | crate::ResidentWritableConstructionStage::PostAppendFailure { .. }
        )
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    if holder.fail == Label::NO_FAIL {
        return Ok(crate::WritableConstructionPostAppendOutcome::ExceptionRequired);
    }
    let branch_ip = resolve_label(holder.owner.module(), holder.fail)
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    let holder = process
        .resident_writable_construction
        .take()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    let restored = holder
        .roots
        .get(holder.destination_root_ordinal)
        .copied()
        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    *process.prepared_operand_destination_slot(holder.dst) = restored;
    process.ip = branch_ip;
    Ok(crate::WritableConstructionPostAppendOutcome::Branched)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_postappend_failure(
    segment: usize,
    type_atom: &'static str,
    offender: crate::ResidentWritableFailureOffender,
    error: BuildError,
) -> crate::ResidentWritableBuildFailure {
    match error {
        BuildError::Badarg(error) => crate::ResidentWritableBuildFailure {
            segment,
            type_atom,
            error_atom: value_fail_atom(error),
            offender,
            system_limit: false,
        },
        BuildError::SystemLimit => crate::ResidentWritableBuildFailure {
            segment,
            type_atom,
            error_atom: "size",
            offender,
            system_limit: true,
        },
    }
}

/// Stream the ordered put phase into its exact pre-reserved tail.
///
/// Phase one has already committed the unpublished writer and charged its
/// copy work. This pass performs no allocation or scheduler-visible retry.
/// Every successful binary put charges before the next put, while failure is
/// retained as one durable terminal and never replays the walker.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn finish_selected_writable_construction<P: crate::SchedulingPolicy>(
    process: &mut crate::ProcessImpl<P>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &crate::WritableConstructionSettlementRequest,
) -> Result<
    crate::WritableConstructionPostAppendOutcome,
    crate::WritableConstructionSettlementFailure,
> {
    let holder = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    if holder.generation != request.generation
        || holder.resume_ip != request.resume_ip
        || holder.live != request.live
        || process.ip != request.resume_ip
    {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    }
    if matches!(
        holder.stage,
        crate::ResidentWritableConstructionStage::PreAppendFailure { .. }
            | crate::ResidentWritableConstructionStage::PostAppendFailure { .. }
    ) {
        return settle_selected_writable_failure(process, request);
    }

    let stage = {
        let holder = process
            .resident_writable_construction
            .as_mut()
            .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
        core::mem::replace(
            &mut holder.stage,
            crate::ResidentWritableConstructionStage::Admitted,
        )
    };
    let crate::ResidentWritableConstructionStage::PostAppend {
        source_bits,
        tail_bits,
        mut builder,
        resolved_bits,
        mut next_segment,
        mut next_operand,
        finish,
        retirement_incident,
    } = stage
    else {
        return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
    };
    if retirement_incident {
        return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
    }

    loop {
        let attempt = {
            let holder = process
                .resident_writable_construction
                .as_ref()
                .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
            let dreamvm_ir::Instruction::BsCreateBin { segments, .. } = holder
                .owner
                .module()
                .instructions
                .get(holder.resume_ip)
                .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
            else {
                return Err(crate::WritableConstructionSettlementFailure::StaleRequest);
            };
            let Some(segment) = segments.get(next_segment) else {
                break;
            };
            let bits = resolved_bits
                .get(next_segment)
                .copied()
                .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
            let segment_number = segment.seg() as usize;
            let type_atom = segment_type_atom(segment);
            match segment {
                BsConstructSegment::Integer { flags, value, .. } => {
                    let bits = bits
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    let value_index = next_operand
                        .checked_add(1)
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    (
                        selected_writable_push_integer(
                            holder,
                            terms,
                            value_index,
                            value,
                            &mut builder,
                            bits,
                            build_flags(*flags),
                        )?
                        .map(|()| 0),
                        2,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Binary {
                    size, unit, value, ..
                } => {
                    let value_index = next_operand
                        .checked_add(usize::from(size.is_some()))
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    (
                        selected_writable_push_bitstring(
                            holder,
                            terms,
                            value_index,
                            value,
                            &mut builder,
                            bits,
                            *unit,
                        )?,
                        1 + usize::from(size.is_some()),
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Float { flags, value, .. } => {
                    let bits = bits
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    let value_index = next_operand
                        .checked_add(1)
                        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                    (
                        selected_writable_push_float(
                            holder,
                            terms,
                            value_index,
                            value,
                            &mut builder,
                            bits,
                            build_flags(*flags),
                        )?
                        .map(|()| 0),
                        2,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        Some(crate::ResidentWritableFailureOffender::ResolvedSmall(
                            i64::try_from(bits).unwrap_or(i64::MAX),
                        )),
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Utf8 { value, .. } => {
                    let value_index = next_operand;
                    let value = selected_writable_small(holder, terms, value_index, value)?;
                    (
                        value
                            .map_or(Err(BuildError::Badarg(ValueFail::Type)), |value| {
                                builder.push_utf8_small(value)
                            })
                            .map(|()| 0),
                        1,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Utf16 { flags, value, .. } => {
                    let value_index = next_operand;
                    let value = selected_writable_small(holder, terms, value_index, value)?;
                    (
                        value
                            .map_or(Err(BuildError::Badarg(ValueFail::Type)), |value| {
                                builder.push_utf16_small(value, build_flags(*flags))
                            })
                            .map(|()| 0),
                        1,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::Utf32 { flags, value, .. } => {
                    let value_index = next_operand;
                    let value = selected_writable_small(holder, terms, value_index, value)?;
                    (
                        value
                            .map_or(Err(BuildError::Badarg(ValueFail::Type)), |value| {
                                builder.push_utf32_small(value, build_flags(*flags))
                            })
                            .map(|()| 0),
                        1,
                        crate::ResidentWritableFailureOffender::Operand(value_index),
                        None,
                        segment_number,
                        type_atom,
                    )
                }
                BsConstructSegment::String { bytes, .. } => (
                    builder.push_selected_bytes(bytes).map(|()| 0),
                    0,
                    crate::ResidentWritableFailureOffender::ResolvedSmall(
                        i64::try_from(bytes.len()).unwrap_or(i64::MAX),
                    ),
                    None,
                    segment_number,
                    type_atom,
                ),
                BsConstructSegment::Append { .. } => {
                    return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
                }
            }
        };

        let (result, operand_advance, offender, invalid_offender, segment, type_atom) = attempt;
        match result {
            Ok(copied_bits) => {
                charge_selected_writable_copy_reductions(process, copied_bits);
                next_segment = next_segment
                    .checked_add(1)
                    .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
                next_operand = next_operand
                    .checked_add(operand_advance)
                    .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
            }
            Err(error) => {
                let offender = if matches!(error, BuildError::Badarg(ValueFail::Invalid)) {
                    invalid_offender.unwrap_or(offender)
                } else {
                    offender
                };
                let failure = selected_postappend_failure(segment, type_atom, offender, error);
                process
                    .resident_writable_construction
                    .as_mut()
                    .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
                    .stage =
                    crate::ResidentWritableConstructionStage::PostAppendFailure { failure };
                return settle_selected_writable_failure(process, request);
            }
        }
    }

    let (bytes, observed_tail_bits) = builder.finish_bits();
    if observed_tail_bits != tail_bits {
        return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
    }
    let tail = OwnedBitstringBytes::try_from_vec(bytes, observed_tail_bits)
        .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    let writer = process
        .resident_writable_construction
        .as_ref()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?
        .phase_one_writer;
    match finish {
        crate::WritableConstructionFinishDisposition::CheckedZeroIdentity => {
            if source_bits == 0 && tail_bits != 0 || tail_bits != 0 {
                return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
            }
        }
        crate::WritableConstructionFinishDisposition::ActiveWriter => terms
            .finish_active_writable_tail(writer, source_bits, tail)
            .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?,
        crate::WritableConstructionFinishDisposition::FreshOrdinary => {
            if source_bits != 0 {
                return Err(crate::WritableConstructionSettlementFailure::PostcommitInvariant);
            }
            terms
                .finish_active_writable_tail(writer, 0, tail)
                .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
            terms
                .finalize_fresh_writable_binary(writer)
                .map_err(|_| crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
        }
    }
    let holder = process
        .resident_writable_construction
        .take()
        .ok_or(crate::WritableConstructionSettlementFailure::StaleRequest)?;
    *process.prepared_operand_destination_slot(holder.dst) = holder.phase_one_writer;
    process.ip = process
        .ip
        .checked_add(1)
        .ok_or(crate::WritableConstructionSettlementFailure::PostcommitInvariant)?;
    Ok(crate::WritableConstructionPostAppendOutcome::Installed)
}


fn bitstring_fits_unit(bit_len: u64, unit: u32) -> bool {
    unit <= 1 || bit_len.is_multiple_of(u64::from(unit))
}


fn value_fail_atom(fail: ValueFail) -> &'static str {
    match fail {
        ValueFail::Type => "type",
        ValueFail::Unit => "unit",
        ValueFail::Short => "short",
        ValueFail::Invalid => "invalid",
        ValueFail::NoFloat => "no_float",
    }
}

/// The OTP `Type` atom a segment reports in its `cause` tuple.
fn segment_type_atom(seg: &BsConstructSegment) -> &'static str {
    match seg {
        BsConstructSegment::Integer { .. } => "integer",
        // `binary`, `string`, and `append` segments all report `binary`:
        // `string` is a literal binary, `append` (`<<Acc/binary, ...>>`) is a
        // binary source (`erts_bs_append`).
        BsConstructSegment::Binary { .. }
        | BsConstructSegment::String { .. }
        | BsConstructSegment::Append { .. } => "binary",
        BsConstructSegment::Float { .. } => "float",
        BsConstructSegment::Utf8 { .. } => "utf8",
        BsConstructSegment::Utf16 { .. } => "utf16",
        BsConstructSegment::Utf32 { .. } => "utf32",
    }
}
