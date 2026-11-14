use super::*;
use crate::cost::{
    BifSchedule, DeclaredBifCostProvenance, NativeAuthoringSurface, ReductionChargeOwner,
};
use core::any::Any;
use core::cell::Cell;
use dreamvm_term as term_crate;
use std::sync::Arc;

struct TestResource;

impl dreamvm_term::ErasedResource for TestResource {
    fn is_closed(&self) -> bool {
        false
    }

    fn force_close(&self) {}

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct EmptyArgs;

struct OneArg;

struct ResidentArgs {
    owner: dreamvm_term::RegionSetOwner,
    lease: dreamvm_term::SchedulerTermLease,
    word: dreamvm_term::ExecutionWord,
}

#[derive(Default)]
struct RecordingCall {
    immediate_returns: bool,
    decode_enabled: bool,
    decoded_input: Option<dreamvm_term::RegionSetBinaryInput>,
    returned_small: Option<i64>,
    returned_nil: bool,
    current_pid: Option<Pid>,
    returned_current_pid: bool,
    returned: bool,
    returned_terms: Vec<RegionSetPinnedTerm>,
    retained_pins: Vec<RegionSetPinnedTerm>,
    build_pin_ordinals: Vec<usize>,
    built: bool,
    retain_failure: Option<NativeCallBackendRejection>,
    build_failure: Option<NativeCallBackendRejection>,
    exception: Option<ExceptionSpec>,
    exception_values: Vec<RegionSetPinnedTerm>,
}

impl TermScopeBackend for EmptyArgs {
    fn argument_count(&self) -> usize {
        0
    }

    fn with_argument(
        &self,
        index: usize,
        _visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
    }

    fn with_argument_pair(
        &self,
        left: usize,
        _right: usize,
        _visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange {
            index: left,
            len: 0,
        })
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
    }
}

impl TermScopeBackend for OneArg {
    fn argument_count(&self) -> usize {
        1
    }

    fn with_argument(
        &self,
        _index: usize,
        _visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::BackendInvariant)
    }

    fn with_argument_pair(
        &self,
        _left: usize,
        _right: usize,
        _visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::BackendInvariant)
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index == 0 {
            Ok(5)
        } else {
            Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
        }
    }
}

impl TermScopeBackend for ResidentArgs {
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
                    .expect("the same admitted root remains valid")
            })
            .map_err(BifArgAccessRejection::Resident)
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index != 0 {
            return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
        }
        self.owner
            .with_term_ref(&self.lease, self.word, |value| {
                value.bounded_structural_len(crate::cost::BIF_COST_LIST_CELL_LIMIT)
            })
            .map_err(BifArgAccessRejection::Resident)?
            .map_err(|_| BifArgAccessRejection::BackendInvariant)
    }
}

impl NativeCallBackend for RecordingCall {
    fn install_return_etf_decode(
        &mut self,
        input: dreamvm_term::RegionSetBinaryInput,
        _options: dreamvm_error::YieldingEtfDecodeOptions,
        _has_options: bool,
    ) -> bool {
        if !self.decode_enabled || self.returned {
            return false;
        }
        self.decoded_input = Some(input);
        self.returned = true;
        true
    }

    fn retain_pin(
        &mut self,
        value: RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        if let Some(failure) = self.retain_failure {
            return Err(failure);
        }
        let ordinal = self.retained_pins.len();
        self.retained_pins.push(value);
        Ok(ordinal)
    }

    fn install_return_argument(&mut self, index: usize) -> bool {
        self.returned = index == 0;
        self.returned
    }

    fn install_return_small(&mut self, value: i64) -> bool {
        if !self.immediate_returns {
            return false;
        }
        self.returned_small = Some(value);
        true
    }
    fn install_return_current_pid(&mut self, value: &Pid) -> bool {
        if !self
            .current_pid
            .as_ref()
            .is_some_and(|current| current.same_internal_identity(value))
        {
            return false;
        }
        self.returned_current_pid = true;
        true
    }

    fn install_return_nil(&mut self) -> bool {
        if !self.immediate_returns {
            return false;
        }
        self.returned_nil = true;
        true
    }

    fn install_return_term(&mut self, value: RegionSetPinnedTerm) -> bool {
        self.returned_terms.push(value);
        true
    }

    fn install_return_build(
        &mut self,
        arguments: &[usize],
        pins: Vec<usize>,
        _plan: PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        self.build_pin_ordinals = pins;
        if let Some(failure) = self.build_failure {
            return Err(failure);
        }
        self.built = (arguments == [0] && self.build_pin_ordinals.is_empty())
            || (arguments.is_empty()
                && self
                    .build_pin_ordinals
                    .iter()
                    .all(|ordinal| *ordinal < self.retained_pins.len()));
        self.built
            .then_some(())
            .ok_or(NativeCallBackendRejection::Invariant)
    }

    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        value: Option<RegionSetPinnedTerm>,
    ) -> bool {
        self.exception = Some(exception);
        self.exception_values.extend(value);
        true
    }
}

fn echo_argument<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_argument(args, 0) {
        Ok(outcome) => outcome,
        Err(rejection) => panic!("reserved echo return rejected: {rejection:?}"),
    }
}

