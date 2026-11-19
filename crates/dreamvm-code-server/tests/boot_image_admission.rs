//! Exact-source boot-image admission and same-source raw fallback.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use dreamvm_bif_erlang::BifTable;
use dreamvm_boot_image::{
    ArchiveSha256, BootImage, BootImageHeader, DecodeLimits, EntryPath, ModuleInput,
    SchemaVersions, SourceIdentity, SourceLocator, SourceRole, VirtualRoot,
};
use dreamvm_code_server::{
    ApplicationBundle, BootImageAdmission, BootImageFallback, CodePath, CodePathBootImageExt,
    CodeServer, DeleteResult, EMBEDDED_OTP_ROOT, EmbeddedArchive, LoadResult, LoadedFilename,
    PrepareCallablePurge, RuntimeBundle, prepare_resolved_module,
};
use dreamvm_ir::{AtomAdmissionPlan, encode_relocatable_module, lower};
use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256, parse_beam};
use dreamvm_term::{BifRef, BifResolver};
use erly_symbols::Atom;
use sha2::{Digest, Sha256};

mod support;

const ENTRY: &str = "lib/test-1/ebin/factorial.beam";
const OTP_RELEASE: &str = "29.0.5";

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}

fn complete_old(server: &mut CodeServer, module: &Atom) {
    let PrepareCallablePurge::Prepared(token) = support::prepare_fixture_purge(server, module)
    else {
        panic!("the test module must have one old generation to purge");
    };
    support::complete_fixture_purge(server, token).expect("the exact prepared purge completes");
}
struct AddedNifCoverage(BifTable);

impl AddedNifCoverage {
    fn new() -> Self {
        Self(BifTable::new())
    }
}

impl BifResolver for AddedNifCoverage {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        if module.as_str() == "factorial" && function.as_str() == "fact" && arity == 1 {
            Some(BifRef::new(42))
        } else {
            self.0.resolve_bif(module, function, arity)
        }
    }

    fn resolve_static_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.0.resolve_static_bif(module, function, arity)
    }

    fn resolve_process_bif_index(&self, module: &Atom, function: &Atom, arity: u32) -> Option<u32> {
        self.0.resolve_process_bif_index(module, function, arity)
    }
}

fn first_body_instruction(module: &dreamvm_ir::DreamModule, function: &str) -> usize {
    let function_index = module
        .functions
        .iter()
        .position(|candidate| {
            module
                .atom(candidate.name)
                .is_some_and(|name| name.as_str() == function)
        })
        .expect("fixture function");
    let start = module
        .label_offsets
        .get(&module.functions[function_index].entry)
        .copied()
        .expect("function entry label");
    let end = module
        .functions
        .get(function_index + 1)
        .and_then(|next| module.label_offsets.get(&next.entry).copied())
        .unwrap_or(module.instructions.len());
    (start..end)
        .find(|index| {
            !matches!(
                module.instructions[*index],
                dreamvm_ir::Instruction::Label { .. }
                    | dreamvm_ir::Instruction::Line { .. }
                    | dreamvm_ir::Instruction::FuncInfo { .. }
            )
        })
        .expect("function body")
}

fn runtime_zip(raw: &[u8]) -> Vec<u8> {
    runtime_zip_with_marker(raw, None)
}

fn runtime_zip_with_marker(raw: &[u8], marker: Option<&[u8]>) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut bytes);
        let mut zip = zip::ZipWriter::new(cursor);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file(ENTRY, options).unwrap();
        zip.write_all(raw).unwrap();
        if let Some(marker) = marker {
            zip.start_file("build-marker", options).unwrap();
            zip.write_all(marker).unwrap();
        }
        zip.finish().unwrap();
    }
    bytes
}

fn corrupt_selected_payload(mut image: Vec<u8>) -> Vec<u8> {
    let payload = image
        .windows(b"DREAMIR\0".len())
        .position(|window| window == b"DREAMIR\0")
        .expect("relocatable payload magic");
    image[payload + b"DREAMIR\0".len()] ^= 0x40;
    let body_digest: [u8; 32] = Sha256::digest(&image[56..]).into();
    image[24..56].copy_from_slice(&body_digest);
    image
}

