//! Before-instruction reconstruction for the real integer recursion emitter.
//! No outgoing action, exception result or operation effect is synthesized.

use super::{
    IntegerRecursionInitialization, IntegerRecursionParentSchema, StatepointLocation,
    StatepointLocationMutability, StatepointValue, StatepointValueLocation,
    StatepointValueRepresentation,
};
use dreamvm_ir::{
    CompilerExecutionIr, FrameState, InstructionReachability, InstructionSource, Register,
};
use thiserror::Error;

/// Exact bounded current X bank shared by integer emission and reconstruction.
pub const INTEGER_RUNNING_X_WORDS: usize = 4;
/// Bounded current Y bank; recursive parent records retain one saved word.
pub const INTEGER_CURRENT_Y_WORDS: usize = 2;

/// One physical parent row in the current execution-word integer ABI.
/// Only `y0` is a term; the return coordinate is scalar control data.
#[doc(hidden)]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeIntegerParentWord {
    pub y0: dreamvm_term::ExecutionWord,
    pub return_coordinate: u64,
}

const _: () = {
    assert!(core::mem::size_of::<NativeIntegerParentWord>() == 16);
    assert!(core::mem::align_of::<NativeIntegerParentWord>() == 8);
    assert!(core::mem::offset_of!(NativeIntegerParentWord, y0) == 0);
    assert!(core::mem::offset_of!(NativeIntegerParentWord, return_coordinate) == 8);
};

/// Actual compiler publication and reload inventory of an unexecuted instruction.
///
/// The owning emitter validates stores, reload branches and any paid subtraction
/// against its actual code before this narrow producer consumes the declaration.
/// These fields themselves grant no certificate or runtime debit permission.
pub struct IntegerRecursionBeforeInstructionEmission<'emission> {
    /// Exact original instruction being resumed.
    pub source: InstructionSource,
    /// Actual current-word stores at every cold exit of this source.
    pub locations: &'emission [StatepointValueLocation],
    /// Actual generated reload registers for this source.
    pub reload: &'emission [Register],
    /// Exact debit already emitted, or absent before any debit.
    pub paid_reductions: Option<u32>,
}

/// Why exact before-instruction reconstruction cannot be certified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IntegerRecursionBeforeInstructionRejection {
    /// Member proofs or the parent component bind different execution IR.
    #[error("before-instruction reconstruction requires the exact member IR")]
    Binding,
    /// The source, frame or register shape exceeds the initial integer product.
    #[error("before-instruction reconstruction has unsupported semantic state")]
    Semantic,
    /// Actual materialization and reload differ from the sealed initialization proof.
    #[error("before-instruction word publication or reload is incomplete")]
    Publication,
    /// A source repeats or its claimed paid debit is zero.
    #[error("before-instruction source or debit phase is invalid")]
    Phase,
    /// Bounded certificate control storage could not be admitted.
    #[error("before-instruction schema control storage could not be reserved")]
    Allocation,
    /// Runtime current-bank extents do not match the certified layout.
    #[error("before-instruction runtime current-bank extent is invalid")]
    Extent,
}

/// Checked debit phase of this original, still unexecuted instruction.
///
/// Private construction binds the exact source and emitted charge. Runtime
/// must join it to the real exit, binding lease and RunLease before minting an
/// interpreter debit permit. This static receipt cannot execute or skip debit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntegerRecursionInstructionDebit {
    source: InstructionSource,
    paid_reductions: Option<u32>,
}
impl IntegerRecursionInstructionDebit {
    /// Exact original instruction to which this phase belongs.
    pub const fn source(self) -> InstructionSource {
        self.source
    }
    /// Already paid reductions, or absent when original execution owes its debit.
    pub const fn paid_reductions(self) -> Option<u32> {
        self.paid_reductions
    }
}

