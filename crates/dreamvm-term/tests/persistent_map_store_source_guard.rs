//! Source boundary for the detached persistent-map store authority.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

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
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let b5 = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let vm_identity =
        fs::read_to_string(manifest.join("src/vm_identity.rs")).expect("VM identity source");
    let kernel =
        fs::read_to_string(manifest.join("src/otp_hamt.rs")).expect("shared HAMT kernel source");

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
        "fn external_lease_observation(",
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
        "| PersistentMapTermFamily::NativeRecord => PersistentMapFamilyAdmission::FragmentCompound"
    ));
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
        .and_then(|tail| {
            tail.split_once("pub(super) enum JoinedFragmentLocalMagicIdentityRejection")
        })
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
        .split_once("fn external_lease_observation(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("struct PersistentMapScope"))
        .map(|(census, _)| census)
        .expect("one complete persistent Store binary-lease census");
    for required in [
        "let mut cursor = self.cursor()?;",
        "for root in [key, value]",
        "root.retained_binary_lease_observation()",
        ".checked_add(current.retained_words)",
        ".checked_add(current.lease_count)",
    ] {
        assert!(
            lease_census.contains(required),
            "lease census retains {required}"
        );
    }
    assert_eq!(
        production.matches("fn external_lease_observation(").count(),
        1
    );
    assert_eq!(
        b5.matches(".external_lease_observation()").count(),
        4,
        "descriptor observation, fresh preflight, tracing, and traversal validation share one census"
    );
    let descriptor_observe = b5
        .split_once("fn observe(&self) -> Result<HamtDescriptorObservation")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("enum HamtDescriptorRejection"))
        .map(|(body, _)| body)
        .expect("HAMT descriptor observation body");
    assert!(descriptor_observe.contains("binary_leases: self.store.external_lease_observation()?"));
    let fresh_validation = b5
        .split_once("fn validate_external_domains(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("struct DescriptorRecordPlan"))
        .map(|(body, _)| body)
        .expect("fresh external-domain validation body");
    assert!(fresh_validation.contains(".external_lease_observation()"));
    assert!(fresh_validation.contains("B5BuildRejection::PersistentMapStore"));
    let reachable_trace = b5
        .split_once("fn trace_b5_reachability(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn b5_trace_traversal_bound("))
        .map(|(body, _)| body)
        .expect("reachable B5 trace body");
    assert!(reachable_trace.contains(".external_lease_observation()"));
    assert!(reachable_trace.contains("fold_binary_lease_charge("));
    let traversal_bound = b5
        .split_once("fn b5_trace_traversal_bound(")
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("fn zeroed_trace_marks("))
        .map(|(body, _)| body)
        .expect("B5 traversal-bound validation body");
    assert!(traversal_bound.contains(".external_lease_observation()"));
    assert!(!traversal_bound.contains("fold_binary_lease_charge("));
    assert!(b5.contains("fn fresh(store: Arc<PersistentMapStore>) -> Self"));
    assert!(b5.contains("generation: BinaryLeaseGeneration::Young"));
    assert!(b5.contains("fn relocated(store: Arc<PersistentMapStore>, generation:"));
    assert!(b5.contains("source_descriptor.generation,"));
    assert!(!b5.contains("PersistentMapExternalLeaseClosureRequired"));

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
        "fn exact_semantic_equal<Left, Right>",
        "fn exact_semantic_compare<Left, Right>",
    ] {
        let offset = store.find(definition).expect("test-only oracle definition");
        let prefix = &store[..offset];
        let preceding = prefix.lines().rev().find(|line| !line.trim().is_empty());
        assert_eq!(
            preceding.map(str::trim),
            Some("#[cfg(test)]"),
            "{definition} must remain test-only"
        );
    }
}
