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
        7,
        "ordinary HAMT construction plus the lineage-qualified module-literal builder share one source-order authority"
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
        8,
        "one shared schedule, compact literal lineage, and prepared semantic engine consume both structural map shapes"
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
    assert_eq!(production.matches(".with_parts(").count(), 5);
    assert_eq!(production.matches(".with_local_node_creation(").count(), 1);

    let fragment_schedule = production
        .split_once("pub(super) struct CanonicalFragmentMapSchedule {")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("\n}"))
        .map(|(schedule, _)| schedule)
        .expect("one ownerless canonical Fragment map schedule");
    for required in [
        "identity: UniqueFragmentIdentity",
        "maps: Box<[ResolvedFragmentRoot]>",
        "map_indices: SemanticTable<ResolvedFragmentRoot, usize>",
        "orders: Box<[CanonicalFragmentMapOrder]>",
        "pair_indices: Box<[usize]>",
    ] {
        assert!(
            fragment_schedule.contains(required),
            "Fragment map schedule retains {required}"
        );
    }
    assert_eq!(
        production
            .matches("pub(super) fn report(&self) -> CanonicalFragmentMapScheduleReport")
            .count(),
        1,
        "the canonical schedule exposes one immutable accounting report"
    );
    assert_eq!(
        production
            .matches("pub(super) fn ordered_copy_pair(")
            .count(),
        1,
        "the canonical schedule exposes one ordered pair projection"
    );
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
    assert!(resource_kernel.contains("Fragment(JoinedFragmentResourceIdentity<'source>)"));
    assert!(resource_kernel.contains("Borrowed(&'source ResourceRef)"));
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
    assert!(b5.contains(
        "fn fresh(store: Arc<PersistentMapStore>) -> Result<Self, PersistentMapRejection>"
    ));
    assert!(b5.contains("generation: BinaryLeaseGeneration::Young"));
    assert!(b5.contains(
        "fn relocated(\n        store: Arc<PersistentMapStore>,\n        semantic: Arc<PersistentSemanticForest>,\n        semantic_root: usize,\n        generation: BinaryLeaseGeneration,"
    ));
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
        3,
        "ordinary construction, module literals, and the live semantic forest share one private root constructor"
    );
    assert_eq!(
        roots_production.matches(".clone_for_root()").count(),
        2,
        "ordinary nested-root cloning and the purpose-bound map-pair import share one private Store-edge clone"
    );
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
        (".clone_for_root()", 2),
        (".nested_store_edge()", 7),
        (".into_nested_store_edge()", 1),
        ("PersistentRoot::from_nested_store_edge(", 3),
        (".is_nested_map()", 2),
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
        "fn exact_hash_operation(",
        "prepared.prepare_nested_maps(&[root], Some(budget))?;",
        "exact_semantic_hash_using_budget(routing, &source, budget)?;",
        "fn exact_equal_operation(",
        "prepared.prepare_nested_maps(&[left, right], Some(budget))?;",
        "semantic_kernel::semantic_equal_using_budget(",
        "fn run_prepared_hash(",
        "fn run_prepared_compare(",
        "prepared.finish_nested_operation()?;",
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
        "borrowed ordering serves two comparison schedules and one materializer"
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
        schedule_builder
            .matches("exact_semantic_compare_using_budget(")
            .count(),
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