/// Complete current-word layout for one unexecuted original instruction.
/// All term-role locations are writable; uninitialized Y is not a root.
#[derive(Debug)]
pub struct IntegerRecursionBeforeInstructionSite {
    source: InstructionSource,
    roots: Vec<StatepointValueLocation>,
    frame_words: u16,
    frame_open: bool,
    debit: IntegerRecursionInstructionDebit,
}
impl IntegerRecursionBeforeInstructionSite {
    /// Original bytecode instruction; no action or exception result has executed.
    pub const fn source(&self) -> InstructionSource {
        self.source
    }
    /// Exact initialized current-word root and reconstruction locations.
    pub fn roots(&self) -> &[StatepointValueLocation] {
        &self.roots
    }
    /// Exact original Y frame extent, including any uninitialized NonValue slot.
    pub const fn frame_words(&self) -> u16 {
        self.frame_words
    }
    /// Whether the original frame owns a saved continuation word.
    /// A zero-slot allocated frame is distinct from no frame.
    pub const fn frame_open(&self) -> bool {
        self.frame_open
    }
    /// Checked static debit phase to join beside the real runtime exit.
    pub const fn debit(&self) -> IntegerRecursionInstructionDebit {
        self.debit
    }
}

/// Exact before-instruction current frames joined to repeated parked parents.
///
/// This transient certificate borrows complete semantic IR. It supplies no
/// fingerprint, term-word ownership, code binding, runtime debit permit or
/// invocation authority. Original exception behavior is deferred to bytecode
/// re-execution; outgoing actions are still available in the borrowed IR.
pub struct IntegerRecursionBeforeInstructionSchema<'execution> {
    execution: &'execution [CompilerExecutionIr],
    sites: Vec<IntegerRecursionBeforeInstructionSite>,
    parents: IntegerRecursionParentSchema<'execution>,
}

/// Join actual cold-word publication to the shared sealed initialization proof.
///
/// Every source must retain all initialized current X and active Y0 roles. Other
/// initialized registers, handlers and frames reject. The compiler's actual
/// debit supplies policy; this producer never invents a cost from an opcode.
///
/// # Errors
/// Rejects foreign proofs, unsupported state, duplicate sources, incomplete
/// stores/reloads and bounded control-storage refusal.
pub fn verify_integer_recursion_before_instruction_schema<'execution>(
    execution: &'execution [CompilerExecutionIr],
    initialization: &[IntegerRecursionInitialization],
    parents: IntegerRecursionParentSchema<'execution>,
    emissions: &[IntegerRecursionBeforeInstructionEmission<'_>],
) -> Result<
    IntegerRecursionBeforeInstructionSchema<'execution>,
    IntegerRecursionBeforeInstructionRejection,
> {
    use IntegerRecursionBeforeInstructionRejection as Error;
    parents.bind(execution).map_err(|_| Error::Binding)?;
    if initialization.len() != execution.len() || emissions.len() > 4096 {
        return Err(Error::Binding);
    }
    for (proof, ir) in initialization.iter().zip(execution) {
        if proof.execution() != ir {
            return Err(Error::Binding);
        }
    }
    let mut sites = Vec::new();
    sites
        .try_reserve_exact(emissions.len())
        .map_err(|_| Error::Allocation)?;
    for emission in emissions {
        if sites
            .iter()
            .any(|site: &IntegerRecursionBeforeInstructionSite| site.source == emission.source)
            || emission.paid_reductions == Some(0)
        {
            return Err(Error::Phase);
        }
        let member = execution
            .iter()
            .position(|ir| ir.source == emission.source.function)
            .ok_or(Error::Binding)?;
        let node = execution[member]
            .instruction(emission.source.offset)
            .filter(|node| node.source == emission.source)
            .ok_or(Error::Binding)?;
        let InstructionReachability::Reachable(state) = &node.reachability else {
            return Err(Error::Semantic);
        };
        let frame_words = match state.frame {
            FrameState::NoFrame => 0,
            FrameState::Open {
                slots: slots @ 0..=2,
            } => slots,
            _ => return Err(Error::Semantic),
        };
        if state.active_handler.is_some() {
            return Err(Error::Semantic);
        }
        let initialized = initialization[member]
            .at(emission.source)
            .ok_or(Error::Binding)?;
        for index in 0..128 {
            if (usize::from(index) >= INTEGER_RUNNING_X_WORDS
                && initialized.contains(Register::X(index)))
                || (index >= frame_words && initialized.contains(Register::Y(index)))
            {
                return Err(Error::Semantic);
            }
        }
        if node
            .term_uses()
            .iter()
            .any(|register| !initialized.contains(*register))
        {
            return Err(Error::Publication);
        }
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(INTEGER_RUNNING_X_WORDS + INTEGER_CURRENT_Y_WORDS)
            .map_err(|_| Error::Allocation)?;
        for register in (0..INTEGER_RUNNING_X_WORDS)
            .map(|index| Register::X(index as u16))
            .chain((0..INTEGER_CURRENT_Y_WORDS).map(|index| Register::Y(index as u16)))
        {
            if !initialized.contains(register)
                || matches!(register, Register::Y(index) if index >= frame_words)
            {
                continue;
            }
            roots.push(StatepointValueLocation {
                value: StatepointValue::TermRegister(register),
                location: match register {
                    Register::X(index) => StatepointLocation::RunningXBank { index },
                    Register::Y(index) => StatepointLocation::ActivationWordSpill {
                        word: u32::from(index),
                        representation: StatepointValueRepresentation::TermWord,
                        mutability: StatepointLocationMutability::Writable,
                    },
                },
            });
        }
        if emission.locations != roots
            || emission.reload.len() != roots.len()
            || emission
                .reload
                .iter()
                .zip(&roots)
                .any(|(register, value)| value.value != StatepointValue::TermRegister(*register))
        {
            return Err(Error::Publication);
        }
        sites.push(IntegerRecursionBeforeInstructionSite {
            source: emission.source,
            roots,
            frame_words,
            frame_open: matches!(state.frame, FrameState::Open { .. }),
            debit: IntegerRecursionInstructionDebit {
                source: emission.source,
                paid_reductions: emission.paid_reductions,
            },
        });
    }
    Ok(IntegerRecursionBeforeInstructionSchema {
        execution,
        sites,
        parents,
    })
}