const _: BifFn = echo_argument;

fn resident_binary(bytes: Vec<u8>) -> ResidentArgs {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    ResidentArgs { owner, lease, word }
}

fn resident_bitstring(bytes: Vec<u8>, bit_len: u64) -> ResidentArgs {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let payload = dreamvm_term::OwnedBitstringBytes::try_from_vec(bytes, bit_len)
            .expect("valid partial bitstring fixture");
        let bitstring = builder.bitstring(payload)?;
        builder.select_result(bitstring)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    ResidentArgs { owner, lease, word }
}

#[test]
fn prepared_bitstring_ranges_keep_partial_tail_for_split_binary() {
    let resident = resident_bitstring(vec![0xaa, 0xb8], 13);
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    args.with_term_ref(0, |value| {
        assert!(value.prepare_binary_part_range(0, 1).unwrap().is_none());
        assert!(value.prepare_bitstring_range(0, 8).unwrap().is_some());
        assert!(value.prepare_bitstring_range(8, 5).unwrap().is_some());
        assert!(value.prepare_bitstring_range(8, 6).unwrap().is_none());
    })
    .unwrap();
}

fn resident_pid() -> (ResidentArgs, Pid) {
    let identity = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = identity.mint_pid(17, 3).expect("fixture PID");
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let expected = pid.clone();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.pid(expected)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    (ResidentArgs { owner, lease, word }, pid)
}

fn resident_port() -> (ResidentArgs, Port) {
    let identity = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let port = identity.mint_port(19).expect("fixture port");
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let expected = port.clone();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.port(expected)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    (ResidentArgs { owner, lease, word }, port)
}

fn resident_reference() -> (ResidentArgs, Ref) {
    let identity = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let reference = identity.mint_ref([23, 0, 0]).expect("fixture reference");
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let expected = reference.clone();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.reference(expected)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    (ResidentArgs { owner, lease, word }, reference)
}

fn resident_magic_reference() -> (ResidentArgs, Ref) {
    let identity = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let reference = identity
        .mint_magic_ref(dreamvm_term::magic_ref_counter_words(29))
        .expect("fixture magic reference");
    let payload = MagicPayload::new(Arc::new(31_u64));
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let expected = reference.clone();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.magic_reference(expected, payload)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    (ResidentArgs { owner, lease, word }, reference)
}

fn resident_resource() -> (ResidentArgs, dreamvm_term::ResourceRef) {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(TestResource),
        core::any::type_name::<TestResource>(),
    );
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let expected = resource.clone();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.resource(expected)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    (ResidentArgs { owner, lease, word }, resource)
}

fn resident_list(elements: usize, improper_tail: Option<i64>) -> ResidentArgs {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let mut tail = match improper_tail {
            Some(value) => builder.small(value)?,
            None => builder.nil()?,
        };
        for value in (0..elements).rev() {
            let value = builder.small(i64::try_from(value).unwrap())?;
            tail = builder.cons(value, tail)?;
        }
        builder.select_result(tail)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
        term_crate::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    ResidentArgs { owner, lease, word }
}

#[test]
fn empty_argument_cohort_uses_lexical_scope() {
    let brand = NativeCallBrand::new();
    let backend = EmptyArgs;
    let scope = TermScope::from_backend(&brand, &backend);
    let args = BifArgs::from_scope(scope);

    assert!(args.is_empty());
    assert_eq!(bif_cost_arg_len(args, 0), 1);
}

#[test]
fn term_ref_facade_lends_scoped_binary_bytes_and_windows() {
    let expected = (0_u8..65).collect::<Vec<_>>();
    let resident = resident_binary(expected.clone());
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let callbacks = Cell::new(0_usize);

    args.with_term_ref(0, |binary| {
        assert_eq!(binary.bitstring_bit_len().unwrap(), Some(520));
        assert_eq!(
            binary
                .with_binary_bytes(|bytes| {
                    callbacks.set(callbacks.get() + 1);
                    bytes.to_vec()
                })
                .unwrap(),
            Some(expected.clone())
        );
        assert_eq!(
            binary
                .with_binary_window(7, 4, |bytes| {
                    callbacks.set(callbacks.get() + 1);
                    bytes.to_vec()
                })
                .unwrap(),
            Some(expected[7..11].to_vec())
        );
        let before = callbacks.get();
        assert_eq!(
            binary
                .with_binary_window(64, 2, |_| callbacks.set(callbacks.get() + 1))
                .unwrap(),
            None
        );
        assert_eq!(callbacks.get(), before);
    })
    .unwrap();
    assert_eq!(callbacks.get(), 2);
}

