//! Direct selected-terminal evidence for OTP's no-probe dynamic-trace tags.

#![cfg(feature = "term-heap-kernel-migration")]

use core::convert::Infallible;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend, NativeCallBrand,
    RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use erly_symbols::Atom;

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
            Ok(1)
        } else {
            Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
        }
    }
}

#[derive(Default)]
struct RecordingCall {
    atom: Option<Atom>,
    exception: Option<ExceptionSpec>,
}

impl NativeCallBackend for RecordingCall {
    fn retain_pin(
        &mut self,
        _value: dreamvm_term::RegionSetPinnedTerm,
    ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
        Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
    }

    fn install_return_argument(&mut self, _index: usize) -> bool {
        false
    }

    fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
        false
    }

    fn install_return_atom(&mut self, value: Atom) -> bool {
        self.atom = Some(value);
        true
    }

    fn install_return_build(
        &mut self,
        _arguments: &[usize],
        _pins: &[usize],
        _plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
        Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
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

enum Argument {
    Atom(&'static str),
    Small(i64),
}

fn resident_argument(argument: Argument) -> ResidentArg {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime
        .claim_term_domain_owner()
        .expect("test owns one term domain");
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease)
        .expect("test owns one empty resident region");
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = match argument {
            Argument::Atom(name) => builder.atom(Atom::known(name))?,
            Argument::Small(value) => builder.small(value)?,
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

fn call(function: &str, argument: Argument) -> (Option<String>, Option<ExceptionSpec>) {
    let table = dreamvm_bif_erlang::BifTable::new();
    assert!(
        table.lookup("erlang", function, 1).is_some(),
        "selected runtime table must resolve erlang:{function}/1"
    );
    let registration = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
        .find(|entry| {
            entry.native_impl == "dreamvm-bif-erlang"
                && entry.module == "erlang"
                && entry.function == function
                && entry.arity == 1
        })
        .unwrap_or_else(|| panic!("missing selected erlang:{function}/1"));
    let brand = NativeCallBrand::new();
    let argument_backend = resident_argument(argument);
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &argument_backend));
    let mut terminal = RecordingCall::default();
    let terminal_outcome = {
        let mut call = NativeCall::from_backend(&brand, &mut terminal);
        matches!(
            (registration.func)(&mut call, args),
            dreamvm_bif_traits::NativeOutcome::Return(_)
                | dreamvm_bif_traits::NativeOutcome::Except(_)
        )
    };
    assert!(terminal_outcome);
    (
        terminal.atom.map(|atom| atom.as_str().to_owned()),
        terminal.exception,
    )
}

#[test]
fn selected_spread_accepts_both_booleans_and_rejects_other_terms() {
    assert_eq!(
        call("dt_spread_tag", Argument::Atom("true")),
        (Some("true".to_owned()), None)
    );
    assert_eq!(
        call("dt_spread_tag", Argument::Atom("false")),
        (Some("true".to_owned()), None)
    );
    assert_eq!(
        call("dt_spread_tag", Argument::Atom("undefined")),
        (None, Some(ExceptionSpec::Badarg))
    );
    assert_eq!(
        call("dt_spread_tag", Argument::Small(1)),
        (None, Some(ExceptionSpec::Badarg))
    );
}

#[test]
fn selected_restore_accepts_only_true() {
    assert_eq!(
        call("dt_restore_tag", Argument::Atom("true")),
        (Some("true".to_owned()), None)
    );
    assert_eq!(
        call("dt_restore_tag", Argument::Atom("false")),
        (None, Some(ExceptionSpec::Badarg))
    );
    assert_eq!(
        call("dt_restore_tag", Argument::Atom("undefined")),
        (None, Some(ExceptionSpec::Badarg))
    );
    assert_eq!(
        call("dt_restore_tag", Argument::Small(1)),
        (None, Some(ExceptionSpec::Badarg))
    );
}