#[test]
fn shared_semantic_kernel_scratch_uses_one_lexical_budget() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let store = fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
        .expect("persistent-map store source");
    let production = store
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final persistent-map tests boundary");
    let shared = fs::read_to_string(
        manifest.join("src/execution_word/persistent_map_store/semantic_kernel.rs"),
    )
    .expect("shared semantic kernel source");

    let envelope = production
        .split_once("struct SemanticWorkspaceBudget {")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("#[cfg(test)]\npub(super) fn arm_fault"))
        .map(|(envelope, _)| envelope)
        .expect("one lexical semantic operation envelope");
    for required in [
        "struct PreparedSemanticOperation<P>",
        "SemanticWorkspaceScratchBudget<'_>",
        "configured_known_payload_bytes",
        "PersistentMapRejection::SemanticWorkspaceLimit",
        "impl Drop for SemanticWorkspaceScratchBudget<'_>",
    ] {
        assert!(
            envelope.contains(required),
            "semantic operation envelope must retain {required}"
        );
    }
    for forbidden in ["thread_local!", "static mut", "impl Clone", "derive(Clone"] {
        assert!(
            !envelope.contains(forbidden),
            "semantic operation budget must not acquire {forbidden}"
        );
    }

    let hash_kernel = production
        .split_once("fn exact_semantic_hash<Source>(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("#[cfg(test)]\nfn exact_semantic_hash_with_limit"))
        .map(|(kernel, _)| kernel)
        .expect("one budgeted exact semantic hash kernel");
    for kernel in [&shared, hash_kernel] {
        for forbidden in [
            "reserve_semantic_vec(",
            "reserve_semantic_table(",
            ".try_reserve",
            "thread_local!",
            "static mut",
        ] {
            assert!(
                !kernel.contains(forbidden),
                "shared semantic scratch must not grow through {forbidden}"
            );
        }
    }
    for required in [
        "PreparedSemanticOperation::new",
        "budget.scratch()",
        "scratch.reserve_stack(",
        "scratch.reserve_seen(",
    ] {
        assert!(
            shared.contains(required),
            "shared equality kernel must retain {required}"
        );
    }
    for required in [
        "PreparedSemanticOperation::new",
        "budget.scratch()",
        "scratch.reserve_tasks(",
        "scratch.reserve_digests(",
        "scratch.reserve_memo(",
    ] {
        assert!(
            hash_kernel.contains(required),
            "shared exact-hash kernel must retain {required}"
        );
    }
}