#[test]
fn prepared_binary_part_range_is_bound_to_its_native_call() {
    let resident = resident_binary((0_u8..65).collect());
    let source_brand = NativeCallBrand::new();
    let source_args = BifArgs::from_scope(TermScope::from_backend(&source_brand, &resident));
    let empty = EmptyArgs;
    let destination_args = BifArgs::from_scope(TermScope::from_backend(&source_brand, &empty));
    let mut recording = RecordingCall::default();
    {
        let mut call = NativeCall::from_backend(&source_brand, &mut recording);
        let outcome = source_args
            .with_term_ref(0, |binary| {
                let range = binary
                    .prepare_binary_part_range(1, 2)
                    .expect("the resident binary source remains valid")
                    .expect("a whole-byte in-bounds range is accepted");
                call.return_built(destination_args, &[], move |builder| {
                    let part = builder.binary_part_range(range)?;
                    builder.select(part)
                })
            })
            .unwrap()
            .expect("the originating call accepts its prepared range");
        assert!(matches!(outcome, NativeOutcome::Return(_)));
    }
    assert!(recording.built);

    let foreign_brand = NativeCallBrand::new();
    let foreign_args = BifArgs::from_scope(TermScope::from_backend(&foreign_brand, &empty));
    let mut foreign_recording = RecordingCall::default();
    {
        let mut foreign_call = NativeCall::from_backend(&foreign_brand, &mut foreign_recording);
        let rejection = source_args
            .with_term_ref(0, |binary| {
                let range = binary
                    .prepare_binary_part_range(1, 2)
                    .expect("the resident binary source remains valid")
                    .expect("a whole-byte in-bounds range is accepted");
                foreign_call.return_built(foreign_args, &[], move |builder| {
                    let part = builder.binary_part_range(range)?;
                    builder.select(part)
                })
            })
            .unwrap();
        assert!(matches!(
            rejection,
            Err(NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm
            ))
        ));
    }
    assert!(!foreign_recording.built);
    assert!(!foreign_recording.returned);
    assert!(foreign_recording.returned_terms.is_empty());
    assert!(foreign_recording.exception.is_none());
}

#[test]
fn term_ref_facade_lends_canonical_pid_identity() {
    let (resident, expected) = resident_pid();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let callbacks = Cell::new(0_usize);

    let projected = args
        .with_term_ref(0, |pid| {
            pid.with_pid(|actual| {
                callbacks.set(callbacks.get() + 1);
                actual.clone()
            })
        })
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(projected, expected);
    assert_eq!(callbacks.get(), 1);
}

#[test]
fn term_ref_facade_projects_port_and_lends_ordinary_reference_identity() {
    let (resident, expected) = resident_port();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    assert_eq!(
        args.with_term_ref(0, |port| port.as_port())
            .unwrap()
            .unwrap()
            .unwrap(),
        expected
    );

    let (resident, expected) = resident_reference();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let callbacks = Cell::new(0_usize);
    let projected = args
        .with_term_ref(0, |reference| {
            reference.with_ordinary_ref(|actual| {
                callbacks.set(callbacks.get() + 1);
                actual.clone()
            })
        })
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(projected, expected);
    assert_eq!(callbacks.get(), 1);
}

#[test]
fn node_container_projection_returns_only_identity_node_or_local_resource() {
    let (resident, expected) = resident_pid();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    assert_eq!(
        args.with_term_ref(0, |value| value.node_container_node())
            .unwrap()
            .unwrap()
            .unwrap(),
        LexicalNodeContainer::IdentityNode(expected.node_atom())
    );

    let (resident, expected) = resident_port();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    assert_eq!(
        args.with_term_ref(0, |value| value.node_container_node())
            .unwrap()
            .unwrap()
            .unwrap(),
        LexicalNodeContainer::IdentityNode(expected.node_atom())
    );

    for (resident, expected) in [resident_reference(), resident_magic_reference()] {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        assert_eq!(
            args.with_term_ref(0, |value| value.node_container_node())
                .unwrap()
                .unwrap()
                .unwrap(),
            LexicalNodeContainer::IdentityNode(expected.node_atom())
        );
    }

    let (resident, _resource) = resident_resource();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    assert_eq!(
        args.with_term_ref(0, |value| value.node_container_node())
            .unwrap()
            .unwrap()
            .unwrap(),
        LexicalNodeContainer::LocalResource
    );
}

#[test]
fn resource_projection_borrows_payload_and_destination_build_owns_exact_arc() {
    let (resident, expected) = resident_resource();
    let strong_before = expected.strong_count();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let projected_type = args
        .with_term_ref(0, |resource| {
            resource.with_resource(|resource| {
                assert_eq!(resource.type_name(), core::any::type_name::<TestResource>());
                resource.with_downcast::<TestResource, _>(|_| resource.type_name())
            })
        })
        .unwrap()
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(projected_type, core::any::type_name::<TestResource>());
    assert_eq!(expected.strong_count(), strong_before);

    let empty = EmptyArgs;
    let empty_args = BifArgs::from_scope(TermScope::from_backend(&brand, &empty));
    let mut recording = RecordingCall::default();
    let mut call = NativeCall::from_backend(&brand, &mut recording);
    let outcome = call
        .return_built(empty_args, &[], |builder| {
            let value = builder.resource(expected.clone())?;
            let size = builder.small(2)?;
            let map = builder
                .ordered_atom_map(&[(Atom::known("memory"), value), (Atom::known("size"), size)])?;
            builder.select(map)
        })
        .unwrap();
    assert!(matches!(outcome, NativeOutcome::Return(_)));
    assert!(recording.built);
}