/// Exact semantic rebound shared by the borrowed schema and the owned packet.
fn bind_execution(
    held: &[CompilerExecutionIr],
    execution: &[CompilerExecutionIr],
) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
    if held == execution {
        Ok(())
    } else {
        Err(IntegerRecursionBeforeInstructionRejection::Binding)
    }
}

/// Current-bank extent check plus certified-site lookup shared by both views.
fn find_current_frame_site(
    sites: &[IntegerRecursionBeforeInstructionSite],
    source: InstructionSource,
    running_x_words: usize,
    spill_words: usize,
) -> Result<&IntegerRecursionBeforeInstructionSite, IntegerRecursionBeforeInstructionRejection> {
    if running_x_words != INTEGER_RUNNING_X_WORDS || spill_words != INTEGER_CURRENT_Y_WORDS {
        return Err(IntegerRecursionBeforeInstructionRejection::Extent);
    }
    sites
        .iter()
        .find(|site| site.source == source)
        .ok_or(IntegerRecursionBeforeInstructionRejection::Binding)
}

impl IntegerRecursionBeforeInstructionSchema<'_> {
    /// Exact semantic rebound; equal source bytes alone do not establish binding.
    ///
    /// # Errors
    /// Returns a binding rejection if any semantic member or ordering differs.
    pub fn bind(
        &self,
        execution: &[CompilerExecutionIr],
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        bind_execution(self.execution, execution)
    }

    /// Independent exact source and actual current-bank extent verification.
    /// A later term-owner loan must qualify the resulting root locations.
    ///
    /// # Errors
    /// Rejects banks other than the selected X and Y banks, or a source
    /// absent from the certified current-frame sites.
    pub fn verify_current_frame(
        &self,
        source: InstructionSource,
        running_x_words: usize,
        spill_words: usize,
    ) -> Result<&IntegerRecursionBeforeInstructionSite, IntegerRecursionBeforeInstructionRejection>
    {
        find_current_frame_site(&self.sites, source, running_x_words, spill_words)
    }
}

/// Owned reconstruction packet retained beside the generated machine object.
///
/// Exact semantic IR moves here without cloning. The fingerprint binds the
/// versioned canonical source, frame, phase and parent layout; it grants no
/// runtime generation or invocation authority.
pub struct OwnedIntegerRecursionStatepoints {
    execution: Vec<CompilerExecutionIr>,
    sites: Vec<IntegerRecursionBeforeInstructionSite>,
    parent_directory: Vec<(u64, usize)>,
    maximum_records: u32,
    fingerprint: [u8; 32],
    external_calls: bool,
}