#[test]
fn store_semantic_operation_preparation_has_no_unbudgeted_growth_path() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let store = fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
        .expect("persistent-map store source");
    let production = store
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final persistent-map tests boundary");
    let mut crate_production = String::new();
    collect_production_rust(&manifest.join("src"), &mut crate_production);

    let section = |start, end| {
        production
            .split_once(start)
            .map(|(_, tail)| tail)
            .and_then(|tail| tail.split_once(end).map(|(body, _)| body))
            .unwrap_or_else(|| panic!("missing guarded semantic section {start} to {end}"))
    };
    let assert_ordered = |body: &str, tokens: &[&str], label: &str| {
        let mut offset = 0;
        for token in tokens {
            let relative = body[offset..]
                .find(token)
                .unwrap_or_else(|| panic!("{label} must retain {token}"));
            offset += relative + token.len();
        }
    };

    let reserve_dispatch = section(
        "fn reserve_semantic_vec_with_budget<T>(",
        "/// One lexical known-payload authority for a prepared semantic operation.",
    );
    for required in [
        "Some(budget) => budget.reserve_vec(values, additional, exact, stage)",
        "None => reserve_semantic_vec(values, additional, exact, stage)",
        "Some(budget) => budget.reserve_table(table, additional, stage)",
        "None => reserve_semantic_table(table, additional, stage)",
    ] {
        assert!(
            reserve_dispatch.contains(required),
            "semantic reserve dispatch must retain {required}"
        );
    }
    for forbidden in ["let _ = budget", "_budget:", ".try_reserve"] {
        assert!(
            !reserve_dispatch.contains(forbidden),
            "semantic reserve dispatch must not bypass its budget through {forbidden}"
        );
    }
    for (route, expected) in [
        ("Some(budget) => budget.reserve_vec(", 1),
        ("None => reserve_semantic_vec(", 1),
        ("Some(budget) => budget.reserve_table(", 1),
        ("None => reserve_semantic_table(", 1),
    ] {
        assert_eq!(
            reserve_dispatch.matches(route).count(),
            expected,
            "semantic reserve dispatch census changed for {route}"
        );
    }

    let budget_owner = section(
        "impl SemanticWorkspaceBudget {",
        "/// A transient scratch charge that restores its lexical owner's baseline on",
    );
    for required in [
        "fn preflight_growth(",
        "fn commit_growth(",
        "let mut scratch = self.scratch();",
        "scratch.reserve_vec(values, additional, exact, stage)?;",
        "scratch.reserve_table(table, additional, stage)?;",
        "scratch.retain_all();",
    ] {
        assert!(
            budget_owner.contains(required),
            "semantic budget owner must retain {required}"
        );
    }
    for forbidden in ["let _ =", "thread_local!", "static mut", ".try_reserve"] {
        assert!(
            !budget_owner.contains(forbidden),
            "semantic budget owner must not bypass its scratch authority through {forbidden}"
        );
    }
    let preflight = budget_owner
        .split_once("fn preflight_growth(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn commit_growth(").map(|(body, _)| body))
        .expect("one semantic budget growth preflight");
    assert_ordered(
        preflight,
        &[
            "if required_known_payload_bytes > self.configured_known_payload_bytes",
            "return Err(self.limit_rejection(required_known_payload_bytes));",
            "Ok(())",
        ],
        "semantic budget growth preflight",
    );
    assert!(!preflight.contains("live_known_payload_bytes.set("));
    let commit = budget_owner
        .split_once("fn commit_growth(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn reserve_vec<T>(").map(|(body, _)| body))
        .expect("one semantic budget growth commit");
    assert_ordered(
        commit,
        &[
            "if required_known_payload_bytes > self.configured_known_payload_bytes",
            "return Err(self.limit_rejection(required_known_payload_bytes));",
            ".live_known_payload_bytes",
            ".set(required_known_payload_bytes);",
        ],
        "semantic budget growth commit",
    );

    let scratch_owner = section(
        "impl SemanticWorkspaceScratchBudget<'_> {",
        "impl Drop for SemanticWorkspaceScratchBudget<'_>",
    );
    let scratch_vec = scratch_owner
        .split_once("fn reserve_vec<T>(")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("fn reserve_table<K, V, S>(")
                .map(|(body, _)| body)
        })
        .expect("one budgeted semantic Vec reserve helper");
    assert_ordered(
        scratch_vec,
        &[
            ".preflight_growth(",
            "semantic_reserve_attempt(stage)?;",
            ".try_reserve",
            ".commit_growth(",
        ],
        "semantic Vec reserve helper",
    );
    let scratch_table = scratch_owner
        .split_once("fn reserve_table<K, V, S>(")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("fn reserve_set<K, S>(")
                .map(|(body, _)| body)
        })
        .expect("one budgeted semantic table reserve helper");
    assert_ordered(
        scratch_table,
        &[
            ".preflight_growth(",
            "semantic_reserve_attempt(stage)?;",
            ".try_reserve(additional)",
            ".commit_growth(",
        ],
        "semantic table reserve helper",
    );
    let scratch_set = scratch_owner
        .split_once("fn reserve_set<K, S>(")
        .map(|(_, tail)| tail)
        .expect("one budgeted semantic set reserve helper");
    assert_ordered(
        scratch_set,
        &[
            ".preflight_growth(",
            "semantic_reserve_attempt(stage)?;",
            ".try_reserve(additional)",
            ".commit_growth(",
        ],
        "semantic set reserve helper",
    );
    assert_eq!(scratch_vec.matches(".try_reserve").count(), 2);
    assert_eq!(scratch_table.matches(".try_reserve").count(), 1);
    assert_eq!(scratch_set.matches(".try_reserve").count(), 1);
    for forbidden in [
        "reserve_semantic_vec(",
        "reserve_semantic_table(",
        "let _ =",
    ] {
        assert!(
            !scratch_owner.contains(forbidden),
            "semantic scratch owner must not escape through {forbidden}"
        );
    }

    let operations = production
        .split_once("fn exact_hash_operation(")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("fn begin_bulk_operation(")
                .map(|(body, _)| body)
        })
        .expect("Store exact operation envelope");
    for required in [
        "PreparedSemanticOperation::with_limit(",
        "prepared.prepare_nested_maps(&[root], Some(budget))?;",
        "prepared.prepare_nested_maps(&[left, right], Some(budget))?;",
        "exact_semantic_hash_using_budget(routing, &source, budget)?;",
        "semantic_kernel::semantic_equal_using_budget(",
        "prepared.finish_nested_operation()?;",
    ] {
        assert!(
            operations.contains(required),
            "Store exact operation must retain {required}"
        );
    }
    for forbidden in [
        "thread_local!",
        "static mut",
        "SemanticWorkspaceBudget::new(",
    ] {
        assert!(
            !operations.contains(forbidden),
            "prepared Store operation must not acquire {forbidden}"
        );
    }

    let forest = section(
        "impl PersistentSemanticForest {",
        "impl ExactMapKeySemanticSource for PersistentSemanticForestRoot<'_>",
    );
    for required in [
        "budget: &SemanticWorkspaceBudget",
        "let mut preparation_scratch = budget.scratch();",
        "finish_semantic_exact_box(",
        "\"live semantic Store roots box\"",
        "Some(budget)",
        "workspace.prepare_nested_maps(&root_refs, Some(budget))?;",
        "preparation_scratch.retain_known_payload_bytes(retained_known_payload_bytes)?;",
    ] {
        assert!(
            forest.contains(required),
            "live Store forest must retain {required}"
        );
    }
    for forbidden in [
        "prepare_nested_maps(&root_refs, None)",
        "roots.into_boxed_slice()",
        ".try_reserve(",
    ] {
        assert!(
            !forest.contains(forbidden),
            "live Store forest must not acquire or bypass its budget through {forbidden}"
        );
    }
    assert_eq!(
        forest
            .matches("SemanticWorkspaceBudget::new(usize::MAX)")
            .count(),
        3,
        "only the prepublication module-literal, Store-cohort, and single-Store constructors own an unbounded semantic preparation budget"
    );
    assert_eq!(
        forest.matches(".try_reserve_exact(").count(),
        2,
        "the prepublication Store-cohort and single-Store constructors make only their exact root-vector allocation"
    );

    let fragment_registration =
        section("fn register_fragment_root(", "fn prepared_source<'source>(");
    for required in [
        "budget: Option<&SemanticWorkspaceBudget>",
        "Self::reserve_vec(",
        "Self::reserve_table(",
        "prepare_unreported_canonical_fragment_map_schedule(",
        "FragmentMapValidationPolicy::CompleteRoots,\n                budget,",
    ] {
        assert!(
            fragment_registration.contains(required),
            "Fragment semantic registration must retain {required}"
        );
    }
    for forbidden in [
        ".try_reserve",
        "reserve_semantic_vec(",
        "reserve_semantic_table(",
        "FragmentMapValidationPolicy::CompleteRoots,\n                None,",
        "let _ = budget",
        "_budget:",
    ] {
        assert!(
            !fragment_registration.contains(forbidden),
            "Fragment semantic registration must not bypass its budget through {forbidden}"
        );
    }
    assert_eq!(
        fragment_registration.matches("Self::reserve_vec(").count(),
        4
    );
    assert_eq!(
        fragment_registration
            .matches("Self::reserve_table(")
            .count(),
        3
    );
    assert_eq!(fragment_registration.matches("budget,\n").count(), 8);

    let nested_registration = section("fn register_nested_edge(", "fn nested_store_index(");
    for required in [
        "budget: Option<&SemanticWorkspaceBudget>",
        "Self::reserve_vec(",
        "Self::reserve_table(",
        "self.register_nested_edge(edge, budget).map(Some)",
    ] {
        assert!(
            nested_registration.contains(required),
            "nested Store semantic registration must retain {required}"
        );
    }
    for forbidden in [
        ".try_reserve",
        "reserve_semantic_vec(",
        "reserve_semantic_table(",
        "register_nested_edge(edge, None)",
        "let _ = budget",
        "_budget:",
    ] {
        assert!(
            !nested_registration.contains(forbidden),
            "nested Store semantic registration must not bypass its budget through {forbidden}"
        );
    }
    assert_eq!(nested_registration.matches("Self::reserve_vec(").count(), 3);
    assert_eq!(
        nested_registration.matches("Self::reserve_table(").count(),
        1
    );
    assert_eq!(nested_registration.matches("budget,\n").count(), 4);

    let fragment_validation = section(
        "fn validate_fragment_semantic_roots<'source, Owner>(",
        "struct PreparedSemanticSource<'source>",
    );
    for required in [
        "budget: Option<&SemanticWorkspaceBudget>",
        "let mut validation_scratch = budget.map(SemanticWorkspaceBudget::scratch);",
        "Some(scratch) => scratch.reserve_vec(",
        "Some(scratch) => scratch.reserve_table(",
        "None => reserve_semantic_vec(",
        "None => reserve_semantic_table(",
    ] {
        assert!(
            fragment_validation.contains(required),
            "Fragment semantic validation must retain {required}"
        );
    }
    for forbidden in [".try_reserve", "let _ = budget", "_budget:"] {
        assert!(
            !fragment_validation.contains(forbidden),
            "Fragment semantic validation must not bypass its budget through {forbidden}"
        );
    }
    for (route, expected) in [
        ("Some(scratch) => scratch.reserve_vec(", 2),
        ("None => reserve_semantic_vec(", 2),
        ("Some(scratch) => scratch.reserve_table(", 1),
        ("None => reserve_semantic_table(", 1),
    ] {
        assert_eq!(
            fragment_validation.matches(route).count(),
            expected,
            "Fragment semantic validation reserve census changed for {route}"
        );
    }

    let exact_box = section(
        "fn finish_semantic_exact_box<T>(",
        "fn record_exact_box_peak<T>(",
    );
    for required in [
        "budget: Option<&SemanticWorkspaceBudget>",
        "reserve_semantic_vec_with_budget(&mut exact, expected, true, stage, budget)?;",
    ] {
        assert!(
            exact_box.contains(required),
            "semantic exact boxing must retain {required}"
        );
    }
    for forbidden in [
        ".try_reserve",
        "reserve_semantic_vec(",
        "reserve_semantic_table(",
        "stage, None",
        "let _ = budget",
        "_budget:",
    ] {
        assert!(
            !exact_box.contains(forbidden),
            "semantic exact boxing must not bypass its budget through {forbidden}"
        );
    }

    let nested = production
        .split_once("fn prepare_nested_maps(")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("fn compare_nested_locations(")
                .map(|(body, _)| body)
        })
        .expect("nested Store semantic planner");
    for required in [
        "budget: Option<&SemanticWorkspaceBudget>",
        "self.register_fragment_root(root, budget)?;",
        "self.register_nested_root(root, budget)?;",
        "self.register_nested_edge(child, budget)?;",
        "\"persistent nested semantic entry checkpoints\",\n                budget,",
        "\"persistent nested semantic sort scratch\",\n                    budget,",
        "\"persistent nested semantic ordered indices\",\n                budget,",
    ] {
        assert!(
            nested.contains(required),
            "nested Store planner must retain {required}"
        );
    }
    for forbidden in [
        "reserve_semantic_vec(",
        "reserve_semantic_table(",
        ".try_reserve",
    ] {
        assert!(
            !nested.contains(forbidden),
            "nested Store planner must not grow through {forbidden}"
        );
    }

    let fragment = production
        .split_once("fn prepare_unreported_canonical_fragment_map_schedule(")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("fn prepare_canonical_fragment_map_schedule(")
                .map(|(body, _)| body)
        })
        .expect("Fragment canonical semantic planner");
    for required in [
        "let mut planner_scratch = budget.map(SemanticWorkspaceBudget::scratch);",
        "reserve_semantic_vec_with_budget(",
        "reserve_semantic_table_with_budget(",
        "exact_semantic_compare_using_budget(&left, &right, planner_budget)?;",
        "exact_semantic_hash_using_budget(",
        "validate_fragment_semantic_roots(&source, roots, planner_budget)?",
        "finish_semantic_exact_box(",
        "scratch.retain_known_payload_bytes(",
    ] {
        assert!(
            fragment.contains(required),
            "Fragment semantic planner must retain {required}"
        );
    }
    for forbidden in ["thread_local!", "static mut", ".try_reserve"] {
        assert!(
            !fragment.contains(forbidden),
            "Fragment semantic planner must not grow through {forbidden}"
        );
    }
    assert_eq!(fragment.matches("finish_semantic_exact_box(").count(), 4);

    let strict_eq = production
        .split_once("fn strict_eq(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn compare(").map(|(body, _)| body))
        .expect("HAMT strict equality route");
    assert!(strict_eq.contains(".exact_equal_operation("));
    assert!(!strict_eq.contains(".compare_roots("));

    let point_hash = section("fn hash_root(", "fn hash_root_bulk_preparation(");
    assert!(point_hash.contains("self.exact_hash_operation("));
    assert!(!point_hash.contains("hash_root_inner("));
    let bulk_hash = section(
        "fn hash_root_bulk_preparation(",
        "#[cfg(test)]\n    fn hash_root_with_operation_limit(",
    );
    assert!(bulk_hash.contains("self.hash_root_inner("));
    assert!(bulk_hash.contains("self.finish_nested_operation()"));
    assert!(!bulk_hash.contains("exact_hash_operation("));
    let bulk_signature = section("fn hash_root_with_signature(", "fn compare_roots(");
    assert!(bulk_signature.contains(".hash_root_inner("));
    assert!(bulk_signature.contains("self.finish_nested_operation()"));
    assert!(!bulk_signature.contains("exact_hash_operation("));
    let ordered_compare = section(
        "fn compare_roots(",
        "#[derive(Clone, Copy)]\nstruct PersistentSemantics;",
    );
    assert!(ordered_compare.contains("self.compare_roots_inner("));
    assert!(ordered_compare.contains("self.finish_nested_operation()"));
    assert!(!ordered_compare.contains("exact_equal_operation("));

    for (definition, expected) in [
        ("fn exact_hash_operation(", 1),
        ("fn exact_equal_operation(", 1),
        ("fn hash_root(", 1),
        ("fn hash_root_bulk_preparation(", 1),
        ("fn hash_root_with_signature(", 1),
        ("fn compare_roots(", 1),
        ("fn compare_roots_inner(", 1),
    ] {
        assert_eq!(
            production.matches(definition).count(),
            expected,
            "semantic production route census changed for {definition}"
        );
    }
    for (call, expected) in [
        ("workspace.hash_root(", 4),
        (".hash_root_bulk_preparation(", 1),
        (".hash_root_with_signature(", 1),
        ("workspace.compare_roots(", 7),
    ] {
        assert_eq!(
            production.matches(call).count(),
            expected,
            "semantic production caller census changed for {call}"
        );
    }

    let region = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("RegionSet storage source");
    let region_production = region
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final RegionSet tests boundary");
    let region_section = |start, end| {
        region_production
            .split_once(start)
            .map(|(_, tail)| tail)
            .and_then(|tail| tail.split_once(end).map(|(body, _)| body))
            .unwrap_or_else(|| panic!("missing guarded live semantic section {start} to {end}"))
    };
    let live_exact = region_section(
        "pub fn exact_equal(",
        "/// Compare two lexical resident roots with BEAM `==` semantics.",
    );
    assert!(live_exact.contains("self.semantic_equal(other, SemanticEquality::Exact)"));
    let live_equivalent = region_section(
        "pub fn equivalent_equal(",
        "/// Hash this lexical root under the same exact law used by resident",
    );
    assert!(live_equivalent.contains("self.semantic_equal(other, SemanticEquality::Equivalent)"));
    let live_hash = region_section("pub fn exact_hash(", "fn semantic_equal(");
    assert_eq!(
        live_hash.matches("LiveRegionSemanticSource::new(").count(),
        1
    );
    assert_eq!(
        live_hash
            .matches("PreparedSemanticOperation::try_prepare_with_limit(")
            .count(),
        1
    );
    assert_eq!(
        live_hash
            .matches("semantic_hash_prepared_operation(")
            .count(),
        1
    );
    assert!(!live_hash.contains("semantic_hash_with("));
    let live_equality = region_section(
        "fn semantic_equal(",
        "/// Project the arity of one direct tuple.",
    );
    assert_eq!(
        live_equality
            .matches("LiveRegionSemanticSource::new(")
            .count(),
        3
    );
    assert_eq!(
        live_equality
            .matches("PreparedSemanticOperation::try_prepare_with_limit(")
            .count(),
        1
    );
    assert_eq!(
        live_equality
            .matches("semantic_equal_prepared_operation(")
            .count(),
        2
    );
    assert_eq!(
        live_equality
            .matches("PreparedSemanticOperation::try_prepare(")
            .count(),
        1
    );
    assert!(!live_equality.contains("semantic_equal_with("));

    let live_open = region_section(
        "impl<'owner> LiveRegionSemanticSource<'owner> {",
        "impl LiveRegionSemanticSource<'_> {",
    );
    for required in [
        "LiveB5Source::open_region_set_detach(owner)",
        ".current_vm_wire_identity()",
        "owner,\n            source,\n            root,\n            local_node,\n            local_creation,",
    ] {
        assert!(
            live_open.contains(required),
            "live semantic source opening must retain {required}"
        );
    }
    for forbidden in [
        ".try_reserve",
        "SemanticWorkspaceBudget::new(",
        "PersistentSemanticForest::from_stores(",
        "discovery_scratch",
    ] {
        assert!(
            !live_open.contains(forbidden),
            "live semantic source opening must remain nonallocating and avoid {forbidden}"
        );
    }
    for (definition, expected) in [
        ("pub fn exact_equal(", 1),
        ("pub fn equivalent_equal(", 1),
        ("pub fn exact_hash(", 1),
        ("fn semantic_equal(", 1),
        ("fn exact_hash_with_limit(", 1),
        ("fn semantic_equal_with_limit(", 1),
        ("semantic_hash_prepared_operation(", 1),
        ("semantic_equal_prepared_operation(", 2),
        ("PreparedSemanticOperation::try_prepare_with_limit(", 2),
        ("LiveRegionSemanticSource::new(", 10),
    ] {
        assert_eq!(
            region_production.matches(definition).count(),
            expected,
            "live semantic route census changed for {definition}"
        );
    }
    assert_eq!(
        crate_production
            .matches("LiveRegionSemanticSource::new(")
            .count(),
        10,
        "recursive term source census must retain only the exact operation and narrow projection callers"
    );
    assert_eq!(
        crate_production
            .matches("PersistentSemanticForest::from_stores(")
            .count(),
        0,
        "live recursive term reads must use the prepublished Store forest"
    );
}

