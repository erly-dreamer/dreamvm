//! VM-qualified executable module generation.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use arc_swap::ArcSwapOption;

use crate::CallableGenerationLease;
use crate::CallableGenerationObserver;
use dreamvm_ir::{DreamModule, ModuleAtomIndex};
use dreamvm_ir::{ModuleTermIndex, ModuleValue};
use dreamvm_term::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection,
    ActivatedModuleLiteralSemanticCapability, ModuleLiteralActivationIdentity,
};
use dreamvm_term::{AtomIndex, VmIdentityDomain};

fn is_nif_intercept(
    module: &DreamModule,
    function_index: usize,
    function: &dreamvm_ir::FunctionIr,
) -> bool {
    let Some(&start) = module.label_offsets.get(&function.entry) else {
        return false;
    };
    let end = module
        .functions
        .get(function_index + 1)
        .and_then(|next| module.label_offsets.get(&next.entry).copied())
        .unwrap_or(module.instructions.len());
    matches!(
        module.instructions[start..end].iter().find(|instruction| {
            !matches!(
                instruction,
                dreamvm_ir::Instruction::Label { .. }
                    | dreamvm_ir::Instruction::Line { .. }
                    | dreamvm_ir::Instruction::DebugLine { .. }
                    | dreamvm_ir::Instruction::FuncInfo { .. }
            )
        }),
        Some(dreamvm_ir::Instruction::NifStartBifIntercept { .. })
    )
}

/// One native-function descriptor retained by an exact executable generation.
///
/// The descriptor carries the activated function identity rather than a
/// portable atom locus. Its order is the module's declared function order,
/// matching the order retained by OTP's loaded NIF function table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivatedNifDescriptor {
    name: AtomIndex,
    arity: u32,
}

impl ActivatedNifDescriptor {
    /// Borrow the VM-qualified function atom.
    #[must_use]
    pub fn name(&self) -> &AtomIndex {
        &self.name
    }

    /// Return the function arity.
    #[must_use]
    pub const fn arity(&self) -> u32 {
        self.arity
    }
}

/// One executable module generation activated for an exact VM.
///
/// The code server is the sole constructor. It binds the portable module and
/// the complete activated literal cohort to one candidate generation before
/// the generation enters pending, current, or old storage. Runtime holders
/// retain `Arc<ActivatedExecutionModule>` and may borrow the portable IR or
/// select one typed literal value, but they cannot recover the raw module
/// `Arc`, the literal cohort, or an image ordinal.
#[doc(hidden)]
pub struct ActivatedExecutionModule {
    module: Arc<DreamModule>,
    atoms: Box<[AtomIndex]>,
    vm: VmIdentityDomain,
    literals: ActivatedModuleLiteralCohort,
    nifs: Box<[ActivatedNifDescriptor]>,
    code_server_id: NonZeroU64,
    generation: NonZeroU64,
    /// Resolved fully qualified call targets, one slot per instruction offset
    /// of this module, filled by the interpreter on first use.
    remote_call_sites: OnceLock<Box<[ArcSwapOption<RemoteCallTarget>]>>,
    /// Call sites already seen to name neither a static nor a process BIF.
    ///
    /// The BIF tables are fixed once a VM is running, so a site that missed
    /// both once misses them on every later call and can skip the lookups.
    plain_user_sites: OnceLock<Box<[AtomicBool]>>,
    /// One interpreter-owned word per instruction offset for facts that are
    /// fixed once a call site has been seen. Zero means not yet recorded.
    site_facts: OnceLock<Box<[AtomicU64]>>,
    /// Whether this module generation has line breakpoint instrumentation
    /// (matching OTP's `hdr->debugger_flags`).
    line_breakpoint_instrumented: AtomicBool,
    /// Active coverage mode for this generation (CoverageMode as u8).
    coverage_mode: AtomicU8,
    /// Function-level coverage hit flags or invocation counters.
    function_coverage: OnceLock<Box<[AtomicU64]>>,
    /// Line-level coverage hit flags or execution counters.
    line_coverage: OnceLock<Box<[AtomicU64]>>,
}

