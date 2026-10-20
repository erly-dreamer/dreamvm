//! Direct BIF evidence over the selected resident owner and terminal builder.
#![allow(dead_code)]

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend,
    NativeCallBackendRejection, NativeCallBrand, NativeOutcome, RegionTermRefPairVisitor,
    RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_term::{
    ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
    RegionSetPinnedTerm, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};
use erly_etf::Term;
use std::{cell::RefCell, convert::Infallible};

pub fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("fixture atom"))
}

pub struct Resident {
    _runtime: VmIdentityRuntimeOwner,
    _term_owner: dreamvm_term::TermDomainOwner,
    domain: VmIdentityDomain,
    pub owner: RegionSetOwner,
    pub lease: SchedulerTermLease,
    pub words: Vec<ExecutionWord>,
}

impl Resident {
    pub fn new(args: &[Term]) -> Self {
        let domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(domain.clone());
        let (term_owner, lease) = runtime.claim_term_domain_owner().expect("one owner");
        let owner = RegionSetOwner::new_empty(&lease).expect("empty resident owner");
        let mut result = Self {
            _runtime: runtime,
            _term_owner: term_owner,
            domain,
            owner,
            lease,
            words: Vec::new(),
        };
        for arg in args {
            let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
                arg,
                &result.domain,
                dreamvm_etf::SelectedEtfTermBuildLimits::new(4_000_000, 16_000_000),
            )
            .expect("fixture ETF recipe");
            let plan = recipe.prepare_plan().expect("fixture plan");
            let word = result.install(plan, &[]);
            result.words.push(word);
        }
        result
    }

    pub fn install(&mut self, plan: PreparedTermBuildPlan, ordinals: &[usize]) -> ExecutionWord {
        let prepared = plan
            .prepare_same_vm_process_term_build(
                |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
                TermBuildRootMap::from_complete_inventory_ordinals(
                    self.words.len(),
                    ordinals.to_vec().into_boxed_slice(),
                )
                .expect("exact local root map"),
            )
            .expect("selected plan preparation");
        let commit = self
            .owner
            .install_prepared_term_build(
                &self.lease,
                self.words.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                prepared,
            )
            .expect("selected plan installation");
        if let Some(roots) = commit.rewritten_existing_roots {
            self.words = roots.into_vec();
        }
        commit.exported_root
    }

    pub fn project(&mut self, word: ExecutionWord) -> Term {
        let detached = self
            .owner
            .detach_term(&self.lease, word)
            .expect("exact resident detach");
        let owned = detached.into_owned().expect("selected owned publication");
        dreamvm_etf::owned_to_etf(owned).expect("portable fixture result")
    }
}