/// Sealed owned descriptors awaiting the move of their exact semantic IR.
/// Private construction computes the canonical digest before releasing its borrow.
pub struct IntegerRecursionStatepointOwnership {
    sites: Vec<IntegerRecursionBeforeInstructionSite>,
    parent_directory: Vec<(u64, usize)>,
    maximum_records: u32,
    fingerprint: [u8; 32],
}
impl IntegerRecursionBeforeInstructionSchema<'_> {
    /// Seal owned descriptor storage before releasing the original IR borrow.
    ///
    /// # Errors
    /// Rejects facts outside the initial canonical semantic encoding.
    pub fn seal_ownership(
        self,
    ) -> Result<IntegerRecursionStatepointOwnership, IntegerRecursionBeforeInstructionRejection>
    {
        let fingerprint = OwnedIntegerRecursionStatepoints::canonical_fingerprint(
            self.execution,
            &self.sites,
            &self.parents.coordinate_directory,
            self.parents.maximum_records,
        )?;
        Ok(IntegerRecursionStatepointOwnership {
            sites: self.sites,
            parent_directory: self.parents.coordinate_directory,
            maximum_records: self.parents.maximum_records,
            fingerprint,
        })
    }
}
impl IntegerRecursionStatepointOwnership {
    /// Move exact semantic storage into the sealed packet without a deep clone.
    ///
    /// # Errors
    /// Rejects any semantic difference from the sealed canonical digest.
    pub fn attach_execution(
        self,
        execution: Vec<CompilerExecutionIr>,
    ) -> Result<OwnedIntegerRecursionStatepoints, IntegerRecursionBeforeInstructionRejection> {
        let actual = OwnedIntegerRecursionStatepoints::canonical_fingerprint(
            &execution,
            &self.sites,
            &self.parent_directory,
            self.maximum_records,
        )?;
        if actual != self.fingerprint {
            return Err(IntegerRecursionBeforeInstructionRejection::Binding);
        }
        // The exact canonical actions were verified above. Retain their
        // presence once rather than searching every publication on each run.
        let external_calls = execution
            .iter()
            .flat_map(|ir| ir.instructions())
            .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
            .try_fold(false, |present, node| {
                checked_external_call(node).map(|action| present || action.is_some())
            })?;
        Ok(OwnedIntegerRecursionStatepoints {
            external_calls,
            execution,
            sites: self.sites,
            parent_directory: self.parent_directory,
            maximum_records: self.maximum_records,
            fingerprint: actual,
        })
    }
}

pub(super) fn execution_retained_heap_bytes(execution: &CompilerExecutionIr) -> Option<u64> {
    fn payload<T>(count: usize) -> Option<u64> {
        u64::try_from(count.checked_mul(core::mem::size_of::<T>())?).ok()
    }
    fn slice<T>(values: &[T]) -> Option<u64> {
        payload::<T>(values.len())
    }
    fn action(values: &[dreamvm_ir::ExecutionAction]) -> Option<u64> {
        let mut bytes = slice(values)?;
        for value in values {
            bytes = bytes.checked_add(slice(value.transfer.term_definitions())?)?;
            bytes = bytes.checked_add(slice(value.transfer.float_definitions())?)?;
        }
        Some(bytes)
    }
    let mut bytes = 0u64;
    bytes = bytes
        .checked_add(slice(execution.instructions())?)?
        .checked_add(slice(execution.unresolved_outcomes())?)?;
    for instruction in execution.instructions() {
        bytes = bytes
            .checked_add(slice(instruction.term_uses())?)?
            .checked_add(slice(instruction.term_definitions())?)?
            .checked_add(slice(instruction.float_uses())?)?
            .checked_add(slice(instruction.float_definitions())?)?
            .checked_add(slice(instruction.effects())?)?
            .checked_add(slice(instruction.statepoints())?)?
            .checked_add(action(instruction.actions())?)?
            .checked_add(slice(instruction.internal_subsites())?)?;
        for point in instruction.statepoints() {
            match &point.roots {
                dreamvm_ir::StatepointRoots::BackendDataflow
                | dreamvm_ir::StatepointRoots::LiveXPrefix(_) => {}
                dreamvm_ir::StatepointRoots::Exact(roots) => {
                    bytes = bytes.checked_add(payload::<Register>(roots.capacity())?)?;
                }
            }
        }
        for subsite in instruction.internal_subsites() {
            bytes = bytes.checked_add(action(subsite.actions())?)?;
        }
    }
    Some(bytes)
}