fn source(zip: &[u8]) -> SourceIdentity {
    SourceIdentity::new(
        SourceLocator::new(
            SourceRole::OtpRuntime,
            VirtualRoot::new(EMBEDDED_OTP_ROOT).unwrap(),
        ),
        ArchiveSha256::digest(zip),
    )
}

fn image_bytes(
    zip: &[u8],
    raw_digest: RawBeamSha256,
    payload: Vec<u8>,
    atom_plan: AtomAdmissionPlan,
) -> Vec<u8> {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial")).unwrap();
    let source = source(zip);
    let image = BootImage::build(
        BootImageHeader {
            schemas: SchemaVersions::CURRENT,
            otp_release: OTP_RELEASE.to_owned(),
        },
        vec![source.clone()],
        vec![ModuleInput {
            source,
            entry: EntryPath::new(ENTRY).unwrap(),
            raw_beam_sha256: raw_digest,
            loaded: repr.loaded_info(),
            type_chunk_version: repr.type_chunk_version,
            atom_plan,
            payload,
        }],
        DecodeLimits::default(),
    )
    .unwrap();
    image.canonical_bytes().to_vec()
}

fn valid_artifacts() -> (Vec<u8>, Vec<u8>, AtomAdmissionPlan) {
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial").to_vec();
    let zip = runtime_zip(&raw);
    let repr = parse_beam(&raw).unwrap();
    let bifs = BifTable::new();
    let module = lower(&repr, &bifs).unwrap();
    let plan = AtomAdmissionPlan::for_image(&module.atom_image);
    let payload = encode_relocatable_module(&module, &bifs).unwrap();
    let image = image_bytes(&zip, RawBeamSha256::digest(&raw), payload, plan.clone());
    (zip, image, plan)
}

fn attached_path(zip: Vec<u8>, image: Vec<u8>) -> CodePath {
    let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/test-1/ebin");
    let mut path = CodePath::from_dirs([ebin]);
    path.add_embedded_archive(EmbeddedArchive::from_zip_bytes(zip, EMBEDDED_OTP_ROOT));
    path.attach_boot_image(image, OTP_RELEASE).unwrap();
    path
}

#[test]
fn exact_embedded_source_uses_validated_relocatable_payload() {
    let (zip, image, _) = valid_artifacts();
    let path = attached_path(zip, image);
    let module = atom("factorial");
    let resolved = path.resolve_module(&module).unwrap().unwrap();
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();

    assert!(matches!(prepared.admission, BootImageAdmission::Accepted));
    assert_eq!(prepared.info.name, module);
    assert_eq!(
        resolved.bytes,
        dreamvm_test_fixtures::fixture_bytes("factorial")
    );
}

#[test]
fn runtime_bundle_carries_and_activates_the_valid_image() {
    let (zip, image, _) = valid_artifacts();
    let bundle = RuntimeBundle::otp(zip, ApplicationBundle::empty())
        .unwrap()
        .with_otp_boot_image(image, OTP_RELEASE)
        .unwrap();
    let mut path = CodePath::new();
    bundle.install(&mut path);

    let module = atom("factorial");
    let resolved = path.resolve_module(&module).unwrap().unwrap();
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
    assert!(matches!(prepared.admission, BootImageAdmission::Accepted));
}