struct Arguments<'a>(&'a RefCell<Resident>);
impl TermScopeBackend for Arguments<'_> {
    fn argument_count(&self) -> usize {
        self.0.borrow().words.len()
    }
    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let resident = self.0.borrow();
        let word = *resident
            .words
            .get(index)
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: resident.words.len(),
            })?;
        resident
            .owner
            .with_term_ref(&resident.lease, word, |value| visitor.visit(value))
            .map_err(BifArgAccessRejection::Resident)
    }
    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let resident = self.0.borrow();
        let word = |index| {
            resident
                .words
                .get(index)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: resident.words.len(),
                })
        };
        let left = word(left)?;
        let right = word(right)?;
        resident
            .owner
            .with_term_ref(&resident.lease, left, |left| {
                resident
                    .owner
                    .with_term_ref(&resident.lease, right, |right| visitor.visit(left, right))
                    .expect("same exact owner")
            })
            .map_err(BifArgAccessRejection::Resident)
    }
    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        let resident = self.0.borrow();
        let word = *resident
            .words
            .get(index)
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: resident.words.len(),
            })?;
        resident
            .owner
            .with_term_ref(&resident.lease, word, |value| {
                value.bounded_structural_len(64_000)
            })
            .map_err(BifArgAccessRejection::Resident)?
            .map_err(BifArgAccessRejection::Projection)
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "retain the move-only plan and exception source by value until resident installation without an extra allocation"
)]
enum PendingTerminal {
    Argument(usize),
    Build {
        arguments: Vec<usize>,
        pins: Vec<usize>,
        plan: PreparedTermBuildPlan,
    },
    Exception(ExceptionSpec, Option<RegionSetPinnedTerm>),
}
struct Terminal {
    pins: Vec<RegionSetPinnedTerm>,
    pending: Option<PendingTerminal>,
    build_rejection: Option<NativeCallBackendRejection>,
    build_attempts: usize,
}
impl NativeCallBackend for Terminal {
    fn retain_pin(
        &mut self,
        value: RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        let ordinal = self.pins.len();
        self.pins.push(value);
        Ok(ordinal)
    }
    fn install_return_argument(&mut self, index: usize) -> bool {
        self.pending = Some(PendingTerminal::Argument(index));
        true
    }
    fn install_return_term(&mut self, value: RegionSetPinnedTerm) -> bool {
        let index = self.pins.len();
        self.pins.push(value);
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.existing(roots.get(0).expect("declared pin"))?;
            builder.select_result(value)
        })
        .expect("exact pin return plan");
        self.install_return_build(&[], vec![index], plan).is_ok()
    }
    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: Vec<usize>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        self.build_attempts += 1;
        if let Some(rejection) = self.build_rejection {
            return Err(rejection);
        }
        self.pending = Some(PendingTerminal::Build {
            arguments: arguments.to_vec(),
            pins,
            plan,
        });
        Ok(())
    }
    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        value: Option<RegionSetPinnedTerm>,
    ) -> bool {
        self.pending = Some(PendingTerminal::Exception(exception, value));
        true
    }
}
impl Terminal {
    fn finish(mut self, resident: &mut Resident) -> (Result<Term, ExceptionSpec>, Option<Term>) {
        let result = match self.pending.take().expect("one installed terminal") {
            PendingTerminal::Exception(exception, value) => {
                let value = value.map(|value| {
                    let identity = resident
                        .owner
                        .root_scan_identity(&resident.lease)
                        .expect("same lease");
                    let old_count = resident.words.len();
                    self.pins.push(value);
                    let roots = resident
                        .owner
                        .combine_complete_roots_and_pins(
                            &identity,
                            old_count,
                            resident.words.iter().copied(),
                            self.pins,
                        )
                        .expect("exception pin belongs to the exact resident owner");
                    resident.words = roots.into_vec();
                    resident.project(*resident.words.last().expect("exception value retained"))
                });
                return (Err(exception), value);
            }
            PendingTerminal::Argument(index) => {
                let word = resident.words[index];
                Ok(resident.project(word))
            }
            PendingTerminal::Build {
                arguments,
                pins,
                plan,
            } => {
                let old_count = resident.words.len();
                let identity = resident
                    .owner
                    .root_scan_identity(&resident.lease)
                    .expect("same lease");
                let combined = resident
                    .owner
                    .combine_complete_roots_and_pins(
                        &identity,
                        old_count,
                        resident.words.iter().copied(),
                        self.pins,
                    )
                    .expect("qualified local pins");
                resident.words = combined.into_vec();
                let ordinals = arguments
                    .into_iter()
                    .chain(pins.into_iter().map(|pin| old_count + pin))
                    .collect::<Vec<_>>();
                let word = resident.install(plan, &ordinals);
                Ok(resident.project(word))
            }
        };
        (result, None)
    }
}

pub enum Dispatch {
    Complete(Result<Term, ExceptionSpec>),
    Yielding(dreamvm_error::YieldingBifStart),
}

pub fn dispatch(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    args: &[Term],
) -> (Resident, Dispatch) {
    let (resident, dispatch, _) = dispatch_with_exception_value(table, module, function, args);
    (resident, dispatch)
}

fn dispatch_with_exception_value(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    args: &[Term],
) -> (Resident, Dispatch, Option<Term>) {
    dispatch_from_resident(table, module, function, Resident::new(args))
}