impl OwnedIntegerRecursionStatepoints {
    /// Requested heap payload retained by this packet, including spare vector capacity.
    /// Inline owner storage is accounted separately by its containing owner.
    /// Returns `None` if a checked byte sum cannot be represented.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        fn payload<T>(count: usize) -> Option<u64> {
            u64::try_from(count.checked_mul(core::mem::size_of::<T>())?).ok()
        }
        let mut bytes = payload::<CompilerExecutionIr>(self.execution.capacity())?
            .checked_add(payload::<IntegerRecursionBeforeInstructionSite>(
                self.sites.capacity(),
            )?)?
            .checked_add(payload::<(u64, usize)>(self.parent_directory.capacity())?)?;
        for site in &self.sites {
            bytes =
                bytes.checked_add(payload::<StatepointValueLocation>(site.roots.capacity())?)?;
        }
        for execution in &self.execution {
            bytes = bytes.checked_add(execution_retained_heap_bytes(execution)?)?;
        }
        Some(bytes)
    }

    /// Exact retained semantic members in compiler order.
    pub fn execution(&self) -> &[CompilerExecutionIr] {
        &self.execution
    }
    /// Canonical source, reconstruction, phase and parent digest.
    pub const fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }
    /// Exact cold-exit reconstruction descriptors in emitted order.
    pub fn sites(&self) -> &[IntegerRecursionBeforeInstructionSite] {
        &self.sites
    }
    /// Whether the exact sealed actions contain an external dispatch obligation.
    /// This derived immutable fact grants no entry or callee binding authority.
    pub const fn has_external_calls(&self) -> bool {
        self.external_calls
    }
    /// Exact external dispatch obligation at a certified publication source.
    /// The returned action grants neither callee resolution nor frame admission.
    pub fn external_call(&self, source: InstructionSource) -> Option<&dreamvm_ir::ExecutionAction> {
        self.sites.iter().find(|site| site.source == source)?;
        let node = self
            .execution
            .iter()
            .find(|ir| ir.source == source.function)?
            .instruction(source.offset)?;
        checked_external_call(node)
            .ok()
            .flatten()
            .map(|(_, action)| action)
    }
    /// Sorted parent return coordinates and canonical call-return ordinals.
    pub fn parent_directory(&self) -> &[(u64, usize)] {
        &self.parent_directory
    }
    /// Bound on repeated two-word parent records.
    pub const fn maximum_parent_records(&self) -> u32 {
        self.maximum_records
    }
    /// Compare complete original IR, independent of machine context lifetime.
    ///
    /// # Errors
    /// Rejects any semantic member or ordering difference.
    pub fn bind(
        &self,
        execution: &[CompilerExecutionIr],
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        bind_execution(&self.execution, execution)
    }
    /// Check the exact source and physical current-bank extents after codegen.
    ///
    /// # Errors
    /// Rejects foreign sources or banks other than the selected X and Y banks.
    pub fn verify_current_frame(
        &self,
        source: InstructionSource,
        running_x_words: usize,
        spill_words: usize,
    ) -> Result<&IntegerRecursionBeforeInstructionSite, IntegerRecursionBeforeInstructionRejection>
    {
        find_current_frame_site(&self.sites, source, running_x_words, spill_words)
    }
    /// Verify active repeated records against the retained exact return directory.
    ///
    /// # Errors
    /// Rejects capacity, full allocated extent or an unknown active coordinate.
    pub fn verify_parent_records<'packet, 'words>(
        &'packet self,
        words: &'words [NativeIntegerParentWord],
        active: u32,
        capacity: u32,
    ) -> Result<
        OwnedIntegerRecursionParentRecords<'packet, 'words>,
        IntegerRecursionBeforeInstructionRejection,
    > {
        let extent = usize::try_from(capacity)
            .map_err(|_| IntegerRecursionBeforeInstructionRejection::Extent)?;
        if active > capacity || capacity > self.maximum_records || words.len() != extent {
            return Err(IntegerRecursionBeforeInstructionRejection::Extent);
        }
        for record in words.iter().take(active as usize) {
            if self
                .parent_directory
                .binary_search_by_key(&record.return_coordinate, |(coordinate, _)| *coordinate)
                .is_err()
            {
                return Err(IntegerRecursionBeforeInstructionRejection::Binding);
            }
        }
        Ok(OwnedIntegerRecursionParentRecords {
            packet: self,
            words,
            active,
        })
    }
    fn canonical_fingerprint(
        execution: &[CompilerExecutionIr],
        sites: &[IntegerRecursionBeforeInstructionSite],
        parent_directory: &[(u64, usize)],
        maximum_records: u32,
    ) -> Result<[u8; 32], IntegerRecursionBeforeInstructionRejection> {
        if execution.len() > 4096
            || sites.len() > 4096
            || parent_directory.len() > 4096
            || execution
                .iter()
                .try_fold(0usize, |sum, ir| sum.checked_add(ir.instructions().len()))
                .is_none_or(|total| total > 4096)
        {
            return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
        }
        use sha2::{Digest, Sha256};
        let mut encoding = crate::canonical_encoding::CanonicalIntegerEncoding(Sha256::new());
        encoding
            .0
            .update(b"DREAM.integer-recursion.before-instruction.v2\0");
        // Physical bank widths, word bytes, metadata width and parent roles.
        for value in [
            INTEGER_RUNNING_X_WORDS as u64,
            INTEGER_CURRENT_Y_WORDS as u64,
            1,
            8,
            4,
            2,
            0,
            1,
            u64::from(maximum_records),
        ] {
            encoding.word(value);
        }
        encoding.length(execution.len())?;
        for execution in execution {
            encoding.execution(execution)?;
        }
        encoding.length(sites.len())?;
        for site in sites {
            encoding.source(site.source)?;
            encoding.word(u64::from(site.frame_words));
            encoding.word(u64::from(site.frame_open));
            encoding.word(u64::from(site.debit.paid_reductions.is_some()));
            encoding.word(u64::from(site.debit.paid_reductions.unwrap_or(0)));
            // Resume selector and phase: zero denotes fresh entry, nonzero
            // identifies this original source; paid sources resume after debit.
            encoding.length(
                site.source
                    .offset
                    .index()
                    .checked_add(1)
                    .ok_or(IntegerRecursionBeforeInstructionRejection::Phase)?,
            )?;
            encoding.length(site.roots.len())?;
            for location in &site.roots {
                let StatepointValue::TermRegister(register) = location.value else {
                    return Err(IntegerRecursionBeforeInstructionRejection::Publication);
                };
                encoding.register(register);
                let expected = match register {
                    Register::X(index) => StatepointLocation::RunningXBank { index },
                    Register::Y(index) => StatepointLocation::ActivationWordSpill {
                        word: u32::from(index),
                        representation: StatepointValueRepresentation::TermWord,
                        mutability: StatepointLocationMutability::Writable,
                    },
                };
                if location.location != expected {
                    return Err(IntegerRecursionBeforeInstructionRejection::Publication);
                }
                // Fixed selected locations encode writable term roles, never
                // caller-supplied arbitrary location representations.
                encoding.word(match register {
                    Register::X(_) => 1,
                    Register::Y(_) => 2,
                });
                encoding.word(1);
            }
        }
        // Ordered external-call obligations are part of the owned source packet.
        // They never name a resolved callee or grant a callable-generation lease.
        let external_count = execution
            .iter()
            .flat_map(|ir| ir.instructions())
            .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
            .try_fold(0usize, |count, node| {
                checked_external_call(node).map(|action| count + usize::from(action.is_some()))
            })?;
        encoding.length(external_count)?;
        for node in execution.iter().flat_map(|ir| ir.instructions()) {
            if !matches!(node.reachability, InstructionReachability::Reachable(_)) {
                continue;
            }
            let Some((ordinal, action)) = checked_external_call(node)? else {
                continue;
            };
            let site = sites
                .iter()
                .find(|site| site.source == node.source)
                .ok_or(IntegerRecursionBeforeInstructionRejection::Publication)?;
            encoding.source(site.source)?;
            encoding.length(ordinal)?;
            encoding.action(action, false)?;
            encoding.word(u64::from(site.debit.paid_reductions.is_some()));
            encoding.word(u64::from(site.debit.paid_reductions.unwrap_or(0)));
            if let Some(target) = action.target {
                // Returning calls may only resume an independently emitted,
                // complete source bank. X1 is clobbered by ordinary BEAM calls.
                let successor = sites
                    .iter()
                    .find(|site| site.source == target.source())
                    .ok_or(IntegerRecursionBeforeInstructionRejection::Publication)?;
                if successor.debit.paid_reductions.is_some()
                    || successor.frame_words != site.frame_words
                    || successor.frame_open != site.frame_open
                    || successor
                        .roots
                        .iter()
                        .any(|root| root.value == StatepointValue::TermRegister(Register::X(1)))
                    || !successor
                        .roots
                        .iter()
                        .any(|root| root.value == StatepointValue::TermRegister(Register::X(0)))
                {
                    return Err(IntegerRecursionBeforeInstructionRejection::Publication);
                }
            }
        }
        encoding.length(parent_directory.len())?;
        for (coordinate, ordinal) in parent_directory {
            encoding.word(*coordinate);
            encoding.length(*ordinal)?;
        }
        Ok(encoding.0.finalize().into())
    }
}