#[test]
fn runtime_bundle_without_image_preserves_the_same_raw_module() {
    let (zip, image, _) = valid_artifacts();
    let bundle = RuntimeBundle::otp(zip, ApplicationBundle::empty())
        .unwrap()
        .with_otp_boot_image(image, OTP_RELEASE)
        .unwrap();
    let without_image = bundle.clone().without_otp_boot_image();
    let module = atom("factorial");
    let bifs = BifTable::new();

    let mut enabled_path = CodePath::new();
    bundle.install(&mut enabled_path);
    let enabled_resolved = enabled_path.resolve_module(&module).unwrap().unwrap();
    let enabled = prepare_resolved_module(&module, &enabled_resolved, &bifs).unwrap();

    let mut disabled_path = CodePath::new();
    without_image.install(&mut disabled_path);
    let disabled_resolved = disabled_path.resolve_module(&module).unwrap().unwrap();
    let disabled = prepare_resolved_module(&module, &disabled_resolved, &bifs).unwrap();

    assert!(matches!(enabled.admission, BootImageAdmission::Accepted));
    assert!(matches!(
        disabled.admission,
        BootImageAdmission::NotConsidered
    ));
    assert_eq!(enabled_resolved.bytes, disabled_resolved.bytes);
    assert_eq!(enabled.info, disabled.info);
    let enabled_functions: Vec<_> = enabled
        .module
        .functions
        .iter()
        .map(|function| {
            (
                enabled
                    .module
                    .atom(function.name)
                    .expect("function name belongs to the enabled image")
                    .clone(),
                function.arity,
                function.entry,
            )
        })
        .collect();
    let disabled_functions: Vec<_> = disabled
        .module
        .functions
        .iter()
        .map(|function| {
            (
                disabled
                    .module
                    .atom(function.name)
                    .expect("function name belongs to the disabled image")
                    .clone(),
                function.arity,
                function.entry,
            )
        })
        .collect();
    assert_eq!(enabled_functions, disabled_functions);
    assert_eq!(
        enabled.module.instructions.len(),
        disabled.module.instructions.len()
    );
}

#[test]
fn corrupt_runtime_bundle_image_is_a_typed_same_source_fallback() {
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial");
    let bundle = RuntimeBundle::otp(runtime_zip(raw), ApplicationBundle::empty())
        .unwrap()
        .with_otp_boot_image(b"not an image".as_slice(), OTP_RELEASE)
        .unwrap();
    let mut path = CodePath::new();
    bundle.install(&mut path);

    let module = atom("factorial");
    let resolved = path.resolve_module(&module).unwrap().unwrap();
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
    assert_eq!(resolved.bytes, raw);
    assert!(matches!(
        prepared.admission,
        BootImageAdmission::RawFallback(BootImageFallback::Format(_))
    ));
}

#[test]
fn accepted_image_rebinds_plain_nif_start_from_the_current_vm_table() {
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial").to_vec();
    let zip = runtime_zip(&raw);
    let repr = parse_beam(&raw).unwrap();
    let source_bifs = BifTable::new();
    let mut source_module = lower(&repr, &source_bifs).unwrap();
    let body = first_body_instruction(&source_module, "fact");
    source_module.instructions[body] = dreamvm_ir::Instruction::NifStart;
    let plan = AtomAdmissionPlan::for_image(&source_module.atom_image);
    let payload = encode_relocatable_module(&source_module, &source_bifs).unwrap();
    let image = image_bytes(&zip, RawBeamSha256::digest(&raw), payload, plan);
    let path = attached_path(zip, image);
    let name = atom("factorial");
    let resolved = path.resolve_module(&name).unwrap().unwrap();

    let covered = prepare_resolved_module(&name, &resolved, &AddedNifCoverage::new()).unwrap();
    assert!(matches!(covered.admission, BootImageAdmission::Accepted));
    assert!(matches!(
        covered.module.instructions[body],
        dreamvm_ir::Instruction::NifStartBifIntercept { bif, arity: 1 }
            if bif == BifRef::new(42)
    ));

    let uncovered = prepare_resolved_module(&name, &resolved, &BifTable::new()).unwrap();
    assert!(matches!(uncovered.admission, BootImageAdmission::Accepted));
    assert!(matches!(
        uncovered.module.instructions[body],
        dreamvm_ir::Instruction::NifStart
    ));
}

#[test]
fn stale_and_invalid_payloads_fall_back_to_the_same_raw_bytes() {
    let (zip, valid_image, plan) = valid_artifacts();
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial");
    let cases = [
        image_bytes(
            &zip,
            RawBeamSha256::new([0x55; 32]),
            vec![1, 2, 3],
            plan.clone(),
        ),
        image_bytes(
            &zip,
            RawBeamSha256::digest(raw),
            b"not relocatable IR".to_vec(),
            plan,
        ),
    ];
    for image in cases {
        let path = attached_path(zip.clone(), image);
        let module = atom("factorial");
        let resolved = path.resolve_module(&module).unwrap().unwrap();
        let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
        assert!(matches!(
            prepared.admission,
            BootImageAdmission::RawFallback(
                BootImageFallback::Rejected(_) | BootImageFallback::Relocatable(_)
            )
        ));
        assert_eq!(prepared.info.name, module);
    }

    // Keep the compiler from treating the accepted baseline as accidental.
    assert!(!valid_image.is_empty());
}

