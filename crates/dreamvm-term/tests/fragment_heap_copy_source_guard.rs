//! Source boundary for the private Fragment-to-B5 publication authority.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]

use std::fs;
use std::path::{Path, PathBuf};

fn rust_sources(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_sources(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            output.push(path);
        }
    }
}

#[test]
fn fragment_heap_copy_stays_private_safe_and_uses_one_consuming_commit_authority() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let planner =
        fs::read_to_string(manifest.join("src/execution_word/region_set/storage/fragment_copy.rs"))
            .expect("Fragment copy planner source");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let lifecycle_production = lifecycle
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("Fragment lifecycle production prefix");
    let structural = fs::read_to_string(manifest.join("src/execution_word/structural_fragment.rs"))
        .expect("structural Fragment source");
    let persistent_map =
        fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
            .expect("persistent map store source");
    let storage_production = storage
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("B5 storage production prefix");
    let structural_production = structural
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("structural Fragment production prefix");
    let persistent_map_production = persistent_map
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("persistent Store production prefix");
    let crate_production = [
        structural_production,
        planner.as_str(),
        persistent_map_production,
    ]
    .concat();
    let persistent_roots =
        fs::read_to_string(manifest.join("src/execution_word/persistent_map.rs"))
            .expect("persistent root source");
    let identities =
        fs::read_to_string(manifest.join("src/vm_identity.rs")).expect("VM identity source");
    let execution_word = fs::read_to_string(manifest.join("src/execution_word.rs"))
        .expect("execution-word feature surface");
    let library = fs::read_to_string(manifest.join("src/lib.rs")).expect("term crate surface");

    for forbidden in [
        "unsafe",
        "OffHeapTerm",
        "Compact",
        "UniqueAttachmentCandidate",
        "AttachedUnique",
        "FragmentAttachmentDestinationClaim",
        "PublicationTargetClaim",
        "RegionAttachment",
        "AttachmentGeneration",
        "Claim",
        "Witness",
        "Guard",
        "pub fn",
        "pub struct",
        "pub enum",
    ] {
        assert!(
            !planner.contains(forbidden),
            "the safe child planner must not contain {forbidden}"
        );
    }
    for owning_term in ["Term::", "<Term>", " Term,", " Term)", " Term {"] {
        assert!(
            !planner.contains(owning_term),
            "the child planner must not convert owning Term storage"
        );
    }

    let install = storage
        .split("fn prepare_fragment_heap_copy_transit")
        .nth(1)
        .and_then(|suffix| suffix.split("pub(super) fn build_empty").next())
        .expect("one lexical Fragment install cohort");
    for forbidden in [
        "UniqueAttachmentCandidate",
        "AttachedUnique",
        "FragmentAttachmentDestinationClaim",
        "PublicationTargetClaim",
        "RegionAttachment",
        "AttachmentGeneration",
        "OffHeapTerm",
    ] {
        assert!(
            !install.contains(forbidden),
            "the 5b install must not borrow historical authority {forbidden}"
        );
    }
    for owning_term in ["Term::", "<Term>", " Term,", " Term)", " Term {"] {
        assert!(
            !install.contains(owning_term),
            "the 5b install must not convert owning Term storage"
        );
    }
    assert_eq!(
        storage
            .matches("fn prepare_fragment_heap_copy_transit")
            .count(),
        1,
        "one private transit preparation entry"
    );
    assert_eq!(
        storage.matches("fn install_fragment_copy_inner").count(),
        1,
        "one private install transaction"
    );
    let authorized_commit_paths = [
        "a validated direct term build publishes one handle",
        "a validated Fragment copy publishes one handle",
        "a validated multi-source Fragment copy publishes one handle",
        "a validated collection candidate publishes one handle",
        "a validated relocation draft publishes one handle",
    ];
    for message in authorized_commit_paths {
        assert_eq!(
            storage.matches(message).count(),
            1,
            "the named publication path must consume the replacement authority once: {message}"
        );
    }
    assert_eq!(
        storage.matches(".commit_stopped_replacement(").count(),
        authorized_commit_paths.len(),
        "only the named publication paths may consume the replacement authority"
    );
    assert_eq!(
        storage.matches("fn commit_stopped_replacement(").count(),
        1,
        "one consuming physical replacement implementation remains"
    );
    let commit = storage
        .split("fn commit_stopped_replacement(")
        .nth(1)
        .and_then(|suffix| suffix.split("fn prepare_stopped_relocation(").next())
        .expect("one physical replacement implementation body");
    for required in [
        "let replacement = candidate.handle.expect(message);",
        "expect(\"a stopped replacement consumes one live owner\")",
        "candidate.handle = None;",
        "self.handle = Some(replacement);",
        "B5RetirementGuard::new(previous, retirement).finish()",
    ] {
        assert!(
            commit.contains(required),
            "the replacement commit must preserve its consuming authority law: {required}"
        );
    }

    for type_name in ["FragmentHeapCopyTransit", "FragmentHeapCopySource"] {
        assert!(lifecycle.contains(&format!("pub(super) struct {type_name}")));
        assert!(!lifecycle.contains(&format!("impl Clone for {type_name}")));
        assert!(!lifecycle.contains(&format!("impl Copy for {type_name}")));
    }
    assert!(
        lifecycle.contains("assert_send::<FragmentHeapCopyTransit>();"),
        "the inert transit remains movable to a same-VM receiver"
    );

    for variant in ["Ref", "Port", "Pid"] {
        assert!(
            structural.contains(&format!("FragmentObjectShape::{variant}")),
            "the canonical Fragment shape must enumerate VM-local {variant}"
        );
        assert!(
            planner.contains(&format!("FragmentObjectShape::{variant}")),
            "the sole full-locus planner must consume VM-local {variant}"
        );
    }
    assert!(
        structural.contains("FragmentObjectShape::NativeRecord"),
        "the canonical structural vocabulary must name NativeRecord"
    );
    assert!(
        planner.contains("FragmentObjectShape::NativeRecord"),
        "the sole full-locus planner must consume NativeRecord"
    );
    assert!(
        structural.contains("FragmentObjectShape::FlatMap"),
        "the canonical structural vocabulary must name FlatMap"
    );
    assert!(
        planner.contains("FragmentObjectShape::FlatMap"),
        "the sole full-locus planner must consume FlatMap"
    );
    assert!(
        structural.contains("FragmentObjectShape::HamtMap"),
        "the canonical structural vocabulary must name the raw-HAMT pair carrier"
    );
    assert!(
        planner.contains("FragmentObjectShape::HamtMap"),
        "the sole full-locus planner must consume the raw-HAMT pair carrier"
    );
    assert!(
        structural.contains("FragmentObjectShape::Fun"),
        "the canonical structural vocabulary must name Fun"
    );
    assert!(
        planner.contains("FragmentObjectShape::Fun"),
        "the sole full-locus planner must consume Fun"
    );
    assert_eq!(
        structural_production
            .matches("pub(super) fn fun_projection(")
            .count(),
        1,
        "one canonical sealed Fun projection remains"
    );
    assert_eq!(
        planner.matches(".fun_projection(root)").count(),
        1,
        "the copy planner has one Fun projection consumer"
    );
    assert_eq!(
        structural_production.matches(".fun_projection(").count(),
        1,
        "the structural container visitor is the only in-module Fun projection consumer"
    );
    assert_eq!(
        persistent_map_production
            .matches(".fun_projection(")
            .count(),
        1,
        "the unified semantic adapter is the only Store Fun projection consumer"
    );
    let authorized_prepared_fun_uses = [
        "PreparedFragmentDescriptor::Fun(PreparedFragmentFun {",
        "PreparedFragmentDescriptor::Fun(fun) => {",
        "| PreparedFragmentDescriptor::Fun(_)",
    ];
    for prepared_fun_use in authorized_prepared_fun_uses {
        assert_eq!(
            planner.matches(prepared_fun_use).count(),
            1,
            "the prepared Fun carrier has one named planner purpose: {prepared_fun_use}"
        );
    }
    assert_eq!(
        planner.matches("PreparedFragmentDescriptor::Fun").count(),
        authorized_prepared_fun_uses.len(),
        "only construction, accounting, and binary rejection consume the prepared Fun carrier"
    );
    assert_eq!(
        storage_production
            .matches("PreparedFragmentDescriptor::Fun")
            .count(),
        1,
        "B5 installation consumes the prepared Fun carrier once"
    );
    assert_eq!(
        storage_production
            .matches("ResidentFunDescriptor {")
            .count(),
        4,
        "one declaration, one inherent impl, and two resident Fun construction paths remain"
    );
    let fragment_fun_projection = structural_production
        .split_once("pub(super) struct FragmentFunProjection")
        .and_then(|(_, suffix)| suffix.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("one private Fragment Fun projection declaration");
    let prepared_fun = planner
        .split_once("pub(super) struct PreparedFragmentFun")
        .and_then(|(_, suffix)| suffix.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("one private prepared Fun declaration");
    let resident_fun = storage_production
        .split_once("struct ResidentFunDescriptor")
        .and_then(|(_, suffix)| suffix.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("one private resident Fun declaration");
    for forbidden in [
        "CallableGenerationLease",
        "CodeServer",
        "DreamModule",
        "CodeBindingLease",
        "BindingOpen",
        "NativeCodeService",
        "Arc<",
        "HashMap<",
        "Term",
        "OffHeapTerm",
        "PersistentRoot",
        "SharedFragmentRoot",
        "ResourceRef",
        "MagicPayload",
        "BinaryOwnerLease",
    ] {
        assert!(
            !fragment_fun_projection.contains(forbidden)
                && !prepared_fun.contains(forbidden)
                && !resident_fun.contains(forbidden),
            "dormant Fun carriers must not retain runtime authority {forbidden}"
        );
    }
    assert!(
        !structural_production
            .contains("#[derive(Clone)]\npub(super) struct FragmentFunProjection"),
        "the borrowed Fun projection stays non-owning and non-cloneable"
    );
    assert!(
        storage_production.contains("struct ResidentFunProjection<'owner>"),
        "resident Fun observation remains a private borrow-only carrier"
    );
    assert!(
        !storage_production.contains("pub struct ResidentFunProjection<'owner>"),
        "resident Fun observation must not become public authority"
    );
    assert_eq!(
        storage_production
            .matches("fn project_fun_descriptor(")
            .count(),
        1,
        "one private resident Fun projector remains"
    );
    let authorized_resident_fun_projections = [
        "let fun = self\n                        .owner\n                        .project_fun_descriptor(reference)",
        "DescriptorRecordKind::ResidentFun => self\n                    .owner\n                    .project_fun_descriptor(reference)",
    ];
    for projection in authorized_resident_fun_projections {
        assert_eq!(
            storage_production.matches(projection).count(),
            1,
            "the resident Fun projector has one named semantic-source purpose: {projection}"
        );
    }
    assert_eq!(
        storage_production
            .matches(".project_fun_descriptor(")
            .count(),
        authorized_resident_fun_projections.len(),
        "only semantic header and field observation project resident Fun state"
    );
    assert!(storage.contains(
        "DescriptorRecordKind::ResidentFun => Err(\n                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection"
    ));
    assert_eq!(
        structural
            .matches("pub(super) fn native_record_projection(")
            .count(),
        1,
        "one canonical sealed NativeRecord projection remains"
    );
    let authorized_native_record_projections = [
        "fn push_module_literal_local_children(",
        "frame.root.shape() == FragmentObjectShape::NativeRecord",
        "FragmentObjectShape::NativeRecord => {\n                            let projection",
    ];
    for projection_purpose in authorized_native_record_projections {
        assert_eq!(
            planner.matches(projection_purpose).count(),
            1,
            "the NativeRecord planner has one named purpose: {projection_purpose}"
        );
    }
    assert_eq!(
        planner.matches(".native_record_projection(").count(),
        authorized_native_record_projections.len(),
        "only module-literal traversal, general traversal, and descriptor preparation project NativeRecord values"
    );
    assert_eq!(
        persistent_map.matches(".native_record_projection(").count(),
        11,
        "the unified semantic adapters remain the only NativeRecord projection consumers"
    );
    assert_eq!(
        planner.matches("copy_faults.check_allocation(").count(),
        5,
        "binary data, record boxes, FlatMap, and Fun source boxes retain named allocation seams"
    );
    for site in [
        "BeforeBinaryInlineDataBox",
        "BeforeNativeRecordFieldNamesBox",
        "BeforeNativeRecordSourceChildrenBox",
        "BeforeFlatMapSourceChildrenBox",
        "BeforeFunSourceChildrenBox",
    ] {
        assert_eq!(
            planner
                .matches(&format!("FragmentHeapCopyFaultPoint::{site}"))
                .count(),
            1,
            "the planner must retain exactly one {site} allocation seam"
        );
    }
    assert_eq!(
        storage.matches("copy_faults.check_allocation(").count(),
        3,
        "record, FlatMap, and Fun destination-child boxes retain named allocation seams"
    );
    assert_eq!(
        structural
            .matches("pub(super) fn structural_map_projection(")
            .count(),
        1,
        "one canonical sealed structural-map projection remains"
    );
    let authorized_planner_map_projections = [
        "fn prepare_module_literal_hamt_stores(",
        "FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {",
    ];
    for projection_purpose in authorized_planner_map_projections {
        assert_eq!(
            planner.matches(projection_purpose).count(),
            1,
            "the structural-map planner has one named purpose: {projection_purpose}"
        );
    }
    assert_eq!(
        planner.matches(".structural_map_projection(root)").count(),
        authorized_planner_map_projections.len(),
        "only module-literal HAMT preparation and descriptor preparation project structural maps"
    );
    let compact_lineage = persistent_map_production
        .split("pub(super) fn compact_module_literal_lineage(")
        .nth(1)
        .and_then(|suffix| suffix.split("fn map_index(").next())
        .expect("module-literal lineage compaction body");
    let ordered_pair = persistent_map_production
        .split("fn ordered_pair(")
        .nth(1)
        .and_then(|suffix| suffix.split("pub(super) fn ordered_copy_pair(").next())
        .expect("ordered-pair body");
    let fragment_map_semantic_source = persistent_map_production
        .split("impl<'owner, Owner> FragmentMapSemanticSource<'owner, Owner>")
        .nth(1)
        .and_then(|suffix| suffix.split("fn validate_fragment_semantic_roots").next())
        .expect("fragment map semantic source implementation");
    let object_field_value = fragment_map_semantic_source
        .split("fn object_field_value(")
        .nth(1)
        .expect("semantic object-field body");
    let fragment_field_count = persistent_map_production
        .split("fn fragment_object_field_count(")
        .nth(1)
        .and_then(|suffix| suffix.split("fn fragment_object_field(").next())
        .expect("fragment object-field count body");
    let canonical_schedule = persistent_map_production
        .split("fn prepare_unreported_canonical_fragment_map_schedule(")
        .nth(1)
        .and_then(|suffix| {
            suffix
                .split("fn prepare_canonical_fragment_map_schedule(")
                .next()
        })
        .expect("canonical fragment-map schedule body");
    for (body, expected, purpose) in [
        (compact_lineage, 1, "module-literal lineage compaction"),
        (ordered_pair, 1, "ordered-pair lookup"),
        (object_field_value, 1, "semantic object-field lookup"),
        (fragment_field_count, 1, "fragment field-count observation"),
        (canonical_schedule, 4, "canonical map scheduling"),
    ] {
        assert_eq!(
            body.matches(".structural_map_projection(").count(),
            expected,
            "the structural-map projection remains bounded to {purpose}"
        );
    }
    assert_eq!(
        persistent_map
            .matches(".structural_map_projection(")
            .count(),
        8,
        "only the named lineage and semantic-map purposes project structural maps"
    );
    assert_eq!(
        crate_production
            .matches(".structural_map_projection(")
            .count(),
        planner.matches(".structural_map_projection(").count()
            + persistent_map_production
                .matches(".structural_map_projection(")
                .count(),
        "only the B5 planner and Store semantic engine consume structural map projection"
    );
    assert_eq!(
        planner
            .matches("prepare_fragment_copy_map_schedule(source, &roots)")
            .count(),
        1,
        "B5 copy invokes the shared map scheduler once before object planning"
    );
    assert_eq!(
        planner
            .matches(".ordered_copy_pair(source, root, index)")
            .count(),
        1,
        "B5 copy obtains canonical pairs only through the shared schedule"
    );
    assert!(planner.contains("PreparedFragmentDescriptor::FlatMap("));
    assert!(storage.contains("FlatMapPhysicalOrder::CanonicalAtBuild"));
    assert!(storage.contains("FlatMapPhysicalOrder::RetainedLifecycleOrder"));
    assert!(
        planner.contains("ModuleLiteralMapLineage")
            && planner.contains("struct PreparedModuleLiteralHamtStores")
            && planner.contains("HamtDescriptor::fresh(store)"),
        "module-literal HAMTs retain their selected persistent lineage through one prepared store cohort"
    );
    for forbidden in [
        "PersistentFragmentSemanticEdge",
        "SharedFragmentRoot",
        "FragmentManifest",
        "ObjectKind::HamtMap",
        "OtpHamtMap",
        "RandomState",
        "imbl::",
    ] {
        assert!(
            !planner.contains(forbidden),
            "Fragment copy must not acquire {forbidden}"
        );
    }
    assert!(
        structural.contains(
            "ObjectKind::FlatMap if payload.len() % 2 == 0 => FragmentObjectShape::FlatMap"
        )
    );
    assert!(
        structural.contains(
            "ObjectKind::HamtMap\n            if fragment_persistent_map_payload(payload, offset).is_ok()\n                || payload.len() % 2 == 0"
        ),
        "HAMT shape admission accepts one sealed Store payload or a topology-neutral raw pair carrier"
    );
    assert!(planner.contains("FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {"));
    assert!(
        structural.contains(
            "FragmentObjectShape::NativeRecord\n            | FragmentObjectShape::Binary\n            | FragmentObjectShape::BitBinary"
        ),
        "historical container projection must reject records and binaries"
    );
    for forbidden in [
        "fragment_native_record(",
        "fragment_record_metadata(",
        "pub struct FragmentNativeRecordProjection",
        "pub enum FragmentNativeRecordProjection",
    ] {
        assert!(
            !structural.contains(forbidden)
                && !execution_word.contains(forbidden)
                && !library.contains(forbidden),
            "no public or parallel NativeRecord construction authority may appear: {forbidden}"
        );
    }
    assert_eq!(
        structural
            .matches("fn validate_local_identity_payload(")
            .count(),
        1,
        "one canonical structural identity scanner remains"
    );
    assert_eq!(
        structural
            .matches("pub(super) fn identity_projection(")
            .count(),
        1,
        "one canonical scalar identity projection remains"
    );
    assert!(
        planner.contains(".materialize(source.vm())"),
        "identity reconstruction must use the exact Fragment source VM"
    );
    assert_eq!(
        planner.matches(".identity_projection(").count(),
        2,
        "the full-copy planner validates and materializes each identity leaf"
    );
    assert_eq!(
        persistent_map.matches(".identity_projection(").count(),
        2,
        "the shared semantic adapters project same-VM identity leaves"
    );
    assert_eq!(
        planner.matches(".materialize(source.vm())").count(),
        2,
        "identity shells and normalized Fun creator provenance materialize through two exact-VM sites"
    );
    assert_eq!(
        structural.matches(".identity_projection(").count(),
        1,
        "the structural module retains one in-module projection test"
    );
    let identity_production = identities
        .split("#[cfg(test)]\nmod tests")
        .next()
        .expect("VM identity production prefix");
    assert_eq!(
        identity_production.matches(".materialize(").count(),
        0,
        "the payload implementation contains no hidden materialization call"
    );
    assert!(
        identities.contains("pub(crate) enum ValidatedLocalIdentityPayload"),
        "the shared scalar validator stays crate-private"
    );
    assert!(
        identities.contains("pub(crate) enum LocalIdentityMaterialization"),
        "the shared materialization result stays crate-private"
    );
    for forbidden in [
        "pub enum ValidatedLocalIdentityPayload",
        "pub enum LocalIdentityMaterialization",
        "FragmentIdentityShape",
        "LocalFragmentIdentityShape",
    ] {
        assert!(
            !identities.contains(forbidden) && !structural.contains(forbidden),
            "no parallel or public Fragment identity authority may appear: {forbidden}"
        );
    }
    for forbidden in [
        "ValidatedLocalIdentityPayload",
        "LocalIdentityMaterialization",
    ] {
        assert!(
            !execution_word.contains(&format!("pub use vm_identity::{forbidden}"))
                && !execution_word.contains(&format!("pub use crate::vm_identity::{forbidden}"))
                && !library.contains(&format!("pub use vm_identity::{forbidden}"))
                && !library.contains(&format!("pub use crate::vm_identity::{forbidden}")),
            "private identity payload {forbidden} must not be re-exported"
        );
    }
    let fragment_storage =
        fs::read_to_string(manifest.join("src/execution_word/fragment_storage.rs"))
            .expect("Fragment word proof source");
    for forbidden in [
        "fragment_ref(",
        "fragment_reference_payload(",
        "fragment_port(",
        "fragment_pid(",
        "fragment_local_identity(",
    ] {
        assert!(
            !fragment_storage.contains(forbidden)
                && !structural.contains(forbidden)
                && !execution_word.contains(forbidden),
            "no specialized public scalar constructor may appear: {forbidden}"
        );
    }
    assert!(lifecycle.contains("pub struct LocalFragmentManifest {"));
    assert!(lifecycle.contains("inner: ExternalManifest<FragmentLeaseCarrier>"));
    assert!(!lifecycle.contains("impl Clone for LocalFragmentManifest"));
    for forbidden in [
        "pub struct FragmentLeaseCarrier",
        "pub struct FragmentBinarySourceGroup",
        "pub struct FragmentManifestBuilder",
    ] {
        assert!(
            !lifecycle.contains(forbidden),
            "private carrier escaped: {forbidden}"
        );
        assert!(!execution_word.contains(forbidden) && !library.contains(forbidden));
    }
    assert_eq!(
        lifecycle.matches("fn joined_binary_projection(").count(),
        2,
        "one backing join and one heap-copy source forwarding seam remain"
    );
    let authorized_binary_projections = [
        ".binary_projection(carrier_root)",
        ".binary_projection(resolved)",
        ".binary_projection(carrier)",
    ];
    for projection in authorized_binary_projections {
        assert_eq!(
            lifecycle_production.matches(projection).count(),
            1,
            "the binary projection has one named lifecycle purpose: {projection}"
        );
    }
    assert_eq!(
        lifecycle_production.matches(".binary_projection(").count(),
        authorized_binary_projections.len(),
        "only manifest validation, requested-root joining, and carrier joining project structural binaries"
    );
    assert_eq!(
        lifecycle
            .matches("self.backing().joined_binary_projection(root)")
            .count(),
        1,
        "the heap-copy source forwards exactly once to the proven backing join"
    );
    assert_eq!(
        planner
            .matches(".joined_binary_projection(frame.root)")
            .count(),
        1,
        "the planner has one joined owner-bearing binary projection consumer"
    );
    assert_eq!(
        lifecycle.matches("fn joined_binary_semantic_view(").count(),
        3,
        "one backing view plus shared-root and heap-copy forwarding seams remain"
    );
    assert_eq!(
        lifecycle
            .matches("self.joined_binary_projection(resolved)?")
            .count(),
        1,
        "the restricted bit view is the sole second consumer of the manifest join"
    );
    assert_eq!(
        persistent_roots
            .matches("fn joined_binary_semantic_view(")
            .count(),
        2,
        "the root and operation edge expose restricted bit-only projections"
    );
    assert!(!planner.contains(".leases()") && !planner.contains(".lease("));
    assert!(!planner.contains(".binary_projection("));
    assert_eq!(
        lifecycle.matches("fn joined_resource_projection(").count(),
        2,
        "one Resource backing join and one heap-copy source forwarding seam remain"
    );
    assert_eq!(
        lifecycle.matches(".resource_projection(resolved)").count(),
        1,
        "lifecycle alone joins structural Resource projection to its carrier"
    );
    assert_eq!(
        lifecycle_production
            .matches(".joined_resource_projection(resolved)")
            .count(),
        1,
        "one opaque Resource identity projection consumes the manifest join"
    );
    assert_eq!(
        lifecycle.matches("fn joined_resource_identity(").count(),
        2,
        "shared-root and heap-copy seams expose opaque Resource identity"
    );
    assert_eq!(
        persistent_roots
            .matches("fn joined_resource_identity(")
            .count(),
        2,
        "the root and operation edge forward opaque Resource identity"
    );
    assert_eq!(
        persistent_map
            .matches(".joined_resource_identity(resolved)")
            .count(),
        3,
        "the Store adapters and unified prepared source consume opaque Resource identity"
    );
    assert_eq!(
        lifecycle
            .matches("self.backing().joined_resource_projection(root)")
            .count(),
        1,
        "the heap-copy source forwards exactly once to the proven Resource join"
    );
    assert_eq!(
        planner
            .matches(".joined_resource_projection(frame.root)")
            .count(),
        1,
        "the planner has one joined owner-bearing Resource projection consumer"
    );
    assert!(!planner.contains(".resource_projection("));
    assert_eq!(
        planner
            .matches("FragmentHeapCopyFaultPoint::AfterResourcePrepared")
            .count(),
        1,
        "the prepared Resource cache has one deterministic terminal seam"
    );
    assert_eq!(
        lifecycle.matches("fn joined_magic_projection(").count(),
        3,
        "one MagicRef backing join plus shared-root detachment and heap-copy forwarding seams remain"
    );
    assert_eq!(
        lifecycle.matches(".magic_projection(resolved)").count(),
        1,
        "lifecycle alone joins structural MagicRef projection to its carrier"
    );
    assert_eq!(
        lifecycle
            .matches("self.fragment.backing.joined_magic_projection(resolved)")
            .count(),
        1,
        "one selected shared-root detachment seam forwards the proven MagicRef join"
    );
    assert_eq!(
        lifecycle
            .matches("self.backing().joined_magic_projection(root)")
            .count(),
        1,
        "the heap-copy source forwarding seam remains unique"
    );
    assert_eq!(
        planner
            .matches(".joined_magic_projection(frame.root)")
            .count(),
        1,
        "the planner has one joined owner-bearing MagicRef projection consumer"
    );
    assert_eq!(
        planner
            .matches("FragmentHeapCopyFaultPoint::AfterMagicPrepared")
            .count(),
        1,
        "the prepared MagicRef cache has one deterministic terminal seam"
    );
    assert!(persistent_map.contains(
        "PersistentMapTermFamily::Ref\n        | PersistentMapTermFamily::MagicRef\n        | PersistentMapTermFamily::Port\n        | PersistentMapTermFamily::Pid => PersistentMapFamilyAdmission::FragmentScalar"
    ));
    assert!(!persistent_map.contains("MagicManifest"));
    assert_eq!(
        lifecycle.matches("fn joined_local_magic_identity(").count(),
        3,
        "one manifest join plus shared-root and heap-copy forwarding seams admit local Magic identity"
    );
    assert_eq!(
        persistent_roots
            .matches("fn joined_local_magic_identity(")
            .count(),
        2,
        "the root and operation edge forward restricted local Magic identity"
    );
    assert_eq!(
        persistent_map
            .matches(".joined_local_magic_identity(resolved)")
            .count(),
        3,
        "the Store adapters and unified prepared source consume local Magic identity"
    );
    assert_eq!(
        lifecycle
            .matches("pub(super) fn begin_magic_source(")
            .count(),
        1,
        "one legacy MagicRef Fragment source constructor remains"
    );
    let magic_source = lifecycle
        .find("pub(super) fn begin_magic_source(")
        .expect("legacy MagicRef Fragment source constructor");
    let preceding = lifecycle[..magic_source]
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty());
    assert_eq!(
        preceding.map(str::trim),
        Some("#[cfg(test)]"),
        "legacy MagicRef Fragment construction must remain test-only"
    );

    let external_owner = lifecycle_production
        .split_once("enum FragmentExternalIdentityOwner {")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("impl FragmentExternalIdentityOwner")
                .map(|(body, _)| body)
        })
        .expect("one private ordinary External identity owner");
    for required in ["Ref(Ref)", "Port(Port)", "Pid(Pid)"] {
        assert!(external_owner.contains(required));
    }
    for forbidden in [
        "pub ",
        "pub(super)",
        "derive(Clone",
        "ExternalNodeLease",
        "Arc<",
        "cache",
    ] {
        assert!(
            !external_owner.contains(forbidden),
            "the whole ordinary External identity owner must not expose {forbidden}"
        );
    }
    let external_view = lifecycle_production
        .split_once("pub(super) struct JoinedFragmentExternalIdentitySemantic<'backing>")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("pub(super) enum B5ExternalIdentityHandoff")
                .map(|(body, _)| body)
        })
        .expect("one lifetime-bound ordinary External semantic view");
    assert!(external_view.contains("owner: &'backing FragmentExternalIdentityOwner"));
    assert!(external_view.contains("vm: &'backing VmIdentityDomain"));
    let external_view_fields = external_view
        .split_once('{')
        .map(|(_, tail)| tail)
        .and_then(|tail| tail.split_once("\n}").map(|(fields, _)| fields))
        .expect("ordinary External semantic view fields");
    for forbidden in [
        "Atom",
        "Ref",
        "Port",
        "Pid",
        "ExternalNodeLease",
        "Arc<",
        "cache",
    ] {
        assert!(
            !external_view_fields.contains(forbidden),
            "the borrowed ordinary External view must not store {forbidden}"
        );
    }
    for forbidden in [
        "ExternalNodeLease",
        "clone_exact",
        "to_erly",
        "materialize",
        "cache",
    ] {
        assert!(
            !external_view.contains(forbidden),
            "the borrowed ordinary External view must not carry {forbidden}"
        );
    }
    assert_eq!(
        lifecycle_production
            .matches("fn has_joined_external_identity(")
            .count(),
        1
    );
    assert_eq!(
        planner
            .matches(".has_joined_external_identity(frame.root)")
            .count(),
        1
    );
    assert_eq!(
        lifecycle_production
            .matches("fn joined_external_identity_semantic_for_store(")
            .count(),
        1
    );
    assert_eq!(
        persistent_map_production
            .matches(".joined_external_identity_semantic_for_store(resolved)")
            .count(),
        1
    );
    assert_eq!(
        lifecycle_production
            .matches("fn clone_external_identity_for_b5(")
            .count(),
        2
    );
    assert_eq!(
        planner
            .matches(".clone_external_identity_for_b5(root)")
            .count(),
        1
    );
    for variant in ["Ref", "Port", "Pid"] {
        let qualified = format!("B5ExternalIdentityHandoff::{variant}");
        let lifecycle_mints = lifecycle_production.matches(&qualified).count();
        let sibling_roles = crate_production.matches(&qualified).count();
        assert_eq!(
            lifecycle_mints + sibling_roles,
            3,
            "{variant} handoff has one lifecycle mint and two exhaustive planner matches"
        );
        assert_eq!(
            lifecycle_mints, 1,
            "{variant} handoff is minted only by the exact lifecycle join"
        );
        assert_eq!(
            sibling_roles, 2,
            "{variant} handoff has no sibling role beyond the planner matches"
        );
        assert_eq!(
            planner
                .matches(&format!(
                    "Some(B5ExternalIdentityHandoff::{variant}(identity))"
                ))
                .count(),
            1,
            "{variant} handoff has one successful planner consumption"
        );
        assert_eq!(
            planner
                .matches(&format!("B5ExternalIdentityHandoff::{variant}(_)"))
                .count(),
            1,
            "{variant} handoff participates once in the shape-mismatch rejection"
        );
    }
    assert!(
        lifecycle.contains("#[cfg(test)]\npub(super) struct FragmentExternalIdentitySourceGroup")
    );
    for constructor in [
        "begin_external_ref_source",
        "begin_external_port_source",
        "begin_external_pid_source",
    ] {
        let start = lifecycle
            .find(&format!("pub(super) fn {constructor}("))
            .expect("ordinary External proof constructor");
        let preceding = lifecycle[..start]
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty());
        assert_eq!(
            preceding.map(str::trim),
            Some("#[cfg(test)]"),
            "ordinary External constructor {constructor} must stay proof-only"
        );
    }
    let external_handoff = lifecycle_production
        .split_once("pub(super) enum B5ExternalIdentityHandoff {")
        .map(|(_, tail)| tail)
        .and_then(|tail| {
            tail.split_once("/// Why a joined MagicRef")
                .map(|(body, _)| body)
        })
        .expect("one move-only ordinary External B5 handoff");
    for required in ["Ref(Ref)", "Port(Port)", "Pid(Pid)"] {
        assert!(external_handoff.contains(required));
    }
    for forbidden in [
        "derive(Clone",
        "impl Clone",
        "ExternalNodeLease",
        "route",
        "registry",
        "cache",
    ] {
        assert!(
            !external_handoff.contains(forbidden),
            "the move-only B5 handoff must not acquire {forbidden}"
        );
    }
    let authorized_external_identity_observations = [
        "external.with_parts(|kind, external_node, external_creation, external_numeric| {",
        "external.with_parts(|kind, node, creation, numeric| {",
        "left.with_parts(|kind, left_node, left_creation, left_numeric| {",
        "right.with_parts(|right_kind, right_node, right_creation, right_numeric| {",
        "identity.with_parts(|kind, _, _, numeric| match (kind, numeric) {",
    ];
    for observation in authorized_external_identity_observations {
        assert_eq!(
            crate_production.matches(observation).count(),
            1,
            "the external identity has one named semantic observation: {observation}"
        );
    }
    assert_eq!(
        crate_production.matches(".with_parts(").count(),
        authorized_external_identity_observations.len(),
        "only comparison and hashing observe the sealed external identity parts"
    );
    assert_eq!(
        crate_production
            .matches(".with_local_node_creation(")
            .count(),
        1
    );
    for forbidden in [
        "ExternalNodeLease",
        "Ref::external",
        "Port::external",
        "Pid::external",
        "external_with_lease",
        "to_erly",
    ] {
        assert!(
            !persistent_map_production.contains(forbidden),
            "Store semantics must not reconstruct ordinary External authority {forbidden}"
        );
    }
    for deleted_attachment in [
        "transition_for_fragment_attachment",
        "into_transit(",
        "UniqueAttachmentCandidate",
        "InTransitUniqueFragment",
    ] {
        assert!(
            !lifecycle.contains(deleted_attachment),
            "the Fragment lifecycle must not regrow the deleted 5c attachment path \
             ({deleted_attachment})"
        );
    }
    assert!(lifecycle.contains("arm_contained_binary_owner_drop_fault"));
    assert!(lifecycle.contains("core::mem::forget(payload)"));
    for forbidden in ["ProcessHeap", "OffHeapTerm", "MatchContext"] {
        assert!(
            !lifecycle.contains(forbidden),
            "Fragment manifest gained {forbidden}"
        );
    }
    for forbidden in ["ExternalPid", "ExternalPort", "ExternalRef"] {
        assert!(
            !planner.contains(forbidden),
            "the private planner must not admit external or magic identity family {forbidden}"
        );
    }
    let owned_term_visit =
        fs::read_to_string(manifest.join("src/execution_word/owned_term_visit.rs"))
            .expect("consuming OwnedTerm visitor source");
    assert_eq!(
        owned_term_visit
            .matches(".clone_external_identity_for_portable(resolved)")
            .count(),
        1,
        "the consuming OwnedTerm visitor has one purpose-specific External identity handoff"
    );
    assert_eq!(
        owned_term_visit
            .matches("B5ExternalIdentityHandoff::")
            .count(),
        3,
        "the consuming visitor handles Ref, Port, and Pid handoffs exhaustively"
    );
    for (projection, expected) in [
        (".identity_projection(", 1),
        (".fun_projection(", 1),
        (".native_record_projection(", 1),
        (".structural_map_projection(", 2),
        (".joined_magic_projection(", 1),
        (".joined_binary_semantic_view(", 1),
        (".materialize(owner.vm())", 2),
    ] {
        assert_eq!(
            owned_term_visit.matches(projection).count(),
            expected,
            "the consuming OwnedTerm visitor owns the exact {projection} projection census"
        );
    }

    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let crate_root = entry.expect("crate entry").path();
        let source_root = crate_root.join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    for source_path in sources {
        let source = fs::read_to_string(&source_path).expect("Rust source");
        let production = source
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production prefix");
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path
                != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
            && source_path != manifest.join("src/execution_word/owned_term_visit.rs")
        {
            for caller in [
                ".has_joined_external_identity(",
                ".clone_external_identity_for_b5(",
                "B5ExternalIdentityHandoff",
            ] {
                assert!(
                    !production.contains(caller),
                    "ordinary External B5 capability {caller} escaped into {}",
                    source_path.display()
                );
            }
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path != manifest.join("src/execution_word/persistent_map_store.rs")
        {
            for caller in [".with_parts(", ".with_local_node_creation("] {
                assert!(
                    !production.contains(caller),
                    "complete borrowed External semantic view {caller} escaped into {}",
                    source_path.display()
                );
            }
        }
        for (symbol, owner) in [
            (
                "FragmentFunProjection",
                manifest.join("src/execution_word/structural_fragment.rs"),
            ),
            (
                "PreparedFragmentFun",
                manifest.join("src/execution_word/region_set/storage/fragment_copy.rs"),
            ),
            (
                "ResidentFunDescriptor",
                manifest.join("src/execution_word/region_set/storage.rs"),
            ),
        ] {
            if source_path != owner {
                assert!(
                    !source.contains(symbol),
                    "private dormant Fun carrier {symbol} escaped into {}",
                    source_path.display()
                );
            }
        }
        if source_path != manifest.join("src/execution_word/region_set/storage.rs") {
            for symbol in [
                ".prepare_fragment_heap_copy_transit(",
                ".install_fragment_copy(",
                ".install_fragment_copy_with_fault(",
            ] {
                assert!(
                    !source.contains(symbol),
                    "inactive Fragment install consumer escaped into {}",
                    source_path.display()
                );
            }
        }
        if source_path != manifest.join("src/execution_word/structural_fragment.rs")
            && source_path
                != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
            && source_path != manifest.join("src/execution_word/persistent_map_store.rs")
            && source_path != manifest.join("src/execution_word/owned_term_visit.rs")
        {
            assert!(
                !source.contains(".identity_projection("),
                "identity projection consumer escaped into {}",
                source_path.display()
            );
            assert!(
                !source.contains(".fun_projection("),
                "Fun projection consumer escaped into {}",
                source_path.display()
            );
            assert!(
                !source.contains(".structural_map_projection("),
                "structural map projection consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/structural_fragment.rs")
            && source_path
                != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
            && source_path != manifest.join("src/execution_word/persistent_map_store.rs")
            && source_path != manifest.join("src/execution_word/owned_term_visit.rs")
        {
            assert!(
                !source.contains(".native_record_projection("),
                "NativeRecord projection consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path
                != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
        {
            assert!(
                !source.contains(".joined_binary_projection("),
                "joined binary projection consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path != manifest.join("src/execution_word/persistent_map.rs")
            && source_path != manifest.join("src/execution_word/persistent_map_store.rs")
            && source_path != manifest.join("src/execution_word/owned_term_visit.rs")
        {
            assert!(
                !source.contains(".joined_binary_semantic_view("),
                "restricted binary semantic view escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path != manifest.join("src/execution_word/persistent_map.rs")
            && source_path != manifest.join("src/execution_word/persistent_map_store.rs")
        {
            assert!(
                !source.contains(".joined_resource_identity("),
                "opaque Resource identity consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path
                != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
            && source_path != manifest.join("src/execution_word/owned_term_visit.rs")
        {
            assert!(
                !source.contains(".joined_magic_projection("),
                "joined MagicRef projection consumer escaped into {}",
                source_path.display()
            );
            let production = if source_path
                == manifest.join("src/execution_word/region_set/storage.rs")
                || source_path == manifest.join("src/execution_word/persistent_map_store.rs")
            {
                source
                    .split("#[cfg(test)]\nmod tests")
                    .next()
                    .expect("production prefix")
            } else {
                &source
            };
            for constructor in ["begin_magic_source(", "acquire_magic("] {
                assert!(
                    !production.contains(constructor),
                    "MagicRef manifest constructor escaped into {}: {constructor}",
                    source_path.display()
                );
            }
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path != manifest.join("src/execution_word/persistent_map.rs")
            && source_path != manifest.join("src/execution_word/persistent_map_store.rs")
        {
            assert!(
                !source.contains(".joined_local_magic_identity("),
                "restricted local Magic identity consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/structural_fragment.rs")
            && source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
        {
            assert!(
                !source.contains(".magic_projection("),
                "raw MagicRef projection consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
            && source_path
                != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
        {
            assert!(
                !source.contains(".joined_resource_projection("),
                "joined Resource projection consumer escaped into {}",
                source_path.display()
            );
        }
        if source_path != manifest.join("src/execution_word/fragment_lifecycle.rs") {
            let production = if source_path
                == manifest.join("src/execution_word/region_set/storage.rs")
                || source_path == manifest.join("src/execution_word/persistent_map_store.rs")
            {
                source
                    .split("#[cfg(test)]\nmod tests")
                    .next()
                    .expect("production prefix")
            } else {
                &source
            };
            for constructor in ["begin_resource_source(", "acquire_resource("] {
                assert!(
                    !production.contains(constructor),
                    "Resource manifest constructor escaped into {}: {constructor}",
                    source_path.display()
                );
            }
        }
        if source_path != manifest.join("src/execution_word/structural_fragment.rs")
            && source_path != manifest.join("src/execution_word/fragment_lifecycle.rs")
        {
            assert!(
                !source.contains(".resource_projection("),
                "raw Resource projection consumer escaped into {}",
                source_path.display()
            );
        }
        if !source_path.starts_with(manifest.join("src")) {
            continue;
        }
        if source_path == manifest.join("src/vm_identity.rs") {
            let production = source
                .split("#[cfg(test)]\nmod tests")
                .next()
                .expect("VM identity production prefix");
            assert_eq!(
                production.matches(".materialize(").count(),
                0,
                "the VM identity module has no production materialization consumer"
            );
        } else if source_path
            != manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
            && source_path != manifest.join("src/execution_word/owned_term_visit.rs")
        {
            assert!(
                !source.contains(".materialize("),
                "identity materialization escaped into {}",
                source_path.display()
            );
        }
    }
}