#[test]
fn term_ref_list_walk_is_stackless_bounded_and_reports_improper_tail() {
    const DEEP: usize = 20_000;
    let resident = resident_list(DEEP, None);
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let mut expected = 0usize;
    let visit = args
        .with_term_ref(0, |list| {
            list.visit_list(DEEP + 1, |item| match item {
                TermRefListItem::Element(value) => {
                    assert_eq!(value.as_small(), Some(i64::try_from(expected).unwrap()));
                    expected += 1;
                    true
                }
                TermRefListItem::ImproperTail(_) => panic!("proper fixture has no tail"),
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(visit, RegionSetListVisit::Proper { elements: DEEP });
    assert_eq!(expected, DEEP);

    let resident = resident_list(4, Some(99));
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let mut tail = None;
    let visit = args
        .with_term_ref(0, |list| {
            list.visit_list(8, |item| {
                if let TermRefListItem::ImproperTail(value) = item {
                    tail = value.as_small();
                }
                true
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(visit, RegionSetListVisit::Improper { elements: 4 });
    assert_eq!(tail, Some(99));

    let visit = args
        .with_term_ref(0, |list| list.visit_list(2, |_| true))
        .unwrap()
        .unwrap();
    assert_eq!(visit, RegionSetListVisit::Limit { elements: 2 });
}

#[test]
fn selected_term_walk_crosses_a_deep_list_without_a_depth_cap() {
    const DEEP: usize = 20_000;
    let resident = resident_list(DEEP, None);
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
    let walk = args
        .with_term_ref(0, |list| {
            list.walk_selected(|event| match event {
                TermRefWalkEvent::Enter { value, .. } => {
                    if value.with_cons(|_, _| ()).unwrap().is_some() {
                        RegionSetTermWalkControl::ListCell
                    } else {
                        RegionSetTermWalkControl::Skip
                    }
                }
                TermRefWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        walk,
        RegionSetTermWalkVisit::Complete {
            entered: DEEP * 2 + 1
        }
    );
}

#[test]
fn explicit_selected_cost_wins_over_overlay() {
    let metadata = BifCostMetadata::declared(
        DeclaredBifCostProvenance::Explicit,
        ReductionChargeOwner::DispatchDescriptor,
        BifSchedule::Normal,
        NativeAuthoringSurface::DreamBif,
        crate::cost::DeclaredBifCostKind::Literal,
        Some("7"),
    );
    let resolved = resolve_bif_cost(
        EmbeddedBifCostOverlay::EMPTY,
        "erlang",
        "abs",
        1,
        "dreamvm-bif-erlang",
        "dreamvm_bif_erlang::arith",
        BifCostModel::Constant(7),
        metadata,
    );

    assert_eq!(resolved.model.constant(), Some(7));
    assert_eq!(
        resolved.provenance,
        ResolvedBifCostProvenance::SourceExplicit
    );
}

#[test]
fn lexical_facades_are_thread_bound() {
    trait AmbiguousIfSend<Marker> {
        fn check() {}
    }
    struct InvalidSend;
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<InvalidSend> for T {}

    let _ = <TermScope<'static> as AmbiguousIfSend<_>>::check;
    let _ = <TermRef<'static> as AmbiguousIfSend<_>>::check;
    let _ = <BifArgs<'static> as AmbiguousIfSend<_>>::check;
    let _ = <NativeCall<'static> as AmbiguousIfSend<_>>::check;
    let _ = <NativePinned<'static> as AmbiguousIfSend<_>>::check;

    trait AmbiguousIfClone<Marker> {
        fn check() {}
    }
    struct InvalidClone;
    impl<T: ?Sized> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<InvalidClone> for T {}
    let _ = <NativePinned<'static> as AmbiguousIfClone<_>>::check;
}

#[test]
fn native_call_accepts_only_its_exact_cohort_and_one_terminal() {
    let argument_brand = NativeCallBrand::new();
    let foreign_brand = NativeCallBrand::new();
    let arguments = OneArg;
    let args = BifArgs::from_scope(TermScope::from_backend(&argument_brand, &arguments));
    let mut recording = RecordingCall::default();
    let mut foreign_call = NativeCall::from_backend(&foreign_brand, &mut recording);

    assert!(matches!(
        foreign_call.return_argument(args, 0),
        Err(NativeCallInstallRejection::ForeignCall)
    ));

    let mut recording = RecordingCall::default();
    let mut call = NativeCall::from_backend(&argument_brand, &mut recording);
    call.charge_extra_reductions(7);
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call.charge_extra_reductions(11);
        panic!("native body fails after recording work");
    }));
    assert!(panic.is_err());
    assert_eq!(call.take_extra_reductions(), 18);
    assert_eq!(call.take_extra_reductions(), 0);
    call.charge_extra_reductions(u32::MAX);
    call.charge_extra_reductions(1);
    assert_eq!(call.take_extra_reductions(), u32::MAX);
    assert!(matches!(
        call.return_argument(args, 0),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        call.return_argument(args, 0),
        Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
    ));
}

#[test]
fn native_build_seals_before_backend_installation() {
    let brand = NativeCallBrand::new();
    let arguments = OneArg;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
    let mut recording = RecordingCall::default();
    let mut call = NativeCall::from_backend(&brand, &mut recording);

    let outcome = call
        .return_built(args, &[0], |builder| {
            let head = builder.argument(0)?;
            let tail = builder.nil()?;
            let result = builder.cons(head, tail)?;
            builder.select(result)
        })
        .expect("a selected argument root forms a valid list recipe");

    assert!(matches!(outcome, NativeOutcome::Return(_)));
    assert!(recording.built);
}

#[test]
fn named_scalar_returns_use_the_existing_build_terminal() {
    fn assert_returned(outcome: NativeOutcome<'_>) {
        assert!(matches!(outcome, NativeOutcome::Return(_)));
    }

    let brand = NativeCallBrand::new();
    let arguments = EmptyArgs;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));

    let mut atom = RecordingCall::default();
    let original = Atom::from_utf8(b"native_return_atom_owned_decline").unwrap();
    let original_bytes = original.as_str().as_ptr();
    let declined = atom.install_return_atom(original).unwrap_err();
    assert_eq!(declined.as_str().as_ptr(), original_bytes);
    assert_eq!(declined.as_str(), "native_return_atom_owned_decline");
    assert!(!atom.built);
    assert_returned(
        NativeCall::from_backend(&brand, &mut atom)
            .return_atom(args, declined)
            .unwrap(),
    );

    let mut pid = RecordingCall::default();
    assert_returned(
        NativeCall::from_backend(&brand, &mut pid)
            .return_pid(
                args,
                dreamvm_term::Pid::external(erly_symbols::Pid::new(
                    Atom::known("peer@127.0.0.1"),
                    19,
                    0,
                    23,
                )),
            )
            .unwrap(),
    );

    let mut boolean = RecordingCall::default();
    assert_returned(
        NativeCall::from_backend(&brand, &mut boolean)
            .return_bool(args, true)
            .unwrap(),
    );

    let mut small = RecordingCall::default();
    assert_returned(
        NativeCall::from_backend(&brand, &mut small)
            .return_small(args, 17)
            .unwrap(),
    );

    let mut nil = RecordingCall::default();
    assert_returned(
        NativeCall::from_backend(&brand, &mut nil)
            .return_nil(args)
            .unwrap(),
    );

    let mut binary = RecordingCall::default();
    assert_returned(
        NativeCall::from_backend(&brand, &mut binary)
            .return_binary(args, vec![0xde, 0xad])
            .unwrap(),
    );
    assert!(atom.built);
    assert!(pid.built);
    assert!(boolean.built);
    assert!(small.built);
    assert!(nil.built);
    assert!(binary.built);
}

#[test]
fn immediate_small_and_nil_returns_preserve_brand_latch_and_invalid_value() {
    for nil in [false, true] {
        let mut recording = RecordingCall {
            immediate_returns: true,
            build_failure: Some(NativeCallBackendRejection::Allocation),
            ..RecordingCall::default()
        };
        {
            let brand = NativeCallBrand::new();
            let foreign_brand = NativeCallBrand::new();
            let arguments = EmptyArgs;
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut foreign = NativeCall::from_backend(&foreign_brand, &mut recording);
            let refusal = if nil {
                foreign.return_nil(args)
            } else {
                foreign.return_small(args, -17)
            };
            assert!(matches!(
                refusal,
                Err(NativeCallInstallRejection::ForeignCall)
            ));
        }
        assert!(recording.returned_small.is_none());
        assert!(!recording.returned_nil);
        {
            let brand = NativeCallBrand::new();
            let arguments = EmptyArgs;
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            let outcome = if nil {
                call.return_nil(args)
            } else {
                call.return_small(args, -17)
            };
            assert!(matches!(outcome, Ok(NativeOutcome::Return(_))));
            assert!(matches!(
                call.return_nil(args),
                Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
            ));
            assert!(matches!(
                call.return_small(args, 1),
                Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
            ));
        }
        assert_eq!(recording.returned_small, (!nil).then_some(-17));
        assert_eq!(recording.returned_nil, nil);
        assert!(!recording.built);
    }
    // A value beyond the fixnum range skips the immediate terminal and takes
    // the build path, whose integer builder yields a bignum rather than
    // rejecting it.
    for value in [i64::MAX, i64::MIN, dreamvm_term::fixnum::FIXNUM_MAX + 1] {
        let mut recording = RecordingCall {
            immediate_returns: true,
            ..RecordingCall::default()
        };
        {
            let brand = NativeCallBrand::new();
            let arguments = EmptyArgs;
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            assert!(matches!(
                call.return_small(args, value),
                Ok(NativeOutcome::Return(_))
            ));
            assert!(matches!(
                call.return_nil(args),
                Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
            ));
        }
        assert!(recording.returned_small.is_none(), "{value}");
        assert!(recording.built, "{value}");
    }
}

#[test]
fn named_scalar_returns_preserve_foreign_brand_and_latch_laws() {
    let brand = NativeCallBrand::new();
    let foreign_brand = NativeCallBrand::new();
    let arguments = EmptyArgs;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));

    let mut foreign = RecordingCall::default();
    let mut call = NativeCall::from_backend(&foreign_brand, &mut foreign);
    assert!(matches!(
        call.return_atom(args, Atom::known("ok")),
        Err(NativeCallInstallRejection::ForeignCall)
    ));
    assert!(matches!(
        call.raise(ExceptionSpec::SystemLimit),
        Ok(NativeOutcome::Except(_))
    ));

    let mut latched = RecordingCall::default();
    let mut call = NativeCall::from_backend(&brand, &mut latched);
    assert!(matches!(
        call.return_nil(args),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        call.return_bool(args, false),
        Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
    ));
}

#[test]
fn named_scalar_destination_allocation_failure_does_not_latch() {
    let brand = NativeCallBrand::new();
    let arguments = EmptyArgs;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
    let mut rejected = RecordingCall {
        build_failure: Some(NativeCallBackendRejection::Allocation),
        ..RecordingCall::default()
    };
    let mut call = NativeCall::from_backend(&brand, &mut rejected);
    assert!(matches!(
        call.return_binary(args, vec![1, 2, 3]),
        Err(NativeCallInstallRejection::Allocation)
    ));
    assert!(matches!(
        call.raise(ExceptionSpec::SystemLimit),
        Ok(NativeOutcome::Except(_))
    ));
    assert!(!rejected.built);
}

#[test]
fn backend_allocation_and_invariant_rejections_stay_distinct() {
    for (backend, expected) in [
        (
            NativeCallBackendRejection::Allocation,
            NativeCallInstallRejection::Allocation,
        ),
        (
            NativeCallBackendRejection::Invariant,
            NativeCallInstallRejection::BackendInvariant,
        ),
    ] {
        for atom_fallback in [false, true] {
            let brand = NativeCallBrand::new();
            let empty = EmptyArgs;
            let empty_args = BifArgs::from_scope(TermScope::from_backend(&brand, &empty));
            let mut rejected = RecordingCall {
                build_failure: Some(backend),
                ..RecordingCall::default()
            };
            let mut call = NativeCall::from_backend(&brand, &mut rejected);
            let rejection = if atom_fallback {
                call.return_atom(empty_args, Atom::known("ok"))
            } else {
                call.return_nil(empty_args)
            };
            assert_eq!(rejection.unwrap_err(), expected);
            assert!(matches!(
                call.raise(ExceptionSpec::RustPanic),
                Ok(NativeOutcome::Except(_))
            ));
        }
    }

    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let resident = ResidentArgs {
        owner: dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap(),
        lease,
        word: dreamvm_term::execution_word_proof().nil(),
    };
    for (backend, expected) in [
        (
            NativeCallBackendRejection::Allocation,
            NativeCallInstallRejection::Allocation,
        ),
        (
            NativeCallBackendRejection::Invariant,
            NativeCallInstallRejection::BackendInvariant,
        ),
    ] {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let mut rejected = RecordingCall {
            retain_failure: Some(backend),
            ..RecordingCall::default()
        };
        let mut call = NativeCall::from_backend(&brand, &mut rejected);
        let failure = match args.with_term_ref(0, |value| call.pin(value)).unwrap() {
            Ok(_) => panic!("fault-injected pin unexpectedly succeeded"),
            Err(failure) => failure,
        };
        assert_eq!(failure, expected);
        assert!(matches!(
            call.raise(ExceptionSpec::RustPanic),
            Ok(NativeOutcome::Except(_))
        ));
    }
}

#[test]
fn native_pin_is_brand_bound_and_builds_nested_aliases() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let resident = ResidentArgs {
        owner: dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap(),
        lease,
        word: dreamvm_term::execution_word_proof().nil(),
    };
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));

    let foreign_brand = NativeCallBrand::new();
    let mut foreign_recording = RecordingCall::default();
    {
        let mut foreign_call = NativeCall::from_backend(&foreign_brand, &mut foreign_recording);
        let rejection = args
            .with_term_ref(0, |value| foreign_call.pin(value))
            .unwrap();
        assert!(matches!(
            rejection,
            Err(NativeCallInstallRejection::ForeignCall)
        ));
    }

    let mut recording = RecordingCall::default();
    {
        let mut call = NativeCall::from_backend(&brand, &mut recording);
        let pin = args
            .with_term_ref(0, |value| call.pin(value))
            .unwrap()
            .unwrap();
        let outcome = call
            .return_built_with_pins(args, &[], &[pin], |builder| {
                let value = builder.pinned(0)?;
                let aliases = builder.tuple(&[value, value])?;
                builder.select(aliases)
            })
            .unwrap();
        assert!(matches!(outcome, NativeOutcome::Return(_)));
    }

    assert_eq!(recording.retained_pins.len(), 1);
    let pin = recording.retained_pins.pop().unwrap();
    let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
    assert!(
        resident
            .owner
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), vec![pin],)
            .is_ok()
    );
    assert!(recording.built);
    drop(resident);
}