#[test]
fn directory_atom_plan_disagreement_falls_back_before_live_admission() {
    let (zip, _, _) = valid_artifacts();
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr = parse_beam(raw).unwrap();
    let bifs = BifTable::new();
    let module = lower(&repr, &bifs).unwrap();
    let payload = encode_relocatable_module(&module, &bifs).unwrap();
    let image = image_bytes(
        &zip,
        RawBeamSha256::digest(raw),
        payload,
        AtomAdmissionPlan::default(),
    );
    let path = attached_path(zip, image);
    let name = atom("factorial");
    let resolved = path.resolve_module(&name).unwrap().unwrap();
    let prepared = prepare_resolved_module(&name, &resolved, &bifs).unwrap();
    assert!(matches!(
        prepared.admission,
        BootImageAdmission::RawFallback(BootImageFallback::AtomPlanMismatch)
    ));
}

#[test]
fn archive_identity_otp_release_and_payload_checksum_are_independent_fallbacks() {
    let (zip, image, _) = valid_artifacts();
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = atom("factorial");

    // Same raw entry, but not the exact compressed archive used at build time.
    let different_archive = runtime_zip_with_marker(raw, Some(b"different archive identity"));
    let source_stale = attached_path(different_archive, image.clone());
    let resolved = source_stale.resolve_module(&module).unwrap().unwrap();
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
    assert!(matches!(
        prepared.admission,
        BootImageAdmission::RawFallback(BootImageFallback::Rejected(_))
    ));

    // Exact bytes, but a runtime requirement that differs from the header.
    let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/test-1/ebin");
    let mut otp_stale = CodePath::from_dirs([ebin]);
    otp_stale.add_embedded_archive(EmbeddedArchive::from_zip_bytes(
        zip.clone(),
        EMBEDDED_OTP_ROOT,
    ));
    otp_stale.attach_boot_image(image.clone(), "30.0").unwrap();
    let resolved = otp_stale.resolve_module(&module).unwrap().unwrap();
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
    assert!(matches!(
        prepared.admission,
        BootImageAdmission::RawFallback(BootImageFallback::Rejected(_))
    ));

    // Whole envelope remains structurally valid, but the selected payload's
    // directory checksum catches its local corruption before IR validation.
    let checksum_bad = attached_path(zip, corrupt_selected_payload(image));
    let resolved = checksum_bad.resolve_module(&module).unwrap().unwrap();
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
    assert!(matches!(
        prepared.admission,
        BootImageAdmission::RawFallback(BootImageFallback::Format(_))
    ));
}

#[test]
fn filesystem_shadow_winner_never_consults_embedded_image() {
    let (zip, image, _) = valid_artifacts();
    let temp = tempfile::tempdir().unwrap();
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial");
    std::fs::write(temp.path().join("factorial.beam"), raw).unwrap();

    let embedded = Path::new(EMBEDDED_OTP_ROOT).join("lib/test-1/ebin");
    let mut path = CodePath::from_dirs([temp.path().to_path_buf(), embedded]);
    path.add_embedded_archive(EmbeddedArchive::from_zip_bytes(zip, EMBEDDED_OTP_ROOT));
    path.attach_boot_image(image, OTP_RELEASE).unwrap();
    let module = atom("factorial");
    let resolved = path.resolve_module(&module).unwrap().unwrap();
    assert!(resolved.filename.starts_with(temp.path()));
    let prepared = prepare_resolved_module(&module, &resolved, &BifTable::new()).unwrap();
    assert!(matches!(
        prepared.admission,
        BootImageAdmission::NotConsidered
    ));
}

#[test]
fn malformed_attachment_is_typed_and_does_not_disable_raw_resolution() {
    let raw = dreamvm_test_fixtures::fixture_bytes("factorial");
    let zip = runtime_zip(raw);
    let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/test-1/ebin");
    let mut path = CodePath::from_dirs([ebin]);
    path.add_embedded_archive(EmbeddedArchive::from_zip_bytes(zip, EMBEDDED_OTP_ROOT));
    assert!(
        path.attach_boot_image(b"not an image".to_vec(), OTP_RELEASE)
            .is_err()
    );
    assert!(path.resolve_module(&atom("factorial")).unwrap().is_some());
}

