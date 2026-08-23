//! Source boundary for the detached persistent-map store authority.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

fn collect_production_rust(directory: &Path, output: &mut String) {
    for entry in fs::read_dir(directory).expect("Rust source directory") {
        let path = entry.expect("Rust source entry").path();
        if path.is_dir() {
            collect_production_rust(&path, output);
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            let source = fs::read_to_string(&path).expect("Rust source file");
            let production = source
                .split_once("#[cfg(test)]\nmod tests")
                .map_or(source.as_str(), |(production, _)| production);
            output.push_str(production);
            output.push('\n');
        }
    }
}

#[test]
fn persistent_map_store_has_one_shared_hamt_authority() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let store = fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
        .expect("persistent-map store source");
    let production = store
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final persistent-map tests boundary");
    let roots = fs::read_to_string(manifest.join("src/execution_word/persistent_map.rs"))
        .expect("persistent root source");
    let roots_production = roots
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final persistent-root tests boundary");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let b5 = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let b5_production = b5
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final B5 tests boundary");
    let vm_identity =
        fs::read_to_string(manifest.join("src/vm_identity.rs")).expect("VM identity source");
    let kernel =
        fs::read_to_string(manifest.join("src/otp_hamt.rs")).expect("shared HAMT kernel source");
    let mut crate_production = String::new();
    collect_production_rust(&manifest.join("src"), &mut crate_production);

    for required in [
        "map: OtpHamtMap<PersistentRoot, PersistentRoot>",
        "MapKeyHasher64",
        "OtpHamtCursor<PersistentRoot, PersistentRoot>",
        ".physical_events()",
        "PersistentSemanticWorkspace",
        "SemanticObjectHeader::NativeRecord",
        "fn native_record_field_name(",
        "OtpHamtMap::build_preplanned",
        "struct PersistentMapOrderedMaterialization",
        "fn materialize_beam_key_order(",
        "struct PersistentMapBorrowedOrder<'store>",
        "stable_sort_indices(",
        "fn compare_store_exact(",
        "struct PersistentMapExactCompareReport",
        "materialization_inline_bytes: size_of::<PersistentMapOrderedMaterialization>()",
        "assert!(size_of::<PersistentMapOrderedMaterialization>() == 24);",
        "key_root_clone_operations: usize_u64(key_clones)?",
        "value_root_clone_operations: usize_u64(value_clones)?",
        "SemanticResourceIdentity::Fragment(resource)",
        "owner.joined_resource_identity(resolved)",
        "SemanticBinary::Fragment(view)",
        "owner.joined_binary_semantic_view(resolved)",
        "fn external_lease_census(",
        "struct PersistentNestedStoreEdge(Arc<PersistentMapStore>);",
        "enum SemanticMapLocation",
        "struct CanonicalFragmentMapSchedule",
        "fn prepare_unreported_canonical_fragment_map_schedule(",
        "fn prepare_nested_maps(",
        "OtpHamtConsumingVisitor",
        "order_lineage: PersistentMapOrderLineage",
        "enum PersistentMapOrderLineage",
        "Flat(Vec<usize>)",
        "HamtDynamic",
        "enum PersistentMapSourceOrder",
        "fn prepare_put_lineage(",
        "fn prepare_remove_lineage(",
        "fn finish_lineage_mutation(",
    ] {
        assert!(
            production.contains(required),
            "persistent-map store must retain {required}"
        );
    }
    assert_eq!(
        production
            .matches("map: OtpHamtMap<PersistentRoot, PersistentRoot>")
            .count(),
        1,
        "the store has one physical HAMT owner"
    );
    assert_eq!(
        production
            .matches("order_lineage: PersistentMapOrderLineage")
            .count(),
        1,
        "each immutable Store version owns one representation lineage"
    );
    let order_lineage = production
        .split_once("enum PersistentMapOrderLineage {")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once(
                "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\nenum PersistentMapSourceOrder",
            )
            .map(|(body, _)| body)
        })
        .expect("one private Store order-lineage declaration");
    for forbidden in [
        "PersistentRoot",
        "PersistentNestedStoreEdge",
        "SharedFragmentRoot",
        "Fragment",
        "OtpHamtMap",
        "Arc<",
        "Weak<",
        "HashMap<",
        "ExternalNodeLease",
        "impl Clone",
        "cache",
    ] {
        assert!(
            !order_lineage.contains(forbidden),
            "the ownerless order lineage must not retain {forbidden}"
        );
    }
    assert!(!production.contains("#[derive(Clone)]\nenum PersistentMapOrderLineage"));
    assert!(!production.contains("impl Clone for PersistentMapOrderLineage"));
    assert_eq!(
        production.matches("PersistentMapSourceOrder::Flat").count(),
        3
    );
    assert_eq!(
        production
            .matches("PersistentMapSourceOrder::HamtDynamic")
            .count(),
        6
    );
    assert_eq!(
        production
            .matches("core::ptr::from_ref(entry).addr()")
            .count(),
        5,
        "transient entry addresses stay confined to point-lineage preparation and rebinding"
    );
    assert_eq!(
        production.matches("lineage_reserve_attempt(").count(),
        5,
        "all retained-lineage allocations retain deterministic rollback seams"
    );
    assert_eq!(production.matches("fn lineage_reserve_attempt(").count(), 1);
    assert_eq!(
        production
            .matches("lineage_reserve_attempt(stage)?;")
            .count(),
        2,
        "version-copy and point-transition lineage reserves share the injected boundary"
    );
    assert_eq!(
        production
            .matches("lineage_reserve_attempt(\"persistent bulk order-lineage entry references\")")
            .count(),
        1
    );
    assert_eq!(
        production
            .matches("lineage_reserve_attempt(\"persistent bulk order-lineage ordinals\")")
            .count(),
        1
    );

    for forbidden in [
        "RandomState",
        "HAMT_BITS",
        "HAMT_FANOUT",
        "HAMT_LEVELS",
        "PersistentKey",
        "PersistentNode",
        "PersistentCollision",
        "probe_entry",
        "rebuild_path",
        "Vec<Cursor",
        "Vec<CursorFrame",
        "OffHeapTerm",
        "ExecutionWord",
        "arena::",
    ] {
        assert!(
            !production.contains(forbidden),
            "old or parallel persistent-map authority survived as {forbidden}"
        );
    }
    assert!(!production.contains("imbl::"));
    assert!(
        production.contains(
            "type SemanticTable<K, V> = HashMap<K, V, BuildHasherDefault<MapKeyHasher64>>;"
        )
    );
    assert!(kernel.contains("pub(crate) struct OtpHamtMap<K, V>"));
    assert!(kernel.contains("const BITS_PER_LEVEL: u32 = 4;"));
    assert!(production.contains(
        "| PersistentMapTermFamily::NativeRecord\n        | PersistentMapTermFamily::FlatMap\n        | PersistentMapTermFamily::HamtMap => PersistentMapFamilyAdmission::FragmentCompound"
    ));
    assert!(!production.contains("HamtMapNormalization"));
    assert_eq!(
        production.matches(".structural_map_projection(").count(),
        7,
        "one shared schedule and prepared semantic engine consume both structural map shapes"
    );
    assert!(production.contains(
        "PersistentMapTermFamily::Ref\n        | PersistentMapTermFamily::MagicRef\n        | PersistentMapTermFamily::Port\n        | PersistentMapTermFamily::Pid => PersistentMapFamilyAdmission::FragmentScalar"
    ));
    assert!(production.contains(
        "PersistentMapTermFamily::Binary | PersistentMapTermFamily::BitBinary => {\n            PersistentMapFamilyAdmission::FragmentScalar"
    ));
    assert!(!production.contains("NativeRecordSemanticKernel"));
    assert!(!production.contains("IdentityLease"));
    assert!(!production.contains("ResourceManifest"));
    assert!(!production.contains("MagicManifest"));
    assert!(!production.contains("BinarySemanticKernel"));
    assert!(!production.contains("BinaryOwnerLease"));
    assert!(!production.contains("BinaryStorage"));

    let fragment_edge = roots_production
        .split_once("pub(super) struct PersistentFragmentSemanticEdge")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("impl Clone for PersistentRootRepr"))
        .map(|(edge, _)| edge)
        .expect("one opaque Fragment semantic edge");
    for required in [
        "owner: SharedFragmentRoot",
        "fn new(owner: SharedFragmentRoot) -> Self",
        "pub(super) fn identity(&self)",
        "pub(super) fn semantic_backing(&self)",
        "pub(super) fn joined_resource_identity(",
        "pub(super) fn joined_binary_semantic_view(",
        "pub(super) fn joined_local_magic_identity(",
        "pub(super) fn joined_external_identity_semantic(",
    ] {
        assert!(
            fragment_edge.contains(required),
            "Fragment semantic edge retains {required}"
        );
    }
    for forbidden in [
        "pub(super) fn new(",
        "#[derive(Clone",
        "impl Clone",
        "impl Deref",
        "fn owner(",
        "-> &SharedFragmentRoot",
        "into_owner",
        "materialize",
        "manifest",
        "lease",
        "retire",
        "close(",
        "cache",
    ] {
        assert!(
            !fragment_edge.contains(forbidden),
            "Fragment semantic edge must not expose or acquire {forbidden}"
        );
    }
    let fragment_mint = roots_production
        .split_once("pub(super) fn clone_fragment_for_semantic_operation(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("pub(super) fn resolve_fragment("))
        .map(|(mint, _)| mint)
        .expect("one reserved Fragment semantic edge mint seam");
    assert_eq!(
        fragment_mint
            .matches("PersistentFragmentSemanticEdge::new(root.clone())")
            .count(),
        1
    );
    assert!(
        roots_production.contains("reserve and deduplicate by backing identity before"),
        "the sole Fragment edge mint documents its caller-side reserve law"
    );
    assert_eq!(
        production
            .matches(".clone_fragment_for_semantic_operation()")
            .count(),
        2,
        "only first registration and post-latch rebound mint Fragment edges"
    );
    assert_eq!(
        crate_production
            .matches("PersistentFragmentSemanticEdge::new(")
            .count(),
        1,
        "only the PersistentRoot sibling can construct a Fragment semantic edge"
    );
    assert_eq!(
        crate_production
            .matches(".clone_fragment_for_semantic_operation()")
            .count(),
        2,
        "only the Store registry consumes the Fragment edge mint seam"
    );
    assert_eq!(
        crate_production.matches(".semantic_backing()").count(),
        1,
        "only the Store trait bridge may borrow a backing through the opaque edge"
    );

    let external_semantics = production
        .split_once("fn compare_external_numeric(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("enum SemanticScalar").map(|(body, _)| body))
        .expect("one ordinary External identity semantic kernel");
    for required in [
        ".with_parts(",
        ".with_local_node_creation(",
        "JoinedFragmentExternalIdentityNumericRef::Ref",
        "JoinedFragmentExternalIdentityNumericRef::Port",
        "JoinedFragmentExternalIdentityNumericRef::Pid",
    ] {
        assert!(external_semantics.contains(required));
    }
    for forbidden in [
        "ExternalNodeLease",
        "Ref::external",
        "Port::external",
        "Pid::external",
        "external_with_lease",
        "clone_exact",
        "to_erly",
        "materialize",
        "cache",
    ] {
        assert!(
            !external_semantics.contains(forbidden),
            "Store semantics must not acquire External identity authority {forbidden}"
        );
    }
    assert_eq!(production.matches(".with_parts(").count(), 4);
    assert_eq!(production.matches(".with_local_node_creation(").count(), 1);

    let fragment_schedule = production
        .split_once("pub(super) struct CanonicalFragmentMapSchedule {")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("impl CanonicalFragmentMapScheduleReport"))
        .map(|(schedule, _)| schedule)
        .expect("one ownerless canonical Fragment map schedule");
    for required in [
        "identity: UniqueFragmentIdentity",
        "maps: Box<[ResolvedFragmentRoot]>",
        "map_indices: SemanticTable<ResolvedFragmentRoot, usize>",
        "orders: Box<[CanonicalFragmentMapOrder]>",
        "pair_indices: Box<[usize]>",
        "#[cfg(test)]\n    pub(super) fn report(",
        "pub(super) fn ordered_copy_pair(",
    ] {
        assert!(
            fragment_schedule.contains(required),
            "Fragment map schedule retains {required}"
        );
    }
    for forbidden in [
        "PersistentRoot",
        "PersistentMapStore",
        "SharedFragmentRoot",
        "FragmentManifest",
        "Arc<",
        "Weak<",
        "impl Clone",
        "#[derive(Clone",
        "unsafe",
        "lease",
        "cache",
    ] {
        assert!(
            !fragment_schedule.contains(forbidden),
            "ownerless Fragment map schedule must not retain {forbidden}"
        );
    }
    assert_eq!(
        production
            .matches("fn prepare_unreported_canonical_fragment_map_schedule(")
            .count(),
        1
    );
    assert_eq!(
        production
            .matches("pub(super) fn prepare_fragment_copy_map_schedule(")
            .count(),
        1
    );
    assert_eq!(
        crate_production
            .matches("prepare_fragment_copy_map_schedule(")
            .count(),
        2,
        "one definition and the sole B5 copy consumer remain"
    );
    assert_eq!(
        crate_production.matches(".ordered_copy_pair(").count(),
        1,
        "only the B5 copy planner consumes the copy-only pair projection"
    );
    assert!(!production.contains("SharedFragmentRoot"));
    assert!(!production.contains("FragmentManifest"));

    let binary_view = lifecycle
        .split_once("pub(super) struct JoinedFragmentBinarySemanticView")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("pub(super) struct FragmentBinaryLeaseObservation"))
        .map(|(view, _)| view)
        .expect("one opaque joined binary semantic view");
    for required in ["fn kind(", "fn bit_len(", "fn chunk_bits("] {
        assert!(
            binary_view.contains(required),
            "binary view retains {required}"
        );
    }
    for forbidden in [
        "pub(super) storage",
        "BinaryOwnerLease>",
        "fn owner(",
        "clone_exact",
        "into_fragment_source_storage",
        "materialize",
        "recover",
        "lease_id",
        "cache",
    ] {
        assert!(
            !binary_view.contains(forbidden),
            "opaque joined binary semantics must not expose {forbidden}"
        );
    }

    assert!(lifecycle.contains("struct JoinedFragmentResourceIdentity<'backing>"));
    assert!(lifecycle.contains("fn joined_resource_identity("));
    assert!(roots.contains("fn joined_resource_identity("));
    assert!(!roots.contains("Result<&ResourceRef"));
    let joined_identity = lifecycle
        .split_once("struct JoinedFragmentResourceIdentity<'backing>")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("pub(super) struct JoinedFragmentMagicProjection"))
        .map(|(identity, _)| identity)
        .expect("one opaque joined Resource identity definition");
    assert!(joined_identity.contains("owner: &'backing ResourceRef"));
    assert!(joined_identity.contains("fn ptr_eq("));
    assert!(joined_identity.contains("fn address("));
    for forbidden in [
        "pub(super) owner",
        "-> &ResourceRef",
        "clone_any_arc",
        ".clone(",
        ".close(",
        "as_erased_any",
        "downcast",
        "materialize",
        "manifest",
        "lease_id",
        "cache",
    ] {
        assert!(
            !joined_identity.contains(forbidden),
            "opaque joined Resource identity must not expose {forbidden}"
        );
    }

    assert!(lifecycle.contains("struct JoinedFragmentLocalMagicIdentity"));
    assert!(lifecycle.contains("fn joined_local_magic_identity("));
    assert!(roots.contains("fn joined_local_magic_identity("));
    let joined_local_magic = lifecycle
        .split_once("pub(super) struct JoinedFragmentLocalMagicIdentity")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("/// Borrowed scalar shell of one exact"))
        .map(|(identity, _)| identity)
        .expect("one opaque joined local Magic identity definition");
    assert!(joined_local_magic.contains("payload: ValidatedLocalIdentityPayload"));
    assert!(joined_local_magic.contains("fn into_payload("));
    for forbidden in [
        "pub(super) payload",
        ": Ref",
        "&Ref",
        "-> Ref",
        "MagicPayload",
        "clone(",
        "save",
        "recover",
        "manifest",
        "domain",
        "owner",
        "lease",
        "materialize",
        "cache",
    ] {
        assert!(
            !joined_local_magic.contains(forbidden),
            "opaque joined local Magic identity must not expose {forbidden}"
        );
    }
    let resource_kernel = production
        .split_once("enum SemanticResourceIdentity")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("enum SemanticValue"))
        .map(|(kernel, _)| kernel)
        .expect("one private Resource identity kernel");
    let production_resource_arm = resource_kernel
        .split_once("#[cfg(test)]")
        .map(|(production, _)| production)
        .expect("borrowed ResourceRef adapter stays test-only");
    assert!(production_resource_arm.contains("Fragment(JoinedFragmentResourceIdentity<'source>)"));
    assert!(!production_resource_arm.contains("ResourceRef"));
    for forbidden in [
        ".clone()",
        ".clone_any_arc(",
        ".close(",
        ".force_close(",
        ".as_erased_any(",
        ".materialize(",
        "manifest",
        "lease_id",
        "cache",
    ] {
        assert!(
            !resource_kernel.contains(forbidden),
            "Resource semantic kernel must not acquire {forbidden}"
        );
    }

    let identity_kernel = production
        .split_once("enum SemanticLocalIdentity")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("enum SemanticScalar"))
        .map(|(kernel, _)| kernel)
        .expect("one private VM-local identity semantic kernel");
    for required in [
        "ValidatedLocalIdentityPayload",
        "normalized_reference_words",
        "left.iter().rev().cmp(right.iter().rev())",
        "serial: left_serial",
        ".then_with(|| left_id.cmp(right_id))",
    ] {
        assert!(
            identity_kernel.contains(required),
            "VM-local identity semantics must retain {required}"
        );
    }
    for forbidden in [
        "ExternalNodeLease",
        "wire_identity",
        ".materialize(",
        "cache",
        "::external(",
        "from_internal(",
        "mint_",
        "to_erly(",
    ] {
        assert!(
            !identity_kernel.contains(forbidden),
            "VM-local identity semantics must not acquire {forbidden}"
        );
    }
    let fragment_projection = production
        .split_once("fn fragment_value(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("impl ExactMapKeySemanticSource"))
        .map(|(projection, _)| projection)
        .expect("persistent Fragment scalar projection");
    assert_eq!(
        fragment_projection.matches(".identity_projection(").count(),
        1
    );
    assert_eq!(
        fragment_projection
            .matches(".joined_resource_identity(resolved)")
            .count(),
        1
    );
    assert_eq!(
        fragment_projection
            .matches(".joined_local_magic_identity(resolved)")
            .count(),
        1
    );
    assert_eq!(
        fragment_projection
            .matches(".joined_binary_semantic_view(resolved)")
            .count(),
        1
    );
    for forbidden in [
        ".joined_magic_projection(",
        "JoinedFragmentMagicProjection",
        "MagicPayload",
        ".save_reference(",
        "recover_magic_reference(",
    ] {
        assert!(
            !production.contains(forbidden),
            "persistent semantic production must not acquire {forbidden}"
        );
    }
    assert!(!fragment_projection.contains(".materialize("));

    let lease_census = production
        .split_once("pub(super) fn external_lease_census(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("impl Drop for PersistentMapStore"))
        .map(|(census, _)| census)
        .expect("one complete transitive Store census projection");
    for required in [
        "let physical = PersistentMapObservation::measure(self)?;",
        "retained_words: physical.binary_lease_retained_words",
        "lease_count: physical.binary_lease_count",
        "scratch: physical.census_scratch_report()",
    ] {
        assert!(
            lease_census.contains(required),
            "lease census retains {required}"
        );
    }
    assert_eq!(
        production
            .matches("pub(super) fn external_lease_census(")
            .count(),
        1
    );
    assert_eq!(
        b5_production.matches(".external_lease_census()").count(),
        4,
        "descriptor observation, fresh preflight, tracing, and traversal validation share one census"
    );
    let descriptor_observe = b5
        .split_once("fn observe(&self) -> Result<HamtDescriptorObservation")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("enum HamtDescriptorRejection"))
        .map(|(body, _)| body)
        .expect("HAMT descriptor observation body");
    assert!(descriptor_observe.contains("let census = self.store.external_lease_census()?;"));
    assert!(descriptor_observe.contains("store: census.physical"));
    assert!(descriptor_observe.contains("binary_leases: census.observation"));
    assert!(descriptor_observe.contains("binary_lease_census_scratch: census.scratch"));
    let fresh_validation = b5
        .split_once("fn validate_external_domains(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("struct DescriptorRecordPlan"))
        .map(|(body, _)| body)
        .expect("fresh external-domain validation body");
    assert!(fresh_validation.contains(".external_lease_census()"));
    assert!(fresh_validation.contains("B5BuildRejection::PersistentMapStore"));
    let reachable_trace = b5
        .split_once("fn trace_b5_reachability(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn b5_trace_traversal_bound("))
        .map(|(body, _)| body)
        .expect("reachable B5 trace body");
    assert!(reachable_trace.contains(".external_lease_census()"));
    assert!(reachable_trace.contains("fold_binary_lease_charge("));
    let traversal_bound = b5
        .split_once("fn b5_trace_traversal_bound(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn zeroed_trace_marks("))
        .map(|(body, _)| body)
        .expect("B5 traversal-bound validation body");
    assert!(traversal_bound.contains(".external_lease_census()"));
    assert!(!traversal_bound.contains("fold_binary_lease_charge("));
    assert!(b5.contains("fn fresh(store: Arc<PersistentMapStore>) -> Self"));
    assert!(b5.contains("generation: BinaryLeaseGeneration::Young"));
    assert!(b5.contains("fn relocated(store: Arc<PersistentMapStore>, generation:"));
    assert!(b5.contains("source_descriptor.generation,"));
    assert!(!b5.contains("PersistentMapExternalLeaseClosureRequired"));

    let nested_edge = production
        .split_once("pub(super) struct PersistentNestedStoreEdge")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("/// One private immutable HAMT"))
        .map(|(edge, _)| edge)
        .expect("one opaque nested Store edge");
    for required in [
        "struct PersistentNestedStoreIdentity(usize);",
        "fn clone_for_semantic_operation(&self) -> Self",
        "fn into_unique_store(self) -> Option<PersistentMapStore>",
        "Arc::into_inner(self.0)",
        "pub(super) fn clone_for_root(&self) -> Self",
        "pub(super) fn same_store(&self, other: &Self) -> bool",
        "pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool",
    ] {
        assert!(
            nested_edge.contains(required),
            "nested edge retains {required}"
        );
    }
    for forbidden in [
        "pub(super) fn store(",
        "pub(super) fn clone_for_semantic_operation(",
        "Arc::try_unwrap",
        "Arc::new_cyclic",
        "Weak<",
        "RefCell",
        "Mutex<",
        "RwLock<",
        "unsafe",
        "cache",
    ] {
        assert!(
            !nested_edge.contains(forbidden),
            "nested edge must not expose or acquire {forbidden}"
        );
    }
    assert_eq!(
        production
            .matches("PersistentNestedStoreEdge::new(")
            .count(),
        1
    );
    assert_eq!(
        production.matches("clone_for_semantic_operation()").count(),
        3
    );
    assert_eq!(production.matches("into_unique_store()").count(), 1);
    assert_eq!(production.matches(".nested_store_edge()").count(), 7);
    assert_eq!(
        production
            .matches("PersistentRoot::from_nested_store_edge(")
            .count(),
        1
    );
    assert_eq!(roots_production.matches(".clone_for_root()").count(), 1);
    assert_eq!(
        roots_production.matches("from_nested_store_edge(").count(),
        1
    );
    assert_eq!(
        roots_production.matches("into_nested_store_edge(").count(),
        1
    );
    assert_eq!(roots_production.matches(".nested_store_edge()").count(), 0);
    assert!(roots_production.contains("NestedMap,"));
    assert!(!roots_production.contains("NestedMap(&'root"));
    assert!(!roots_production.contains("Arc<PersistentMapStore>"));
    assert!(!roots_production.contains("&PersistentMapStore"));
    for forbidden in [
        "Arc::new_cyclic",
        "Weak<",
        "RefCell",
        "Mutex<",
        "RwLock<",
        "unsafe",
    ] {
        assert!(
            !roots_production.contains(forbidden),
            "safe immutable roots keep nested cycles unconstructible: {forbidden}"
        );
    }
    assert!(
        production
            .contains("#[cfg_attr(test, derive(Clone))]\npub(super) struct PersistentMapStore")
    );
    assert!(!production.contains("impl Clone for PersistentMapStore"));
    assert!(!production.contains("Weak<PersistentMapStore>"));
    assert!(!production.contains("Arc::downgrade(&self.0)"));
    assert!(!production.contains("from_arc"));
    assert!(!nested_edge.contains("impl Clone for PersistentNestedStoreEdge"));
    assert!(!nested_edge.contains("derive(Clone)"));
    for (token, expected) in [
        (".clone_for_root()", 1),
        (".nested_store_edge()", 7),
        (".into_nested_store_edge()", 1),
        ("PersistentRoot::from_nested_store_edge(", 1),
        (".is_nested_map()", 1),
        (".clone_for_semantic_operation()", 3),
        (".into_unique_store()", 1),
        ("OtpHamtConsumingVisitor::new(", 1),
        ("visitor.push_map(", 1),
        ("visitor.drain(", 1),
        ("PersistentMapRejection::CyclicNestedMapGraph", 3),
        (".entry_from_checkpoint(", 2),
        (".physical_events()", 1),
        ("events.skip_current_container()", 3),
        ("event.allocation_identity()", 1),
    ] {
        assert_eq!(
            crate_production.matches(token).count(),
            expected,
            "crate-wide nested capability consumer census changed for {token}"
        );
    }

    let nested_semantics = production
        .split_once("impl PersistentSemanticWorkspace")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("struct PersistentSemantics"))
        .map(|(semantics, _)| semantics)
        .expect("one iterative nested semantic workspace");
    for required in [
        "fn prepare_nested_maps(",
        "fn finish_nested_operation(",
        "fn clear_nested_operation(",
        "self.prepare_nested_maps(&[left, right])?;",
        "let result = self.hash_root_inner(routing, root).map(|(hash, _)| hash);",
        "fn run_prepared_hash(",
        "fn run_prepared_compare(",
        "let nested_finish = self.finish_nested_operation();",
        "self.clear_nested_operation();",
        "PersistentMapRejection::CyclicNestedMapGraph",
        "entry_from_checkpoint(location.checkpoint)",
    ] {
        assert!(
            nested_semantics.contains(required),
            "nested semantic workspace retains {required}"
        );
    }
    for forbidden in [
        "compare_store_exact(",
        "materialize_beam_key_order(",
        "external_lease_census(",
        "cursor_from_checkpoint(",
        "Arc::new_cyclic",
        "Weak<",
        "unsafe",
        "cache",
        "NestedHashTask",
        "NestedPairTask",
    ] {
        assert!(
            !nested_semantics.contains(forbidden),
            "nested semantic workspace must not acquire {forbidden}"
        );
    }
    assert_eq!(
        production
            .matches("PersistentMapRejection::CyclicNestedMapGraph")
            .count(),
        3
    );
    assert_eq!(
        production
            .matches("SemanticMapLocation::Fragment {")
            .count(),
        3,
        "one projection plus hash and comparison routes share Fragment map identity"
    );

    let census_core = production
        .split_once("impl PersistentMapObservation")
        .map(|(_, tail)| tail)
        .expect("one shared transitive Store census core");
    for required in [
        "fn measure(store: &PersistentMapStore)",
        "fn measure_nested_roots<'root>(",
        "fn measure_store<'store>(",
        "fn measure_root<'store>(",
        "HashSet::<PersistentNestedStoreIdentity>::new()",
        "HashSet::<super::UniqueFragmentIdentity>::new()",
        "HashSet::<OtpHamtAllocationIdentity>::new()",
        "Vec::<&PersistentMapStore>::new()",
        "events.skip_current_container();",
        "root.retained_binary_lease_observation()",
        "census_control_inline_bytes",
        "physical_event_walker_inline_bytes",
    ] {
        assert!(
            census_core.contains(required),
            "census core retains {required}"
        );
    }
    assert_eq!(census_core.matches("fn measure_store<'store>(").count(), 1);
    assert_eq!(census_core.matches("fn measure_root<'store>(").count(), 1);
    assert_eq!(
        census_core
            .matches("events.skip_current_container();")
            .count(),
        3
    );
    assert!(!census_core.contains("Arc::clone"));
    assert!(!census_core.contains("clone_for_semantic_operation"));
    assert!(!census_core.contains("cache"));

    let checkpoint = kernel
        .split_once("pub(crate) fn entry_from_checkpoint(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("pub(crate) fn physical_events("))
        .map(|(resolver, _)| resolver)
        .expect("one borrow-only checkpoint resolver");
    assert!(!checkpoint.contains("Arc::clone"));
    assert!(!checkpoint.contains("unsafe"));
    assert_eq!(
        production.matches(".entry_from_checkpoint(").count(),
        2,
        "the unified prepared source and nested registry resolve borrowed HAMT entries"
    );

    let physical = kernel
        .split_once("pub(crate) struct OtpHamtAllocationIdentity")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("const _: () = {"))
        .map(|(walker, _)| walker)
        .expect("one borrow-only physical HAMT walker");
    assert_eq!(
        physical
            .matches("pub(crate) fn skip_current_container(")
            .count(),
        1
    );
    assert!(!physical.contains("Arc::clone"));
    assert!(!physical.contains("unsafe"));
    assert_eq!(production.matches(".physical_events()").count(), 1);
    assert_eq!(
        production
            .matches("events.skip_current_container()")
            .count(),
        3
    );

    let terminal_visitor = kernel
        .split_once("enum OtpHamtConsumingItem")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("pub(crate) struct OtpHamtMutation"))
        .map(|(visitor, _)| visitor)
        .expect("one private consuming HAMT visitor");
    assert_eq!(terminal_visitor.matches("Arc::into_inner(").count(), 4);
    for required in [
        "SmallVec<[OtpHamtConsumingItem<K, V>; 32]>",
        "pub(crate) fn push_map(",
        "pub(crate) fn drain(",
        "spill_known_payload_bytes",
        "allocator_header_bytes: None",
        "rss_bytes: None",
    ] {
        assert!(
            terminal_visitor.contains(required),
            "terminal visitor retains {required}"
        );
    }
    for forbidden in ["Arc::try_unwrap", "unsafe", "thread_local!", "static mut"] {
        assert!(
            !terminal_visitor.contains(forbidden),
            "terminal visitor must not acquire {forbidden}"
        );
    }
    assert_eq!(
        production.matches("OtpHamtConsumingVisitor::new(").count(),
        1
    );
    assert_eq!(production.matches("visitor.drain(").count(), 1);
    assert_eq!(production.matches("visitor.push_map(").count(), 1);
    let store_drop = production
        .split_once("impl Drop for PersistentMapStore")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn insert_hamt_allocation_identity("))
        .map(|(drop, _)| drop)
        .expect("one contained Store terminal");
    assert!(store_drop.contains("catch_unwind(AssertUnwindSafe(|| drop(root)))"));
    assert!(store_drop.contains("core::mem::forget(payload);"));
    assert!(!store_drop.contains("resume_unwind"));
    assert!(!terminal_visitor.contains("impl Clone for OtpHamtConsumingVisitor"));
    assert!(!terminal_visitor.contains("pub(crate) fn entry("));
    assert!(!terminal_visitor.contains("pub(crate) fn node("));

    let local_magic_projection = vm_identity
        .split_once("pub(crate) fn from_same_vm_reference(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("pub(crate) fn port("))
        .map(|(projection, _)| projection)
        .expect("one terminal-safe local Magic identity projection");
    assert_eq!(
        vm_identity
            .matches("pub(crate) fn from_same_vm_reference(")
            .count(),
        1,
        "one provenance-copy authority must exist"
    );
    assert_eq!(
        lifecycle
            .matches("ValidatedLocalIdentityPayload::from_same_vm_reference(")
            .count(),
        1,
        "the exact manifest join is the sole provenance-copy consumer"
    );
    for required in [
        "reference.internal_domain()",
        "owner.same_vm(vm)",
        "reference.ids()",
        "LocalReferenceProjectionRejection::ExternalIdentityProvenance",
        "LocalReferenceProjectionRejection::ForeignVm",
    ] {
        assert!(
            local_magic_projection.contains(required),
            "local Magic identity projection must retain {required}"
        );
    }
    for forbidden in [
        "local_parts(",
        "wire_identity",
        "to_erly(",
        "materialize(",
        "ExternalNodeLease",
    ] {
        assert!(
            !local_magic_projection.contains(forbidden),
            "local Magic identity projection must not acquire {forbidden}"
        );
    }

    let ordered_result = production
        .split_once("struct PersistentMapOrderedMaterialization")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("/// Owning O(depth) traversal state"))
        .map(|(result, _)| result)
        .expect("ordered materialization result boundary");
    assert!(ordered_result.contains("rows: Vec<(PersistentRoot, PersistentRoot)>,"));
    for forbidden in [
        "PersistentMapStore",
        "VmIdentityDomain",
        "OtpHamtEntry",
        "Arc<",
        "Term",
        "OffHeapTerm",
        "ExecutionWord",
        "cache",
        "#[derive(Clone)]",
        "impl Clone",
    ] {
        assert!(
            !ordered_result.contains(forbidden),
            "ordered materialization result must not retain {forbidden}"
        );
    }

    let materializer = production
        .split_once("fn materialize_beam_key_order(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("/// One caller-owned root-pair sequence"))
        .map(|(materializer, _)| materializer)
        .expect("ordered materializer boundary");
    for stage in [
        "persistent ordered entry references",
        "persistent ordered indices",
        "persistent ordered sort scratch",
        "persistent ordered result rows",
    ] {
        assert!(
            materializer.contains(stage),
            "missing reserve stage {stage}"
        );
    }
    assert_eq!(
        materializer
            .matches("PersistentSemanticWorkspace::default()")
            .count(),
        1,
        "one semantic workspace must serve the whole ordered sort"
    );
    let sort = materializer
        .find("borrowed.sort(&mut scratch, &mut workspace)?")
        .expect("shared borrowed semantic sort");
    let first_clone = materializer
        .find("let key = source_key.clone();")
        .expect("first retained root clone");
    assert!(
        sort < first_clone,
        "all sorting must complete before retained roots are cloned"
    );
    assert!(!materializer.contains("current_entry_handle"));

    let borrowed_order = production
        .split_once("struct PersistentMapBorrowedOrder<'store>")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("struct PersistentMapLookup"))
        .map(|(borrowed, _)| borrowed)
        .expect("one shared borrowed-order helper");
    for required in [
        "entries: Vec<&'store OtpHamtEntry<PersistentRoot, PersistentRoot>>",
        "order: Vec<usize>",
        "workspace.compare_roots(",
    ] {
        assert!(
            borrowed_order.contains(required),
            "borrowed-order helper must retain {required}"
        );
    }
    for forbidden in [
        ".clone()",
        "PersistentMapOrderedMaterialization",
        "ResourceRef",
        "OffHeapTerm",
        "ExecutionWord",
        "cache",
    ] {
        assert!(
            !borrowed_order.contains(forbidden),
            "borrowed-order helper must not acquire {forbidden}"
        );
    }

    let exact_compare = production
        .split_once("fn compare_store_exact(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("/// Materialize this exact VM's entries"))
        .map(|(comparison, _)| comparison)
        .expect("one exact whole-store comparator");
    assert_eq!(production.matches("fn compare_store_exact(").count(), 1);
    assert_eq!(
        production
            .matches("PersistentMapBorrowedOrder::new")
            .count(),
        3,
        "borrowed ordering serves only two comparison schedules and one materializer schedule"
    );
    assert_eq!(
        exact_compare
            .matches("PersistentMapBorrowedOrder::new")
            .count(),
        2
    );
    assert_eq!(
        materializer
            .matches("PersistentMapBorrowedOrder::new")
            .count(),
        1
    );
    for required in [
        "if !right_store.belongs_to_vm(self.vm)",
        "let size_ordering = progress.left_len.cmp(&progress.right_len);",
        "PersistentBorrowedOrderReserve::ExactCompare",
        "entry_ordinal: 0",
        "order_ordinal: 1",
        "entry_ordinal: 2",
        "order_ordinal: 3",
        "shared sort scratch",
        "for index in 0..progress.left_len",
        "workspace.compare_roots(left_key, right_key)?",
        "workspace.compare_roots(left_value, right_value)?",
    ] {
        assert!(
            exact_compare.contains(required),
            "exact Store comparator must retain {required}"
        );
    }
    assert!(production.contains("PersistentMapFault::BeforeExactCompareReserve { ordinal }"));
    assert_eq!(
        production.matches("fn reserve_exact_compare<T>(").count(),
        1
    );
    let foreign = exact_compare
        .find("if !right_store.belongs_to_vm(self.vm)")
        .expect("foreign Store rejection");
    let lengths = exact_compare
        .find("left_len: self.store.len()")
        .expect("left length observation");
    let size = exact_compare.find("let size_ordering").expect("size first");
    let schedules = exact_compare
        .find("PersistentMapBorrowedOrder::new")
        .expect("borrowed schedules");
    let keys = exact_compare
        .find("PersistentMapExactCompareSemanticStage::Keys")
        .expect("key phase");
    let values = exact_compare
        .find("PersistentMapExactCompareSemanticStage::Values")
        .expect("value phase");
    assert!(foreign < lengths && lengths < size && size < schedules);
    assert!(keys < values, "the complete key phase must precede values");
    for forbidden in [
        ".clone()",
        "materialize_beam_key_order",
        "PersistentMapOrderedMaterialization",
        "ResourceRef",
        "OffHeapTerm",
        "ExecutionWord",
        "cache",
        "lease",
    ] {
        assert!(
            !exact_compare.contains(forbidden),
            "exact Store comparator must not acquire {forbidden}"
        );
    }

    let exact_report = production
        .split_once("struct PersistentMapExactCompareReport")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("impl PersistentMapMaterializationReport"))
        .map(|(report, _)| report)
        .expect("detached exact-comparison report");
    for forbidden in [
        "PersistentRoot",
        "PersistentMapStore",
        "VmIdentityDomain",
        "OtpHamtEntry",
        "Arc<",
        "Term",
        "OffHeapTerm",
        "ExecutionWord",
    ] {
        assert!(
            !exact_report.contains(forbidden),
            "exact-comparison report must not retain {forbidden}"
        );
    }

    for definition in [
        "fn exact_semantic_hash<Source>",
        "fn exact_semantic_compare<Left, Right>",
    ] {
        assert_eq!(
            production.matches(definition).count(),
            1,
            "one allocation-owning pre-latch planner helper remains: {definition}"
        );
    }
    let schedule_builder = production
        .split_once("fn prepare_unreported_canonical_fragment_map_schedule(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn prepare_canonical_fragment_map_schedule("))
        .map(|(builder, _)| builder)
        .expect("one pre-latch Fragment map schedule builder");
    assert_eq!(schedule_builder.matches("exact_semantic_hash(").count(), 1);
    assert_eq!(
        schedule_builder.matches("exact_semantic_compare(").count(),
        2
    );
    let definition = "fn exact_semantic_equal<Left, Right>";
    {
        let offset = store
            .find(definition)
            .expect("test-only equality oracle definition");
        let prefix = &store[..offset];
        let preceding = prefix.lines().rev().find(|line| !line.trim().is_empty());
        assert_eq!(
            preceding.map(str::trim),
            Some("#[cfg(test)]"),
            "{definition} must remain test-only"
        );
    }
}