/// What a call site resolved to, valid while the callable epoch it was
/// resolved under is current.
///
/// It holds the target generation only weakly.
struct RemoteCallTarget {
    epoch: u64,
    observer: CallableGenerationObserver,
    entry_ip: usize,
}

/// One lexical operand selected through an exact activated generation.
///
/// The selection is non-cloneable and cannot outlive the activated module it
/// borrows. It carries no raw word, owner, Fragment root, Store, or image
/// ordinal.
pub struct ActivatedModuleOperandRef<'activation> {
    selection: ActivatedModuleLiteralSelection<'activation>,
}

impl<'activation> ActivatedModuleOperandRef<'activation> {
    /// Project a signed small integer without retaining the selected source.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the selected literal cannot be read.
    #[inline]
    pub fn as_small(&self) -> Result<Option<i64>, dreamvm_term::RegionSetTermProjectionRejection> {
        self.selection.as_small()
    }

    /// Probe exact scalar equality without retaining the selected source.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the selected literal cannot be read.
    #[inline]
    pub fn exact_probe(
        &self,
    ) -> Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>
    {
        self.selection.exact_probe()
    }

    /// Lend this operand through one non-escaping activated semantic view.
    ///
    /// The callback observes no portable coordinate, execution word, Fragment
    /// root, Store, backing, or owning `Arc`.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the selected sealed literal graph
    /// cannot be read or required temporary storage cannot be admitted.
    pub fn with_term_ref<R>(
        &self,
        read: impl for<'term> FnOnce(dreamvm_term::ActivatedModuleLiteralTermRef<'term>) -> R,
    ) -> Result<R, dreamvm_term::RegionSetTermProjectionRejection> {
        self.selection.with_term_ref(read)
    }

    /// Consume this wrapper into the term-domain lexical selection.
    #[doc(hidden)]
    #[must_use]
    pub fn into_selection(self) -> ActivatedModuleLiteralSelection<'activation> {
        self.selection
    }
}
/// Why the code server could not bind one activated executable generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivatedExecutionModuleBuildRejection {
    /// The destination atom image does not cover the complete portable image.
    AtomImageArity { image: usize, activated: usize },
    /// A destination atom does not preserve the canonical source identity.
    AtomIdentity,
    /// The literal cohort belongs to another VM.
    SourceVmMismatch,
    /// The literal cohort was minted for another reserved generation.
    SourceActivationMismatch,
    /// The activated cohort and portable image do not describe the same
    /// complete set of stable image loci.
    LiteralImageArity { image: usize, activated: usize },
    /// The private definition suffix does not cover this module record table.
    RecordDefinitionArity { records: usize, activated: usize },
    /// Retained typed-locus storage could not be reserved before publication.
    Allocation,
}

/// Why one portable executable operand could not bind to this activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivatedModuleOperandRejection {
    /// The value carries a locus or atom absent from this exact module image.
    ForeignLocus,
    /// An inline value violates the activated execution-word representation.
    InlineRepresentation,
}

impl ActivatedExecutionModule {
    /// Move the already allocated exact wrapper out of one prepared claim.
    ///
    /// Candidate construction is private to `ModuleActivationClaim`, so this
    /// terminal performs no user-data validation or allocation. CodeServer
    /// validates the reservation, VM, module, and generation before calling
    /// this method.
    pub(crate) fn bind_candidate(
        candidate: &mut crate::registry::PreparedActivatedModuleCandidate,
    ) -> Arc<Self> {
        candidate.take_activated_for_binding()
    }