fn checked_external_call(
    node: &dreamvm_ir::ExecutionInstruction,
) -> Result<Option<(usize, &dreamvm_ir::ExecutionAction)>, IntegerRecursionBeforeInstructionRejection>
{
    use dreamvm_ir::{CallTarget, ControlFlowEdgeKind, FrameTransfer, XRegisterClobber};
    let mut result = None;
    for (ordinal, action) in node.actions().iter().enumerate() {
        let (target, tail) = match &action.kind {
            ControlFlowEdgeKind::CallReturn {
                target: CallTarget::External { target },
            } => (target, false),
            ControlFlowEdgeKind::TailTransfer {
                target: CallTarget::External { target },
            } => (target, true),
            _ => continue,
        };
        if result.is_some()
            || !(1..=3).contains(&target.arity)
            || action.source.source() != node.source
            || action.source.subsite() != dreamvm_ir::InstructionSubsite::Instruction
            || (!tail
                && (!matches!(action.transfer.frame, FrameTransfer::Preserve)
                    || action.transfer.x_clobber != XRegisterClobber::From(0)
                    || action.transfer.term_definitions() != [Register::X(0)]
                    || action.target.is_none_or(|successor| {
                        successor.source().function != node.source.function
                            || successor.offset().index() != node.source.offset.index() + 1
                    })))
            || (tail && action.target.is_some())
        {
            return Err(IntegerRecursionBeforeInstructionRejection::Semantic);
        }
        result = Some((ordinal, action));
    }
    Ok(result)
}