#[test]
fn accepted_image_preserves_raw_beam_provenance() {
    let (zip, image, _) = valid_artifacts();
    let path = attached_path(zip, image);
    let name = atom("factorial");
    let resolved = path.resolve_module(&name).unwrap().unwrap();
    let prepared = prepare_resolved_module(&name, &resolved, &BifTable::new()).unwrap();
    assert_eq!(
        prepared.module.metadata.source_identity,
        BeamSourceIdentity::RawBeam(RawBeamSha256::digest(&resolved.bytes))
    );
}

#[test]
fn accepted_image_keeps_loaded_filename_and_reflection_bytes_on_raw_source() {
    let (zip, image, _) = valid_artifacts();
    let path = attached_path(zip, image);
    let name = atom("factorial");
    let expected = path.resolve_module(&name).unwrap().unwrap();
    let expected_filename = expected.filename.clone();
    let expected_raw = expected.bytes.clone();
    let bifs = BifTable::new();
    let mut server = support::code_server();
    let prepared = prepare_resolved_module(&name, &expected, &bifs).unwrap();
    let token = server
        .stage_module(
            Arc::new(prepared.module),
            prepared.info,
            Some(LoadedFilename::Path(expected_filename.clone())),
        )
        .unwrap();
    assert_eq!(
        support::commit_fixture_module(&mut server, token).unwrap(),
        LoadResult::Loaded
    );
    let Some(LoadedFilename::Path(actual_filename)) = server.source_path(&name) else {
        panic!("the accepted image preserves its raw filesystem source");
    };
    assert_eq!(actual_filename, &expected_filename);

    // `code:get_object_code/1` first tries the recorded path and then uses
    // this ordinary resolver for embedded virtual files. Image acceptance
    // never substitutes relocatable bytes at that reflection boundary.
    let reflected = path.resolve_module(&name).unwrap().unwrap();
    assert_eq!(reflected.bytes, expected_raw);
    assert!(reflected.bytes.starts_with(b"FOR1"));
}

#[test]
fn accepted_image_uses_the_normal_reload_delete_and_purge_generations() {
    let (zip, image, _) = valid_artifacts();
    let path = attached_path(zip, image);
    let name = atom("factorial");
    let bifs = BifTable::new();
    let mut server = support::code_server();
    let first = path.resolve_module(&name).unwrap().unwrap();
    let prepared = prepare_resolved_module(&name, &first, &bifs).unwrap();
    let token = server
        .stage_module(
            Arc::new(prepared.module),
            prepared.info,
            Some(LoadedFilename::Path(first.filename)),
        )
        .unwrap();
    assert_eq!(
        support::commit_fixture_module(&mut server, token).unwrap(),
        LoadResult::Loaded
    );
    let resolved = path.resolve_module(&name).unwrap().unwrap();
    let replacement = prepare_resolved_module(&name, &resolved, &bifs).unwrap();
    assert!(matches!(
        replacement.admission,
        BootImageAdmission::Accepted
    ));
    assert_eq!(
        support::publish_module(&mut server, Arc::new(replacement.module), replacement.info),
        LoadResult::Upgraded
    );
    assert!(server.has_old_code(&name));
    complete_old(&mut server, &name);
    assert!(!server.has_old_code(&name));
    assert!(server.is_loaded(&name));

    assert_eq!(
        {
            let permission = match server
                .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
            {
                dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
                dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                    panic!("isolated delete fixture has no concurrent code permission")
                }
                dreamvm_code_server::CodePermissionAdmission::Closed => {
                    panic!("delete fixture code server remains open")
                }
            };
            server
                .delete_current(&permission, &name)
                .expect("the exact mutation permit admits fixture deletion")
        },
        DeleteResult::Deleted
    );
    assert!(server.has_old_code(&name));
    complete_old(&mut server, &name);
    assert!(!server.has_old_code(&name));
    assert!(!server.is_loaded(&name));
}
