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
        "stable_sort_indices(&mut order, &mut scratch",
        "materialization_inline_bytes: size_of::<PersistentMapOrderedMaterialization>()",
        "assert!(size_of::<PersistentMapOrderedMaterialization>() == 24);",
        "key_root_clone_operations: usize_u64(key_clones)?",
        "value_root_clone_operations: usize_u64(value_clones)?",
        "SemanticResourceIdentity::Fragment(resource)",
        "owner.joined_resource_identity(resolved)",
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
        "PersistentMapTermFamily::Ref\n        | PersistentMapTermFamily::Port\n        | PersistentMapTermFamily::Pid => PersistentMapFamilyAdmission::FragmentScalar"
    ));
    assert!(!production.contains("NativeRecordSemanticKernel"));
    assert!(!production.contains("IdentityLease"));
    assert!(!production.contains("ResourceManifest"));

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
    assert!(!fragment_projection.contains(".materialize("));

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
        .find("stable_sort_indices(&mut order, &mut scratch")
        .expect("stable semantic sort");
    let first_clone = materializer
        .find("let key = entry.key().clone();")
        .expect("first retained root clone");
    assert!(
        sort < first_clone,
        "all sorting must complete before retained roots are cloned"
    );
    assert!(!materializer.contains("current_entry_handle"));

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
