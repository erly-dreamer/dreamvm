//! Direct selected evidence for the Unix private device-cwd NIF boundary.

#![cfg(all(unix, feature = "term-heap-kernel-migration"))]

use core::convert::Infallible;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, BifVisibility, ExceptionSpec, NativeCall, NativeCallBackend,
    NativeCallBackendRejection, NativeCallBrand, NativeOutcome, RegionTermRefPairVisitor,
    RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_term::{
    ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
    RegionSetPinnedTerm, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};
use erly_symbols::Atom;

struct ResidentArg {
    owner: RegionSetOwner,
    lease: SchedulerTermLease,
    word: ExecutionWord,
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
        _right: usize,
        _visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange {
            index: left,
            len: 1,
        })
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index == 0 {
            Ok(1)
        } else {
            Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
        }
    }
}

#[derive(Default)]
struct RecordingCall {
    built: bool,
    exception: Option<ExceptionSpec>,
}

impl NativeCallBackend for RecordingCall {
    fn retain_pin(
        &mut self,
        _value: RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
    }

    fn install_return_argument(&mut self, _index: usize) -> bool {
        false
    }

    fn install_return_term(&mut self, _value: RegionSetPinnedTerm) -> bool {
        false
    }

    fn install_return_atom(&mut self, _value: Atom) -> bool {
        false
    }

    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: &[usize],
        _plan: PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        assert!(arguments.is_empty());
        assert!(pins.is_empty());
        self.built = true;
        Ok(())
    }

    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        _value: Option<RegionSetPinnedTerm>,
    ) -> bool {
        self.exception = Some(exception);
        true
    }
}

enum Argument {
    Small(i64),
    Atom,
}

fn resident_argument(argument: Argument) -> ResidentArg {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime
        .claim_term_domain_owner()
        .expect("test owns one term domain");
    let mut owner = RegionSetOwner::new_empty(&lease).expect("test owns one resident region");
    let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = match argument {
            Argument::Small(value) => builder.small(value)?,
            Argument::Atom => builder.atom(Atom::known("bad_drive"))?,
        };
        builder.select_result(value)
    })
    .expect("fixture build plan")
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .expect("empty root map"),
    )
    .expect("fixture preparation");
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .expect("fixture installation")
        .exported_root;
    ResidentArg { owner, lease, word }
}

fn invoke(argument: Argument) -> (bool, Option<ExceptionSpec>) {
    let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
    let registration = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .find(|entry| {
            entry.native_impl == "dreamvm-bif-file"
                && entry.module == "prim_file"
                && entry.function == "get_device_cwd_nif"
                && entry.arity == 1
        })
        .expect("selected private device-cwd registration");
    assert_eq!(registration.visibility, BifVisibility::PrivateNif);

    let brand = NativeCallBrand::new();
    let source = resident_argument(argument);
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &source));
    let mut terminal = RecordingCall::default();
    let returned = {
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        matches!(
            (registration.func)(&mut call, args),
            NativeOutcome::Return(_) | NativeOutcome::Except(_)
        )
    };
    assert!(returned);
    (terminal.built, terminal.exception)
}

#[test]
fn selected_device_cwd_checks_c_int_before_unix_result() {
    for value in [i64::from(i32::MIN), 1, i64::from(i32::MAX)] {
        assert_eq!(invoke(Argument::Small(value)), (true, None));
    }
    for value in [i64::from(i32::MIN) - 1, i64::from(i32::MAX) + 1] {
        assert_eq!(
            invoke(Argument::Small(value)),
            (false, Some(ExceptionSpec::Badarg))
        );
    }
    assert_eq!(invoke(Argument::Atom), (false, Some(ExceptionSpec::Badarg)));
}