    /// Bind one preactivation module and its complete literal cohort to the
    /// exact code-server candidate generation.
    ///
    /// This remains crate-private so only the CodeServer staging transaction
    /// can mint an executable wrapper. All validation and retained allocation
    /// complete before the wrapper can enter a registry slot.
    pub(crate) fn prepare_candidate(
        _authority: crate::registry::ModuleActivationBindingAuthority,
        vm: &VmIdentityDomain,
        code_server_id: NonZeroU64,
        generation: NonZeroU64,
        module: Arc<DreamModule>,
        activated_atoms: Vec<AtomIndex>,
        cohort: ActivatedModuleLiteralCohort,
    ) -> Result<Arc<Self>, ActivatedExecutionModuleBuildRejection> {
        let atom_image_len = module.atom_image.len();
        if atom_image_len != activated_atoms.len() {
            return Err(ActivatedExecutionModuleBuildRejection::AtomImageArity {
                image: atom_image_len,
                activated: activated_atoms.len(),
            });
        }
        if activated_atoms.capacity() != atom_image_len {
            return Err(ActivatedExecutionModuleBuildRejection::Allocation);
        }
        if module
            .atom_image
            .iter()
            .zip(activated_atoms.iter())
            .any(|(canonical, activated)| canonical != activated.atom())
        {
            return Err(ActivatedExecutionModuleBuildRejection::AtomIdentity);
        }
        if !cohort.belongs_to_vm(vm) {
            return Err(ActivatedExecutionModuleBuildRejection::SourceVmMismatch);
        }
        if !cohort.belongs_to_activation(ModuleLiteralActivationIdentity::new(
            code_server_id,
            generation,
        )) {
            return Err(ActivatedExecutionModuleBuildRejection::SourceActivationMismatch);
        }
        let image_len = module.literal_image.len();
        let activated_len = cohort.len();
        if image_len != activated_len {
            return Err(ActivatedExecutionModuleBuildRejection::LiteralImageArity {
                image: image_len,
                activated: activated_len,
            });
        }

        if module.records.len() != cohort.record_definition_count() {
            return Err(
                ActivatedExecutionModuleBuildRejection::RecordDefinitionArity {
                    records: module.records.len(),
                    activated: cohort.record_definition_count(),
                },
            );
        }

        let nif_count = module
            .functions
            .iter()
            .enumerate()
            .filter(|(index, function)| is_nif_intercept(&module, *index, function))
            .count();
        let mut nifs = Vec::new();
        nifs.try_reserve_exact(nif_count)
            .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
        if nifs.capacity() != nif_count {
            return Err(ActivatedExecutionModuleBuildRejection::Allocation);
        }
        for (function_index, function) in module.functions.iter().enumerate() {
            if !is_nif_intercept(&module, function_index, function) {
                continue;
            }
            let name = module
                .atom_image
                .project_dense(function.name, &activated_atoms)
                .cloned()
                .ok_or(ActivatedExecutionModuleBuildRejection::AtomIdentity)?;
            nifs.push(ActivatedNifDescriptor {
                name,
                arity: function.arity,
            });
        }
        let initial_coverage_mode = if module.coverage_table.force_line_counters {
            dreamvm_term::CoverageMode::LineCounters
        } else {
            dreamvm_term::CoverageMode::None
        };
        let line_coverage = OnceLock::new();
        if initial_coverage_mode.is_line_level() {
            let _ = line_coverage.set(
                (0..module.coverage_table.slots.len())
                    .map(|_| AtomicU64::new(0))
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            );
        }
        Ok(Arc::new(Self {
            module,
            atoms: activated_atoms.into_boxed_slice(),
            vm: vm.clone(),
            literals: cohort,
            nifs: nifs.into_boxed_slice(),
            code_server_id,
            generation,
            remote_call_sites: OnceLock::new(),
            plain_user_sites: OnceLock::new(),
            site_facts: OnceLock::new(),
            line_breakpoint_instrumented: AtomicBool::new(true),
            coverage_mode: AtomicU8::new(initial_coverage_mode as u8),
            function_coverage: OnceLock::new(),
            line_coverage,
        }))
    }

    /// Report whether this module generation has line breakpoint instrumentation.
    #[must_use]
    pub fn line_breakpoint_instrumented(&self) -> bool {
        self.line_breakpoint_instrumented.load(Ordering::Acquire)
    }

    /// Set whether this module generation has line breakpoint instrumentation.
    pub fn set_line_breakpoint_instrumented(&self, instrumented: bool) {
        self.line_breakpoint_instrumented
            .store(instrumented, Ordering::Release);
    }

    /// Report whether this module generation has coverage instrumentation active.
    #[inline]
    #[must_use]
    pub fn is_coverage_instrumented(&self) -> bool {
        self.coverage_mode.load(Ordering::Relaxed) != 0
    }