#[test]
fn return_build_transfers_pin_order_without_consuming_source_owners_on_refusal() {
    let resident = resident_list(3, None);
    for failure in [
        None,
        Some(NativeCallBackendRejection::Allocation),
        Some(NativeCallBackendRejection::Invariant),
    ] {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let mut recording = RecordingCall {
            build_failure: failure,
            ..RecordingCall::default()
        };
        {
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            let first = args
                .with_term_ref(0, |value| call.pin(value))
                .unwrap()
                .unwrap();
            let second = args
                .with_term_ref(0, |value| call.pin(value))
                .unwrap()
                .unwrap();
            let third = args
                .with_term_ref(0, |value| call.pin(value))
                .unwrap()
                .unwrap();
            let result =
                call.return_built_with_pins(args, &[], &[third, first, second], |builder| {
                    let third = builder.pinned(0)?;
                    let first = builder.pinned(1)?;
                    let second = builder.pinned(2)?;
                    let aliases = builder.tuple(&[third, first, third, second])?;
                    builder.select(aliases)
                });
            match failure {
                None => {
                    assert!(matches!(result, Ok(NativeOutcome::Return(_))));
                    assert!(matches!(
                        call.return_nil(args),
                        Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
                    ));
                }
                Some(failure) => {
                    assert!(matches!(result, Err(actual) if actual == match failure {
                        NativeCallBackendRejection::Allocation => NativeCallInstallRejection::Allocation,
                        NativeCallBackendRejection::Invariant => NativeCallInstallRejection::BackendInvariant,
                    }));
                    assert!(matches!(
                        call.raise(ExceptionSpec::RustPanic),
                        Ok(NativeOutcome::Except(_))
                    ));
                }
            }
        }
        assert_eq!(recording.build_pin_ordinals, [2, 0, 1]);
        assert_eq!(recording.built, failure.is_none());
        assert_eq!(recording.retained_pins.len(), 3);
        let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
        assert!(
            resident
                .owner
                .combine_complete_roots_and_pins(
                    &identity,
                    0,
                    core::iter::empty(),
                    recording.retained_pins,
                )
                .is_ok()
        );
    }
}