#[test]
fn selected_maps_snapshot_continuations_retain_only_opaque_roots_and_scalars() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let snapshot = fs::read_to_string(workspace.join("crates/dreamvm-bif-maps/src/snapshot.rs"))
        .expect("selected maps snapshot source");
    let production = snapshot
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("selected maps snapshot test boundary");

    for required in [
        "snapshot: YieldingMapSnapshotId",
        "accumulator: YieldingRootId",
        "YieldingMapSnapshotSeed::new(",
        "YieldingMapSnapshotDirection::Reverse",
        "context.advance_map_snapshot(self.snapshot, self.accumulator)?",
        "context.return_root(self.accumulator)?",
    ] {
        assert!(
            production.contains(required),
            "selected maps snapshot continuation must retain {required}"
        );
    }
    for forbidden in [
        "HamtIterationSnapshotBuilder",
        "HamtIterationSnapshot",
        "HamtMapStorage",
        "PersistentRoot",
        "SharedFragmentRoot",
        "ExecutionWord",
        "OwnedTerm",
        "OffHeapTerm",
        "Arc<",
        "map: YieldingRootId",
        "ordinal: usize",
        ".resume()",
    ] {
        assert!(
            !production.contains(forbidden),
            "selected maps snapshot continuation must not retain or call {forbidden}"
        );
    }
    for raw_term_spelling in ["Term,", "Term)", "Term>", "-> Term", ": Term"] {
        assert!(
            !production.contains(raw_term_spelling),
            "selected maps snapshot continuation must not expose raw Term through {raw_term_spelling}"
        );
    }

    let continuation = production
        .split_once("struct MapSnapshotContinuation")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn reductions_for").map(|(body, _)| body))
        .expect("selected maps snapshot continuation body");
    assert!(
        !continuation.contains("role: YieldingMapSnapshotRole"),
        "the continuation must not duplicate its purpose-bound snapshot role"
    );

    let construction =
        fs::read_to_string(workspace.join("crates/dreamvm-bif-maps/src/construction.rs"))
            .expect("maps construction source");
    let iteration = fs::read_to_string(workspace.join("crates/dreamvm-bif-maps/src/iteration.rs"))
        .expect("maps iteration source");
    for (source, role) in [
        (&construction, "YieldingMapSnapshotRole::Association"),
        (&iteration, "YieldingMapSnapshotRole::Key"),
        (&iteration, "YieldingMapSnapshotRole::Value"),
    ] {
        assert!(
            source.contains(role),
            "each selected direct-map consumer must use its purpose-bound snapshot role"
        );
    }
    let module = fs::read_to_string(workspace.join("crates/dreamvm-bif-maps/src/lib.rs"))
        .expect("maps module source");
    assert!(
        module
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nmod erts_internal;")
    );
    assert!(module.contains("#[cfg(feature = \"term-heap-kernel-migration\")]\nmod snapshot;"));
}

#[test]
fn yielding_map_snapshot_selector_uses_only_bounded_physical_progress() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let store = fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
        .expect("persistent-map store source");
    let selector = store
        .split_once("pub(super) fn prepare_representation_snapshot_import(")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("pub(super) fn belongs_to_vm(")
                .map(|(body, _)| body)
        })
        .expect("one purpose-bound representation snapshot selector");

    for required in [
        "PersistentMapSnapshotCheckpoint::Flat",
        "PersistentMapSnapshotCheckpoint::Hamt",
        ".cursor_from_checkpoint(checkpoint)",
        "self.map.cursor_rev()",
        "self.map.iter().nth(physical_ordinal)",
        "PERSISTENT_FLAT_MAP_LIMIT",
    ] {
        assert!(
            selector.contains(required),
            "snapshot selector must retain {required}"
        );
    }
    for forbidden in [
        "PersistentMapBorrowedOrder",
        "stable_sort_indices",
        ".sort(",
        "Vec::<",
        "try_reserve",
        "materialize_beam_key_order",
    ] {
        assert!(
            !selector.contains(forbidden),
            "snapshot selector must not allocate or sort through {forbidden}"
        );
    }
}