fn dispatch_from_resident(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    resident: Resident,
) -> (Resident, Dispatch, Option<Term>) {
    let arity = resident.words.len();
    let resident = RefCell::new(resident);
    let brand = NativeCallBrand::new();
    let mut terminal = Terminal {
        pins: Vec::new(),
        pending: None,
        build_rejection: None,
        build_attempts: 0,
    };
    let outcome = {
        let backend = Arguments(&resident);
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let arguments = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        let bif = table
            .lookup(module, function, arity as u32)
            .expect("registered BIF");
        match table
            .dispatch(bif, &mut call, arguments)
            .expect("selected BIF dispatch")
        {
            NativeOutcome::Return(_) | NativeOutcome::Except(_) => None,
            NativeOutcome::YieldingBifStart(start) => Some(start),
            other => panic!("unexpected selected terminal: {other:?}"),
        }
    };
    let mut resident = resident.into_inner();
    let (result, exception_value) = match outcome {
        Some(start) => {
            assert!(terminal.pending.is_none());
            (Dispatch::Yielding(start), None)
        }
        None => {
            let (result, value) = terminal.finish(&mut resident);
            (Dispatch::Complete(result), value)
        }
    };
    (resident, result, exception_value)
}

/// Preserve the selected exception's qualified offending value after the loan ends.
#[allow(
    clippy::result_large_err,
    reason = "the test observes the exact owned offending value inline"
)]
pub fn call_with_exception_value(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    args: &[Term],
) -> Result<Term, (ExceptionSpec, Option<Term>)> {
    let (resident, dispatch, value) = dispatch_with_exception_value(table, module, function, args);
    match dispatch {
        Dispatch::Complete(result) => result.map_err(|exception| (exception, value)),
        Dispatch::Yielding(start) => {
            drive_unsigned(resident, start).map_err(|exception| (exception, None))
        }
    }
}

/// Call a registered provider with checked i61 words prepended to ETF-built
/// trailing arguments. This keeps values above ETF's small-integer payload
/// range immediate while still exercising the real resident BIF dispatcher.
pub fn call_small_prefix(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    small_prefix: &[i64],
    trailing: &[Term],
) -> Result<Term, ExceptionSpec> {
    let mut resident = Resident::new(trailing);
    let proof = dreamvm_term::execution_word_proof();
    let mut words = small_prefix
        .iter()
        .map(|value| proof.small(*value).expect("test value fits i61"))
        .collect::<Vec<_>>();
    words.append(&mut resident.words);
    resident.words = words;

    let (resident, dispatch, _) = dispatch_from_resident(table, module, function, resident);
    match dispatch {
        Dispatch::Complete(result) => result,
        Dispatch::Yielding(start) => drive_unsigned(resident, start),
    }
}

pub fn call(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    args: &[Term],
) -> Result<Term, ExceptionSpec> {
    if module == "erlang" && matches!(function, "<" | ">" | "=<" | ">=") {
        // Arithmetic order uses the scheduler's retained semantic service.
        // Its numeric relation is distinct from lexical exact term order.
        assert_eq!(args.len(), 2);
        let mut harness = dreamvm_test_harness::Harness::new();
        harness
            .load_fixture("fun_call_test")
            .expect("real selected comparison wrapper");
        let result = harness
            .call(
                "fun_call_test",
                "apply_local",
                &[
                    Term::Export(erly_etf::Export {
                        module: module.parse().unwrap(),
                        function: function.parse().unwrap(),
                        arity: 2,
                    }),
                    Term::List {
                        elements: args.to_vec(),
                        tail: Box::new(Term::Nil),
                    },
                ],
            )
            .expect_ok();
        return Ok(dreamvm_etf::owned_to_etf(result).expect("portable comparison result"));
    }
    let (resident, dispatch) = dispatch(table, module, function, args);
    match dispatch {
        Dispatch::Complete(result) => result,
        Dispatch::Yielding(start) => drive_unsigned(resident, start),
    }
}