    /// Report this module generation's coverage mode.
    #[inline]
    #[must_use]
    pub fn coverage_mode(&self) -> dreamvm_term::CoverageMode {
        dreamvm_term::CoverageMode::from_u8(self.coverage_mode.load(Ordering::Acquire))
            .unwrap_or(dreamvm_term::CoverageMode::None)
    }

    /// Configure the module's coverage mode at load/activation time.
    pub fn configure_coverage_mode(&self, requested_mode: dreamvm_term::CoverageMode) {
        use dreamvm_term::CoverageMode;
        let mode = if self.module.coverage_table.force_line_counters {
            CoverageMode::LineCounters
        } else if !self.module.coverage_table.has_executable_lines
            && matches!(
                requested_mode,
                CoverageMode::Line | CoverageMode::LineCounters
            )
        {
            CoverageMode::None
        } else {
            requested_mode
        };

        if mode.is_function_level() {
            self.function_coverage.get_or_init(|| {
                (0..self.module.functions.len())
                    .map(|_| AtomicU64::new(0))
                    .collect::<Vec<_>>()
                    .into_boxed_slice()
            });
        }
        if mode.is_line_level() {
            self.line_coverage.get_or_init(|| {
                (0..self.module.coverage_table.slots.len())
                    .map(|_| AtomicU64::new(0))
                    .collect::<Vec<_>>()
                    .into_boxed_slice()
            });
        }

        self.coverage_mode.store(mode as u8, Ordering::Release);
    }

