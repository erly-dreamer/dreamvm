//! Constructed owning source law, not a bytecode-execution or OTP oracle.
//! The typed match cursor is genuinely installed in one original RegionSet.
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, NativeCallBrand, RegionTermRefPairVisitor,
    RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_term::{
    AtomIndex, ExecutionWord, OwnedBinaryBytes, PreparedTermBuildPlan,
    RegionSetFragmentInstallVHeapBase, RegionSetOwner, SchedulerTermLease, TermBuildRootMap,
    VmIdentityDomain, VmIdentityRuntimeOwner,
};

struct OriginalArgument<'owner> {
    owner: &'owner RegionSetOwner,
    lease: &'owner SchedulerTermLease,
    word: ExecutionWord,
}

impl TermScopeBackend for OriginalArgument<'_> {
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
            .with_term_ref(self.lease, self.word, |value| visitor.visit(value))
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
            .with_term_ref(self.lease, self.word, |left| {
                self.owner
                    .with_term_ref(self.lease, self.word, |right| visitor.visit(left, right))
                    .expect("same original admitted root")
            })
            .map_err(BifArgAccessRejection::Resident)
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index != 0 {
            return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
        }
        self.owner
            .with_term_ref(self.lease, self.word, |value| {
                value.bounded_structural_len(64)
            })
            .map_err(BifArgAccessRejection::Resident)?
            .map_err(BifArgAccessRejection::Projection)
    }
}

pub(crate) fn with_match_context<R>(read: impl for<'call> FnOnce(BifArgs<'call>) -> R) -> R {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
    let binary = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.binary(OwnedBinaryBytes::from_vec(vec![7; 256]))?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let binary_commit = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            binary,
        )
        .unwrap();
    let original = binary_commit.exported_root;
    let source = owner
        .with_term_ref(&lease, original, |term| {
            term.prepare_binary_match_source().unwrap().unwrap()
        })
        .unwrap();
    let context = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.binary_match_context_from_root(roots.get(0).unwrap(), &source)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([original]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: binary_commit.replacement_young_binary_words,
                old_binary_words: binary_commit.replacement_old_binary_words,
            },
            context,
        )
        .unwrap()
        .exported_root;
    let backend = OriginalArgument {
        owner: &owner,
        lease: &lease,
        word,
    };
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
    args.with_term_ref(0, |value| {
        assert!(
            value.class().is_err(),
            "ordinary iodata grammar rejects match contexts"
        );
        assert_eq!(
            value.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(),
            Some(vec![7; 256]),
            "the wider binary lender accepts the same typed source"
        );
    })
    .unwrap();
    read(args)
}
