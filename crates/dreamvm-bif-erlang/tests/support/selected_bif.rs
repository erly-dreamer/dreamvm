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
            .map_err(BifArgAccessRejection::Resident)
    }
}

enum PendingTerminal {
    Argument(usize),
    Build {
        arguments: Vec<usize>,
        pins: Vec<usize>,
        plan: PreparedTermBuildPlan,
    },
    Exception(ExceptionSpec),
}
struct Terminal {
    pins: Vec<RegionSetPinnedTerm>,
    pending: Option<PendingTerminal>,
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
            let value = builder.existing(roots[0])?;
            builder.select_result(value)
        })
        .expect("exact pin return plan");
        self.install_return_build(&[], &[index], plan).is_ok()
    }
    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: &[usize],
        plan: PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        self.pending = Some(PendingTerminal::Build {
            arguments: arguments.to_vec(),
            pins: pins.to_vec(),
            plan,
        });
        Ok(())
    }
    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        _value: Option<RegionSetPinnedTerm>,
    ) -> bool {
        self.pending = Some(PendingTerminal::Exception(exception));
        true
    }
    fn finish(mut self, resident: &mut Resident) -> Result<Term, ExceptionSpec> {
        match self.pending.take().expect("one installed terminal") {
            PendingTerminal::Exception(exception) => Err(exception),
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
        }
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
    let resident = RefCell::new(Resident::new(args));
    let backend = Arguments(&resident);
    let brand = NativeCallBrand::new();
    let mut terminal = Terminal {
        pins: Vec::new(),
        pending: None,
    };
    let outcome = {
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        let arguments = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        let bif = table
            .lookup(module, function, args.len() as u32)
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
    drop(backend);
    let mut resident = resident.into_inner();
    let result = match outcome {
        Some(start) => {
            assert!(terminal.pending.is_none());
            Dispatch::Yielding(start)
        }
        None => Dispatch::Complete(terminal.finish(&mut resident)),
    };
    (resident, result)
}

pub fn call(
    table: &dreamvm_bif_erlang::BifTable,
    module: &str,
    function: &str,
    args: &[Term],
) -> Result<Term, ExceptionSpec> {
    match dispatch(table, module, function, args).1 {
        Dispatch::Complete(result) => result,
        Dispatch::Yielding(_) => panic!("{module}:{function} requires a continuation driver"),
    }
}