#[test]
fn direct_terminals_handoff_opaque_owner_qualified_pins() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut resident = ResidentArgs {
        owner: dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap(),
        lease,
        word: dreamvm_term::execution_word_proof().nil(),
    };
    for scalar in [None, Some(17)] {
        resident.word = match scalar {
            Some(value) => dreamvm_term::execution_word_proof().small(value).unwrap(),
            None => dreamvm_term::execution_word_proof().nil(),
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));
        let mut returned = RecordingCall {
            immediate_returns: true,
            ..RecordingCall::default()
        };
        {
            let mut call = NativeCall::from_backend(&brand, &mut returned);
            args.with_term_ref(0, |value| {
                assert!(matches!(
                    call.return_term(value),
                    Ok(NativeOutcome::Return(_))
                ));
                assert!(matches!(
                    call.return_term(value),
                    Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
                ));
            })
            .unwrap();
        }
        assert_eq!(returned.returned_small, scalar);
        assert_eq!(returned.returned_nil, scalar.is_none());
        assert!(returned.returned_terms.is_empty());
        assert!(returned.retained_pins.is_empty());
    }
    resident.word = dreamvm_term::execution_word_proof().nil();
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &resident));

    let mut returned = RecordingCall::default();
    {
        let mut call = NativeCall::from_backend(&brand, &mut returned);
        let outcome = args
            .with_term_ref(0, |value| call.return_term(value))
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, NativeOutcome::Return(_)));
    }
    assert_eq!(returned.returned_terms.len(), 1);

    let foreign_runtime =
        dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_foreign_domain, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let foreign_owner = dreamvm_term::RegionSetOwner::new_empty(&foreign_lease).unwrap();
    let foreign_identity = foreign_owner.root_scan_identity(&foreign_lease).unwrap();
    assert!(matches!(
        foreign_owner.combine_complete_roots_and_pins(
            &foreign_identity,
            0,
            core::iter::empty(),
            vec![returned.returned_terms.pop().unwrap()],
        ),
        Err(dreamvm_term::RegionSetPinnedTermBatchRejection::Pin {
            rejection: dreamvm_term::RegionSetPinnedTermRejection::ForeignDomain,
            ..
        })
    ));

    let mut excepted = RecordingCall::default();
    {
        let mut call = NativeCall::from_backend(&brand, &mut excepted);
        let outcome = args
            .with_term_ref(0, |value| call.raise_badmap(value))
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, NativeOutcome::Except(_)));
    }
    assert_eq!(excepted.exception, Some(ExceptionSpec::Badmap));
    assert_eq!(excepted.exception_values.len(), 1);
    let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
    assert!(
        resident
            .owner
            .combine_complete_roots_and_pins(
                &identity,
                0,
                core::iter::empty(),
                vec![excepted.exception_values.pop().unwrap()],
            )
            .is_ok()
    );

    let mut badmap = RecordingCall::default();
    {
        let mut call = NativeCall::from_backend(&brand, &mut badmap);
        let outcome = args
            .with_term_ref(0, |value| call.raise_badmap(value))
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, NativeOutcome::Except(_)));
    }
    assert_eq!(badmap.exception, Some(ExceptionSpec::Badmap));
    assert_eq!(badmap.exception_values.len(), 1);
    let identity = resident.owner.root_scan_identity(&resident.lease).unwrap();
    assert!(
        resident
            .owner
            .combine_complete_roots_and_pins(
                &identity,
                0,
                core::iter::empty(),
                vec![badmap.exception_values.pop().unwrap()],
            )
            .is_ok()
    );
}