    /// Increment or set function coverage if function-level coverage is enabled.
    #[inline]
    pub fn record_function_coverage_at_entry_ip(&self, ip: usize) {
        let mode = self.coverage_mode();
        if !mode.is_function_level() {
            return;
        }
        let Some(idx) = self.module.function_index_at_entry_ip(ip) else {
            return;
        };
        let Some(counters) = self.function_coverage.get() else {
            return;
        };
        let Some(counter) = counters.get(idx) else {
            return;
        };
        match mode {
            dreamvm_term::CoverageMode::Function => {
                counter.store(1, Ordering::Relaxed);
            }
            dreamvm_term::CoverageMode::FunctionCounters => {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    /// Increment or set line coverage if line-level coverage is enabled.
    #[inline]
    pub fn record_line_coverage_at_ip(&self, ip: usize) {
        let mode = self.coverage_mode();
        if !mode.is_line_level() {
            return;
        }
        let Some(slot_idx) = self.module.coverage_table.slot_for_ip(ip) else {
            return;
        };
        let Some(counters) = self.line_coverage.get() else {
            return;
        };
        let Some(counter) = counters.get(slot_idx) else {
            return;
        };
        match mode {
            dreamvm_term::CoverageMode::Line => {
                counter.store(1, Ordering::Relaxed);
            }
            dreamvm_term::CoverageMode::LineCounters => {
                counter.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    /// Inspect collected coverage data at the requested inspection level.
    ///
    /// # Errors
    ///
    /// Returns [`ExceptionSpec::Badarg`](dreamvm_bif_traits::ExceptionSpec::Badarg)
    /// when the module's coverage mode is incompatible with `level`.
    pub fn get_coverage(
        &self,
        level: dreamvm_term::CoverageLevel,
    ) -> Result<
        Vec<(dreamvm_term::CoverageKey, dreamvm_term::CoverageValue)>,
        dreamvm_bif_traits::ExceptionSpec,
    > {
        use dreamvm_term::{CoverageKey, CoverageLevel, CoverageMode, CoverageValue};
        let mode = self.coverage_mode();
        match level {
            CoverageLevel::Function => {
                let mut res = Vec::new();
                match mode {
                    CoverageMode::Function => {
                        let counters = self.function_coverage.get();
                        for (i, func) in self.module.functions.iter().enumerate() {
                            let Some(func_name) = self.atom(func.name) else {
                                continue;
                            };
                            if func_name.atom().as_str() == "module_info" && func.arity <= 1 {
                                continue;
                            }
                            let covered = counters
                                .and_then(|c| c.get(i))
                                .map(|cnt| cnt.load(Ordering::Relaxed) != 0)
                                .unwrap_or(false);
                            res.push((
                                CoverageKey::Function(func_name.atom().clone(), func.arity),
                                CoverageValue::Bool(covered),
                            ));
                        }
                    }
                    CoverageMode::FunctionCounters => {
                        let counters = self.function_coverage.get();
                        for (i, func) in self.module.functions.iter().enumerate() {
                            let Some(func_name) = self.atom(func.name) else {
                                continue;
                            };
                            if func_name.atom().as_str() == "module_info" && func.arity <= 1 {
                                continue;
                            }
                            let count = counters
                                .and_then(|c| c.get(i))
                                .map(|cnt| cnt.load(Ordering::Relaxed))
                                .unwrap_or(0);
                            res.push((
                                CoverageKey::Function(func_name.atom().clone(), func.arity),
                                CoverageValue::Count(count),
                            ));
                        }
                    }
                    CoverageMode::Line | CoverageMode::LineCounters => {
                        let counters = self.line_coverage.get();
                        for (f_idx, func) in self.module.functions.iter().enumerate() {
                            let Some(func_name) = self.atom(func.name) else {
                                continue;
                            };
                            if func_name.atom().as_str() == "module_info" && func.arity <= 1 {
                                continue;
                            }
                            let mut covered = false;
                            if let Some(counters) = counters {
                                for (slot_idx, slot) in
                                    self.module.coverage_table.slots.iter().enumerate()
                                {
                                    if slot.function as usize == f_idx
                                        && counters
                                            .get(slot_idx)
                                            .is_some_and(|c| c.load(Ordering::Relaxed) > 0)
                                    {
                                        covered = true;
                                        break;
                                    }
                                }
                            }
                            res.push((
                                CoverageKey::Function(func_name.atom().clone(), func.arity),
                                CoverageValue::Bool(covered),
                            ));
                        }
                    }
                    CoverageMode::None => {
                        return Err(dreamvm_bif_traits::ExceptionSpec::Badarg);
                    }
                }
                Ok(res)
            }
            CoverageLevel::Line => match mode {
                CoverageMode::Line => {
                    let counters = self.line_coverage.get();
                    let mut res = Vec::new();
                    for (slot_idx, slot) in self.module.coverage_table.slots.iter().enumerate() {
                        if slot.line == 0 {
                            continue;
                        }
                        let covered = counters
                            .and_then(|c| c.get(slot_idx))
                            .map(|cnt| cnt.load(Ordering::Relaxed) != 0)
                            .unwrap_or(false);
                        res.push((CoverageKey::Line(slot.line), CoverageValue::Bool(covered)));
                    }
                    Ok(res)
                }
                CoverageMode::LineCounters => {
                    let counters = self.line_coverage.get();
                    let mut res = Vec::new();
                    for (slot_idx, slot) in self.module.coverage_table.slots.iter().enumerate() {
                        if slot.line == 0 {
                            continue;
                        }
                        let count = counters
                            .and_then(|c| c.get(slot_idx))
                            .map(|cnt| cnt.load(Ordering::Relaxed))
                            .unwrap_or(0);
                        res.push((CoverageKey::Line(slot.line), CoverageValue::Count(count)));
                    }
                    Ok(res)
                }
                _ => Err(dreamvm_bif_traits::ExceptionSpec::Badarg),
            },
            CoverageLevel::CoverIdLine => {
                if mode != CoverageMode::LineCounters {
                    return Err(dreamvm_bif_traits::ExceptionSpec::Badarg);
                }
                let counters = self.line_coverage.get();
                let mut res = Vec::new();
                for (slot_idx, slot) in self.module.coverage_table.slots.iter().enumerate() {
                    if slot.line == 0 {
                        continue;
                    }
                    let count = counters
                        .and_then(|c| c.get(slot_idx))
                        .map(|cnt| cnt.load(Ordering::Relaxed))
                        .unwrap_or(0);
                    res.push((
                        CoverageKey::CoverId(slot.cover_id),
                        CoverageValue::Count(count),
                    ));
                }
                Ok(res)
            }
        }
    }

    /// Reset all active coverage counters to zero.
    ///
    /// # Errors
    ///
    /// Returns [`ExceptionSpec::Badarg`](dreamvm_bif_traits::ExceptionSpec::Badarg)
    /// when coverage tracking is disabled for this module.
    pub fn reset_coverage(&self) -> Result<(), dreamvm_bif_traits::ExceptionSpec> {
        let mode = self.coverage_mode();
        if mode == dreamvm_term::CoverageMode::None {
            return Err(dreamvm_bif_traits::ExceptionSpec::Badarg);
        }
        if let Some(counters) = self.function_coverage.get() {
            for c in counters.iter() {
                c.store(0, Ordering::Relaxed);
            }
        }
        if let Some(counters) = self.line_coverage.get() {
            for c in counters.iter() {
                c.store(0, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// The fact word the interpreter recorded for instruction `ip`, if any.
    ///
    /// The word is opaque here and never zero once recorded. It lives and dies
    /// with this exact generation, so it cannot outlive the code it describes.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn site_fact(&self, ip: usize) -> Option<u64> {
        let word = self.site_facts.get()?.get(ip)?.load(Ordering::Relaxed);
        (word != 0).then_some(word)
    }

    /// Record a non-zero fact word for instruction `ip`.
    #[doc(hidden)]
    pub fn record_site_fact(&self, ip: usize, word: u64) {
        debug_assert_ne!(word, 0, "zero means not recorded");
        let facts = self.site_facts.get_or_init(|| {
            (0..self.module.instructions.len())
                .map(|_| AtomicU64::new(0))
                .collect()
        });
        if let Some(slot) = facts.get(ip) {
            slot.store(word, Ordering::Relaxed);
        }
    }

    /// Whether the call at `ip` was recorded as naming no BIF.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn is_plain_user_site(&self, ip: usize) -> bool {
        self.plain_user_sites
            .get()
            .and_then(|sites| sites.get(ip))
            .is_some_and(|site| site.load(Ordering::Relaxed))
    }

    /// Record that the call at `ip` missed both BIF tables.
    #[doc(hidden)]
    pub fn mark_plain_user_site(&self, ip: usize) {
        let sites = self.plain_user_sites.get_or_init(|| {
            (0..self.module.instructions.len())
                .map(|_| AtomicBool::new(false))
                .collect()
        });
        if let Some(site) = sites.get(ip) {
            site.store(true, Ordering::Relaxed);
        }
    }

    /// The target a fully qualified call at instruction offset `ip` resolved to
    /// under callable epoch `epoch`, admitted for a new activation.
    ///
    /// A miss is any difference in epoch, a slot never filled, or a target
    /// generation that is no longer owned. The caller then resolves through the
    /// code server, which stays the only authority.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn cached_remote_target(
        &self,
        ip: usize,
        epoch: u64,
    ) -> Option<(CallableGenerationLease, usize)> {
        let slot = self.remote_call_sites.get()?.get(ip)?;
        let guard = slot.load();
        let target = guard.as_deref()?;
        if target.epoch != epoch {
            return None;
        }
        Some((target.observer.upgrade()?, target.entry_ip))
    }

    /// Remember that the call at `ip` resolved to `entry_ip` in `target` under
    /// callable epoch `epoch`.
    ///
    /// `epoch` must have been read before the resolution it describes, so that
    /// a change racing the resolution can only make the entry look older than it
    /// is. Only positive results belong here: a missing export, an absent
    /// module, `error_handler`, `on_load` and autoload all stay on the
    /// code-server path.
    #[doc(hidden)]
    pub fn cache_remote_target(
        &self,
        ip: usize,
        epoch: u64,
        target: &CallableGenerationLease,
        entry_ip: usize,
    ) {
        let slots = self.remote_call_sites.get_or_init(|| {
            (0..self.module.instructions.len())
                .map(|_| ArcSwapOption::empty())
                .collect()
        });
        if let Some(slot) = slots.get(ip) {
            slot.store(Some(Arc::new(RemoteCallTarget {
                epoch,
                observer: target.observe(),
                entry_ip,
            })));
        }
    }

    /// Borrow the portable executable IR without recovering its owning Arc.
    #[must_use]
    pub fn module(&self) -> &DreamModule {
        &self.module
    }

    /// Select one packed destination identity through this module's exact
    /// portable atom locus.
    #[must_use]
    pub fn atom(&self, index: ModuleAtomIndex) -> Option<&AtomIndex> {
        self.module.atom_image.project_dense(index, &self.atoms)
    }

    /// Whether this executable generation belongs to the exact VM domain.
    #[must_use]
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    /// Borrow the ordered NIF descriptor snapshot for this exact generation.
    #[must_use]
    pub fn nif_descriptors(&self) -> &[ActivatedNifDescriptor] {
        &self.nifs
    }

    /// Select one VM-qualified value through this generation's typed image
    /// locus.
    #[must_use]
    pub fn literal(&self, index: ModuleTermIndex) -> Option<ActivatedModuleOperandRef<'_>> {
        let role = self
            .module
            .literal_image
            .project_dense(index, self.literals.roles())?;
        self.literals
            .select_role(role)
            .map(|selection| ActivatedModuleOperandRef { selection })
    }

    /// Select an actual private definition through this exact generation.
    ///
    /// The selection retains literal storage rather than a callable code lease.
    #[doc(hidden)]
    #[must_use]
    pub fn record_definition(&self, index: usize) -> Option<ActivatedModuleOperandRef<'_>> {
        self.literals
            .select_record_definition(index)
            .ok()
            .map(|selection| ActivatedModuleOperandRef { selection })
    }

    /// Borrow the nonforgable literal-semantic authority of this exact
    /// executable generation.
    ///
    /// The capability cannot outlive this wrapper and exposes no portable
    /// ordinal, Store, backing, semantic root, or topology count.
    #[doc(hidden)]
    #[must_use]
    pub fn lexical_semantic_capability(&self) -> ActivatedModuleLiteralSemanticCapability<'_> {
        self.literals.lexical_semantic_capability()
    }

    pub(crate) fn resident_literal_area(&self) -> Option<&dreamvm_term::ResidentLiteralArea> {
        self.literals.resident_literal_area()
    }

    /// Bind every portable operand family to one opaque activated value.
    ///
    /// Callers receive no inline-versus-image selector. Canonical atoms resolve
    /// only through this exact module's activated atom image.
    ///
    /// # Errors
    ///
    /// Returns [`ActivatedModuleOperandRejection::ForeignLocus`] when the
    /// operand does not belong to this module image, or
    /// [`ActivatedModuleOperandRejection::InlineRepresentation`] when an
    /// inline value cannot fit the selected execution-word representation.
    #[inline]
    pub fn operand(
        &self,
        value: &ModuleValue,
    ) -> Result<ActivatedModuleOperandRef<'_>, ActivatedModuleOperandRejection> {
        match value {
            ModuleValue::Small(value) => self
                .literals
                .select_inline_small(*value)
                .map(|selection| ActivatedModuleOperandRef { selection })
                .map_err(|_| ActivatedModuleOperandRejection::InlineRepresentation),
            ModuleValue::Atom(atom) => {
                let atom = self
                    .atom(*atom)
                    .ok_or(ActivatedModuleOperandRejection::ForeignLocus)?;
                self.literals
                    .select_inline_atom(atom)
                    .map(|selection| ActivatedModuleOperandRef { selection })
                    .map_err(|_| ActivatedModuleOperandRejection::InlineRepresentation)
            }
            ModuleValue::Nil => Ok(ActivatedModuleOperandRef {
                selection: self.literals.select_inline_nil(),
            }),
            ModuleValue::Image(index) => self
                .literal(*index)
                .ok_or(ActivatedModuleOperandRejection::ForeignLocus),
        }
    }
}

impl std::fmt::Debug for ActivatedExecutionModule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("ActivatedExecutionModule");
        debug
            .field("module", &self.module.module_name())
            .field("atom_count", &self.atoms.len())
            .field("code_server", &self.code_server_id)
            .field("generation", &self.generation);
        debug.field("literal_count", &self.literals.len());
        debug.finish_non_exhaustive()
    }
}
