//! Direct selected-terminal evidence for `erlang:list_to_tuple/1`.

#![cfg(feature = "term-heap-kernel-migration")]

use core::convert::Infallible;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend,
    NativeCallBackendRejection, NativeCallBrand, NativeOutcome, RegionTermRefPairVisitor,
    RegionTermRefVisitor, TermScope, TermScopeBackend,
};

struct ResidentArg {
    owner: dreamvm_term::RegionSetOwner,
    lease: dreamvm_term::SchedulerTermLease,
    word: dreamvm_term::ExecutionWord,
}

impl TermScopeBackend for ResidentArg {
    fn argument_count(&self) -> usize {
        1
    }

    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        if index != 0 {
            return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
        }
        self.owner
            .with_term_ref(&self.lease, self.word, |value| visitor.visit(value))
            .map_err(BifArgAccessRejection::Resident)
    }

    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        if left != 0 || right != 0 {
            return Err(BifArgAccessRejection::OutOfRange {
                index: left.max(right),
                len: 1,
            });
        }
        self.owner
            .with_term_ref(&self.lease, self.word, |left| {
                self.owner
                    .with_term_ref(&self.lease, self.word, |right| visitor.visit(left, right))
                    .expect("the same selected argument remains resident")
            })
            .map_err(BifArgAccessRejection::Resident)
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index == 0 {
            Ok(4)
        } else {
            Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
        }
    }
}

#[derive(Clone, Copy)]
enum Input {
    Empty,
    Proper,
    Improper,
    NonList,
}

fn resident_argument(input: Input) -> ResidentArg {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime
        .claim_term_domain_owner()
        .expect("test owns one term domain");
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease)
        .expect("test owns one empty resident region");
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = match input {
            Input::Empty => builder.nil()?,
            Input::Proper => {
                let nil = builder.nil()?;
                let second = builder.small(2)?;
                let tail = builder.cons(second, nil)?;
                let first = builder.small(1)?;
                builder.cons(first, tail)?
            }
            Input::Improper => {
                let tail = builder.small(2)?;
                let first = builder.small(1)?;
                builder.cons(first, tail)?
            }
            Input::NonList => builder.small(1)?,
        };
        builder.select_result(value)
    })
    .expect("fixture build plan")
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .expect("empty root map"),
    )
    .expect("fixture preparation");
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .expect("fixture installation")
        .exported_root;
    ResidentArg { owner, lease, word }
}

#[derive(Default)]
struct RecordingCall {
    retain_failure: Option<NativeCallBackendRejection>,
    build_failure: Option<NativeCallBackendRejection>,
    retained: usize,
    build_count: usize,
    build_pins: Vec<usize>,
    exception: Option<ExceptionSpec>,
}

impl NativeCallBackend for RecordingCall {
    fn retain_pin(
        &mut self,
        _value: dreamvm_term::RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        if let Some(failure) = self.retain_failure {
            return Err(failure);
        }
        let ordinal = self.retained;
        self.retained += 1;
        Ok(ordinal)
    }

    fn install_return_argument(&mut self, _index: usize) -> bool {
        false
    }

    fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
        false
    }

    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: &[usize],
        _plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        assert!(arguments.is_empty());
        self.build_count += 1;
        if let Some(failure) = self.build_failure {
            return Err(failure);
        }
        self.build_pins.extend_from_slice(pins);
        Ok(())
    }

    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        _value: Option<dreamvm_term::RegionSetPinnedTerm>,
    ) -> bool {
        self.exception = Some(exception);
        true
    }
}

fn invoke(input: Input, terminal: &mut RecordingCall) -> bool {
    let table = dreamvm_bif_erlang::BifTable::new();
    let bif = table
        .lookup("erlang", "list_to_tuple", 1)
        .expect("the normal selected BIF table links erlang:list_to_tuple/1");
    let brand = NativeCallBrand::new();
    let argument_backend = resident_argument(input);
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &argument_backend));
    let returned = {
        let mut call = NativeCall::from_backend(&brand, terminal);
        matches!(
            table
                .dispatch(bif, &mut call, args)
                .expect("selected list_to_tuple dispatch contract"),
            NativeOutcome::Return(_)
        )
    };
    returned
}

#[test]
fn selected_conversion_retains_elements_in_order_and_builds_once() {
    let mut terminal = RecordingCall::default();
    assert!(invoke(Input::Proper, &mut terminal));
    assert_eq!(terminal.retained, 2);
    assert_eq!(terminal.build_count, 1);
    assert_eq!(terminal.build_pins, [0, 1]);
    assert_eq!(terminal.exception, None);

    let mut terminal = RecordingCall::default();
    assert!(invoke(Input::Empty, &mut terminal));
    assert_eq!(terminal.retained, 0);
    assert_eq!(terminal.build_count, 1);
    assert!(terminal.build_pins.is_empty());
}

#[test]
fn selected_conversion_rejects_improper_and_non_list_inputs_as_badarg() {
    for input in [Input::Improper, Input::NonList] {
        let mut terminal = RecordingCall::default();
        assert!(!invoke(input, &mut terminal));
        assert_eq!(terminal.build_count, 0);
        assert_eq!(terminal.exception, Some(ExceptionSpec::Badarg));
    }
}

#[test]
fn selected_conversion_preserves_allocation_and_invariant_failures() {
    for (failure, expected) in [
        (
            NativeCallBackendRejection::Allocation,
            ExceptionSpec::SystemLimit,
        ),
        (
            NativeCallBackendRejection::Invariant,
            ExceptionSpec::RustPanic,
        ),
    ] {
        let mut retain = RecordingCall {
            retain_failure: Some(failure),
            ..RecordingCall::default()
        };
        assert!(!invoke(Input::Proper, &mut retain));
        assert_eq!(retain.build_count, 0);
        assert_eq!(retain.exception, Some(expected));

        let mut build = RecordingCall {
            build_failure: Some(failure),
            ..RecordingCall::default()
        };
        assert!(!invoke(Input::Empty, &mut build));
        assert_eq!(build.build_count, 1);
        assert_eq!(build.exception, Some(expected));
    }
}