/// Verified active parent rows borrowing the independently owned exact packet.
/// Term-owner qualification remains necessary before visiting their raw words.
pub struct OwnedIntegerRecursionParentRecords<'packet, 'words> {
    packet: &'packet OwnedIntegerRecursionStatepoints,
    words: &'words [NativeIntegerParentWord],
    active: u32,
}
impl OwnedIntegerRecursionParentRecords<'_, '_> {
    /// Writable term-role word ordinals; inactive capacity supplies no roots.
    pub fn term_word_ordinals(&self) -> impl Iterator<Item = usize> {
        (0..self.active as usize).map(|row| row * 2)
    }
    /// Exact retained semantic actions for active parent records in stack order.
    /// The iterator reports the active count without allocating an action copy.
    ///
    /// # Panics
    /// Iteration panics if a verified coordinate or its sealed call-return
    /// action is absent, indicating an implementation invariant violation.
    /// The packet and borrowed record bank remain immutable while this view lives.
    pub fn actions(&self) -> impl ExactSizeIterator<Item = &dreamvm_ir::ExecutionAction> {
        self.words
            .iter()
            .take(self.active as usize)
            .map(|record| {
                let index = self
                    .packet
                    .parent_directory
                    .binary_search_by_key(&record.return_coordinate, |(coordinate, _)| *coordinate)
                    .expect("verified parent coordinate");
                let ordinal = self.packet.parent_directory[index].1;
                self.packet
                    .execution
                    .iter()
                    .flat_map(|ir| ir.actions())
                    .filter(|action| {
                        matches!(
                            action.kind,
                            dreamvm_ir::ControlFlowEdgeKind::CallReturn {
                                target: dreamvm_ir::CallTarget::Local { .. }
                            }
                        )
                    })
                    .nth(ordinal)
                    .expect("sealed complete return inventory")
            })
    }
}