#[test]
fn named_exception_installs_without_resident_exception_materialization() {
    let brand = NativeCallBrand::new();
    let mut recording = RecordingCall::default();
    let mut call = NativeCall::from_backend(&brand, &mut recording);

    let outcome = call
        .raise(ExceptionSpec::FunctionClause)
        .expect("a named exception is a complete terminal recipe");

    assert!(matches!(outcome, NativeOutcome::Except(_)));
    assert_eq!(recording.exception, Some(ExceptionSpec::FunctionClause));
}

#[test]
fn borrowed_pid_return_preserves_brand_latch_and_owned_fallback() {
    let vm = dreamvm_term::VmIdentityDomain::new();
    let pid = vm.mint_pid(17, 23).unwrap();
    let mut recording = RecordingCall {
        current_pid: Some(pid.clone()),
        build_failure: Some(NativeCallBackendRejection::Allocation),
        ..RecordingCall::default()
    };
    let arguments = EmptyArgs;
    {
        let brand = NativeCallBrand::new();
        let foreign_brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut call = NativeCall::from_backend(&foreign_brand, &mut recording);
        assert!(matches!(
            call.return_pid_ref(args, &pid),
            Err(NativeCallInstallRejection::ForeignCall)
        ));
    }
    assert!(!recording.returned_current_pid);
    {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut call = NativeCall::from_backend(&brand, &mut recording);
        assert!(matches!(
            call.return_pid_ref(args, &pid),
            Ok(NativeOutcome::Return(_))
        ));
        assert!(matches!(
            call.return_pid_ref(args, &pid),
            Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
        ));
    }
    assert!(recording.returned_current_pid);
    assert!(!recording.built);
    let peer = vm.mint_pid(29, 31).unwrap();
    let mut declined = RecordingCall::default();
    {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut call = NativeCall::from_backend(&brand, &mut declined);
        assert!(matches!(
            call.return_pid_ref(args, &peer),
            Ok(NativeOutcome::Return(_))
        ));
    }
    assert!(declined.built);
    assert!(!declined.returned_current_pid);
    let external = Pid::external(pid.to_erly());
    assert_eq!(external, pid);
    let mut external_return = RecordingCall {
        current_pid: Some(pid.clone()),
        ..RecordingCall::default()
    };
    {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut call = NativeCall::from_backend(&brand, &mut external_return);
        assert!(matches!(
            call.return_pid_ref(args, &external),
            Ok(NativeOutcome::Return(_))
        ));
    }
    assert!(external_return.built);
    assert!(!external_return.returned_current_pid);
    let mut refused = RecordingCall {
        build_failure: Some(NativeCallBackendRejection::Allocation),
        ..RecordingCall::default()
    };
    {
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let mut call = NativeCall::from_backend(&brand, &mut refused);
        assert!(matches!(
            call.return_pid_ref(args, &peer),
            Err(NativeCallInstallRejection::Allocation)
        ));
        assert!(!call.terminal_installed());
        assert!(call.raise(ExceptionSpec::SystemLimit).is_ok());
    }
}