use dreamvm_error::{
    YieldingBifStep, YieldingBuildTarget, YieldingEquality, YieldingListCell,
    YieldingMapSnapshotId, YieldingMapSnapshotStep, YieldingResumeContext,
    YieldingResumeDestination, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use std::num::NonZeroU64;

struct UnsignedDestination {
    resident: Resident,
    roots: Vec<(NonZeroU64, Option<usize>)>,
    free: Vec<(usize, usize)>,
    result: Option<Result<Term, ExceptionSpec>>,
}
impl UnsignedDestination {
    fn root_index(&self, root: YieldingRootId) -> Result<usize, YieldingResumeFailure> {
        let (wrapper, slot, generation) = root.resident_parts();
        if wrapper != NonZeroU64::MIN {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        self.roots
            .get(slot)
            .filter(|(expected, _)| *expected == generation)
            .and_then(|(_, index)| *index)
            .ok_or(YieldingResumeFailure::InvalidRoot)
    }
    fn retain(&mut self, word: ExecutionWord) -> YieldingRootId {
        let slot = if let Some((slot, index)) = self.free.pop() {
            self.resident.words[index] = word;
            let generation = NonZeroU64::new(
                self.roots[slot]
                    .0
                    .get()
                    .checked_add(1)
                    .expect("root generation"),
            )
            .unwrap();
            self.roots[slot] = (generation, Some(index));
            slot
        } else {
            let index = self.resident.words.len();
            self.resident.words.push(word);
            let slot = self.roots.len();
            self.roots.push((NonZeroU64::MIN, Some(index)));
            slot
        };
        YieldingRootId::from_resident_parts(NonZeroU64::MIN, slot, self.roots[slot].0)
    }
    fn with_root<R>(
        &self,
        root: YieldingRootId,
        read: impl for<'view> FnOnce(
            dreamvm_term::RegionSetTermRef<'view>,
        )
            -> Result<R, dreamvm_term::RegionSetTermProjectionRejection>,
    ) -> Result<R, YieldingResumeFailure> {
        let index = self.root_index(root)?;
        let word = self.resident.words[index];
        self.resident
            .owner
            .with_term_ref(&self.resident.lease, word, read)
            .map_err(|_| YieldingResumeFailure::InvalidRoot)?
            .map_err(|_| YieldingResumeFailure::Projection)
    }
}
impl YieldingResumeDestination for UnsignedDestination {
    fn binary_len(&mut self, root: YieldingRootId) -> Result<Option<usize>, YieldingResumeFailure> {
        self.with_root(root, |value| value.binary_len())
    }
    fn copy_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure> {
        self.with_root(root, |value| value.copy_binary_window(start, destination))
    }
    fn visit_binary_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowVisitor,
    ) -> Result<bool, YieldingResumeFailure> {
        self.with_root(root, |value| {
            value.with_binary_window(start, len, |bytes| visitor.visit(bytes))
        })
        .map(|window| window.is_some())
    }
    fn integer_sign_magnitude(
        &mut self,
        root: YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, YieldingResumeFailure> {
        self.with_root(root, |value| value.integer_sign_magnitude())
    }
    fn copy_integer_limb_window(
        &mut self,
        root: YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        self.with_root(root, |value| {
            value.copy_integer_limb_window(start, destination)
        })
    }
    fn atom_identity(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, YieldingResumeFailure> {
        self.with_root(root, |value| value.as_atom())
    }
    fn install_term_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[YieldingRootId],
        target: YieldingBuildTarget,
    ) -> Result<(), YieldingResumeFailure> {
        assert!(
            local_roots.is_empty(),
            "unsigned codecs build a rootless scalar result"
        );
        assert_eq!(target, YieldingBuildTarget::Return);
        let word = self.resident.install(plan, &[]);
        self.result = Some(Ok(self.resident.project(word)));
        Ok(())
    }
    fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
        self.result = Some(Err(ExceptionSpec::Badarg));
        Ok(())
    }
    fn install_system_limit(&mut self) -> Result<(), YieldingResumeFailure> {
        self.result = Some(Err(ExceptionSpec::SystemLimit));
        Ok(())
    }
    fn pop_list_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        let index = self.root_index(source)?;
        let mut cursor = self.resident.words[index];
        let mut head = cursor;
        let kind = self
            .resident
            .owner
            .project_owner_list_cell_into(&mut cursor, &mut head)
            .map_err(|_| YieldingResumeFailure::Projection)?;
        match kind {
            dreamvm_term::RegionSetResidentListCell::Nil => Ok(YieldingListCell::Nil),
            dreamvm_term::RegionSetResidentListCell::Improper => Ok(YieldingListCell::Improper),
            dreamvm_term::RegionSetResidentListCell::Cons => {
                self.resident.words[index] = cursor;
                Ok(YieldingListCell::Cons {
                    head: self.retain(head),
                })
            }
        }
    }
    fn tuple_arity(
        &mut self,
        _tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn retain_tuple_element(
        &mut self,
        _tuple: YieldingRootId,
        _index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn retain_root(
        &mut self,
        source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        let index = self.root_index(source)?;
        Ok(self.retain(self.resident.words[index]))
    }
    fn release_root(&mut self, root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        let index = self.root_index(root)?;
        let (_, slot, _) = root.resident_parts();
        self.roots[slot].1 = None;
        self.free.push((slot, index));
        Ok(())
    }
    fn roots_equal(
        &mut self,
        _left: YieldingRootId,
        _right: YieldingRootId,
        _relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn advance_semantic_pair(
        &mut self,
        left: YieldingRootId,
        right: YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<dreamvm_error::YieldingSemanticStep, YieldingResumeFailure> {
        if matches!(
            purpose,
            dreamvm_error::YieldingSemanticPurpose::ExactHash
                | dreamvm_error::YieldingSemanticPurpose::ArithmeticOrder
        ) {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        if work_budget == 0 {
            return Ok(dreamvm_error::YieldingSemanticStep::Pending { reductions: 0 });
        }
        let left = self.resident.words[self.root_index(left)?];
        let right = self.resident.words[self.root_index(right)?];
        let result = self
            .resident
            .owner
            .with_term_ref(&self.resident.lease, left, |left| {
                self.resident
                    .owner
                    .with_term_ref(&self.resident.lease, right, |right| {
                        use dreamvm_error::{
                            YieldingSemanticPurpose as P, YieldingSemanticResult as R,
                        };
                        match purpose {
                            P::ExactEquality => left.exact_equal(&right).map(R::Equality),
                            P::ArithmeticOrder => {
                                unreachable!("scheduler arithmetic service required")
                            }
                            P::TotalOrder => left.total_cmp(&right).map(R::Ordering),
                            P::ExactHash => {
                                unreachable!("rejected unsupported hash before source loans")
                            }
                        }
                    })
            })
            .map_err(|_| YieldingResumeFailure::Projection)?
            .map_err(|_| YieldingResumeFailure::Projection)?
            .map_err(|_| YieldingResumeFailure::Projection)?;
        Ok(dreamvm_error::YieldingSemanticStep::Ready {
            result,
            reductions: 0,
        })
    }
    fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn small_integer(
        &mut self,
        root: YieldingRootId,
    ) -> Result<Option<i64>, YieldingResumeFailure> {
        self.with_root(root, |value| Ok(value.as_small()))
    }
    fn install_map_snapshot_step(
        &mut self,
        _snapshot: YieldingMapSnapshotId,
        _accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn install_return_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
    fn install_length_badarg(
        &mut self,
        _original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
}
fn drive_unsigned(
    resident: Resident,
    start: dreamvm_error::YieldingBifStart,
) -> Result<Term, ExceptionSpec> {
    drive_with_reductions(resident, start).0
}

pub fn call_with_reductions(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    args: &[Term],
) -> (Result<Term, ExceptionSpec>, u64) {
    let (resident, dispatch) = dispatch(table, module, function, args);
    match dispatch {
        Dispatch::Complete(result) => (result, 0),
        Dispatch::Yielding(start) => drive_with_reductions(resident, start),
    }
}

fn drive_with_reductions(
    resident: Resident,
    start: dreamvm_error::YieldingBifStart,
) -> (Result<Term, ExceptionSpec>, u64) {
    assert_eq!(start.map_snapshot_seed_count(), 0);
    let count = start.root_seed_count();
    let roots = (0..count)
        .map(|index| {
            let YieldingRootSeed::Argument(argument) =
                start.root_seed(index).expect("declared root")
            else {
                panic!("unsigned codecs retain only actual arguments");
            };
            assert!(argument < resident.words.len());
            (NonZeroU64::MIN, Some(argument))
        })
        .collect();
    let ids = (0..count)
        .map(|index| YieldingRootId::from_resident_parts(NonZeroU64::MIN, index, NonZeroU64::MIN))
        .collect::<Vec<_>>();
    let mut continuation = start.bind(&ids, &[]).expect("qualified root seed cohort");
    let mut destination = UnsignedDestination {
        resident,
        roots,
        free: Vec::new(),
        result: None,
    };
    let mut reductions = 0u64;
    for _ in 0..256 {
        match continuation
            .resume(&mut YieldingResumeContext::new(&mut destination))
            .expect("current resident codec sources")
        {
            YieldingBifStep::Yielded {
                reductions: charged,
            } => {
                reductions += u64::from(charged);
                assert!(destination.result.is_none());
            }
            YieldingBifStep::Complete {
                reductions: charged,
            } => {
                reductions += u64::from(charged);
                return (
                    destination.result.expect("installed codec terminal"),
                    reductions,
                );
            }
            _ => panic!("unsigned codecs do not install asynchronous traps"),
        }
    }
    panic!("unsigned codec exceeded bounded test slices")
}

/// Exercise the actual registered provider and existing resident fixture. The
/// rejecting backend checks only the native admission transaction; it is not
/// a VM, scheduler, root-bank model or automatic continuation retry.
pub fn assert_comparison_terminal_transaction(function: &str, expected: bool) {
    let table = dreamvm_bif_erlang::BifTable::new();
    for rejection in [
        None,
        Some(NativeCallBackendRejection::Allocation),
        Some(NativeCallBackendRejection::Invariant),
    ] {
        let resident = RefCell::new(Resident::new(&[
            Term::SmallInteger(1),
            Term::Float(erly_etf::EtfFloat::try_from(1.0).unwrap()),
        ]));
        let original_words = resident.borrow().words.clone();
        let brand = NativeCallBrand::new();
        let mut terminal = Terminal {
            pins: Vec::new(),
            pending: None,
            build_rejection: rejection,
            build_attempts: 0,
        };
        let returned = {
            let arguments = Arguments(&resident);
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut call = NativeCall::from_backend(&brand, &mut terminal);
            let bif = table.lookup("erlang", function, 2).unwrap();
            let outcome = table.dispatch(bif, &mut call, args).unwrap();
            let returned = match outcome {
                NativeOutcome::Return(_) => true,
                NativeOutcome::Except(_) => false,
                other => panic!("unexpected comparison transaction: {other:?}"),
            };
            assert!(call.terminal_installed());
            assert_eq!(call.take_extra_reductions(), 0);
            returned
        };
        assert_eq!(returned, rejection.is_none());
        assert_eq!(terminal.build_attempts, 1);
        assert!(terminal.pins.is_empty());
        assert_eq!(resident.borrow().words, original_words);
        if returned {
            let (result, exception_value) = terminal.finish(&mut resident.into_inner());
            assert_eq!(
                result.unwrap(),
                atom(if expected { "true" } else { "false" })
            );
            assert!(exception_value.is_none());
        } else {
            let (result, exception_value) = terminal.finish(&mut resident.into_inner());
            match rejection.unwrap() {
                NativeCallBackendRejection::Allocation => {
                    assert!(matches!(result, Err(ExceptionSpec::SystemLimit)));
                }
                NativeCallBackendRejection::Invariant => {
                    assert!(matches!(result, Err(ExceptionSpec::RustPanic)));
                }
            }
            assert!(exception_value.is_none());
        }
    }
}