#[test]
fn staged_etf_input_preserves_call_brand_latch_and_source_retirement() {
    for bytes in [vec![131, 97, 42], vec![0xa5; 257]] {
        let brand = NativeCallBrand::new();
        let foreign_brand = NativeCallBrand::new();
        let arguments = resident_binary(bytes.clone());
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        let input = || {
            args.with_term_ref(0, |term| term.retain_binary_input(usize::MAX))
                .unwrap()
                .unwrap()
                .unwrap()
        };
        let mut foreign = RecordingCall {
            decode_enabled: true,
            ..RecordingCall::default()
        };
        let mut call = NativeCall::from_backend(&foreign_brand, &mut foreign);
        assert!(matches!(
            call.try_return_etf_decode(args, input(), Default::default(), false),
            Err(NativeCallInstallRejection::ForeignCall)
        ));
        assert!(call.raise(ExceptionSpec::SystemLimit).is_ok());
        let mut declined = RecordingCall::default();
        let mut call = NativeCall::from_backend(&brand, &mut declined);
        assert!(
            call.try_return_etf_decode(args, input(), Default::default(), false)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            call.return_nil(args),
            Ok(NativeOutcome::Return(_))
        ));
        let mut accepted = RecordingCall {
            decode_enabled: true,
            ..RecordingCall::default()
        };
        {
            let mut call = NativeCall::from_backend(&brand, &mut accepted);
            assert!(matches!(
                call.try_return_etf_decode(args, input(), Default::default(), false),
                Ok(Some(NativeOutcome::Return(_)))
            ));
            assert!(matches!(
                call.return_nil(args),
                Err(NativeCallInstallRejection::TerminalAlreadyInstalled)
            ));
        }
        assert!(foreign.decoded_input.is_none());
        drop(arguments);
        assert_eq!(accepted.decoded_input.as_ref().unwrap().as_bytes(), bytes);
    }
}
