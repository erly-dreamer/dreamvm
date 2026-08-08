//! Schema-v1 envelope, integrity, applicability, and pinned-module coverage.

use std::sync::Arc;

use dreamvm_boot_image::{
    ApplicabilityRejection, ArchiveSha256, BootImage, BootImageHeader, DecodeLimits, EntryPath,
    FormatError, ImageApplicability, ImageRequirements, ModuleApplicability, ModuleExpectation,
    ModuleInput, ModuleLocator, ModuleRejection, SchemaDimension, SchemaVersions, SourceIdentity,
    SourceLocator, SourceModuleExpectation, SourceRole, VirtualRoot,
};
use dreamvm_ir::AtomAdmissionPlan;
use dreamvm_loader::{BeamSourceIdentity, LoadedModuleInfo, RawBeamSha256, parse_beam};
use erly_symbols::{Atom, Mfa};
use sha2::{Digest, Sha256};

const HEADER_BYTES: usize = 56;

fn atom(value: &str) -> Atom {
    Atom::from_utf8(value.as_bytes()).unwrap()
}

fn source(role: SourceRole, root: &str, byte: u8) -> SourceIdentity {
    SourceIdentity::new(
        SourceLocator::new(role, VirtualRoot::new(root).unwrap()),
        ArchiveSha256::new([byte; 32]),
    )
}

fn module(source: &SourceIdentity, entry: &str, name: &str, payload: &[u8]) -> ModuleInput {
    ModuleInput {
        source: source.clone(),
        entry: EntryPath::new(entry).unwrap(),
        raw_beam_sha256: RawBeamSha256::new([name.as_bytes()[0]; 32]),
        loaded: LoadedModuleInfo {
            name: atom(name),
            md5: [name.as_bytes()[0]; 16],
            on_load: Some(Mfa::new(atom(name), atom("init"), 0)),
        },
        type_chunk_version: Some(2),
        atom_plan: AtomAdmissionPlan::new(vec![atom(name), atom("init")]).unwrap(),
        payload: payload.to_vec(),
    }
}

fn header() -> BootImageHeader {
    BootImageHeader {
        schemas: SchemaVersions::CURRENT,
        otp_release: "29.0.5".to_owned(),
    }
}

fn sample(reverse: bool) -> BootImage {
    let otp = source(SourceRole::OtpRuntime, "/otp", 0x11);
    let elixir = source(SourceRole::ElixirRuntime, "/eli", 0x22);
    let mut sources = vec![otp.clone(), elixir.clone()];
    let mut modules = vec![
        module(&otp, "lib/a/ebin/a.beam", "a", b"opaque-a"),
        module(&otp, "lib/b/ebin/b.beam", "b", b"opaque-bb"),
        module(
            &elixir,
            "lib/elixir/ebin/Elixir.Kernel.beam",
            "Elixir.Kernel",
            b"opaque-elixir",
        ),
    ];
    if reverse {
        sources.reverse();
        modules.reverse();
    }
    BootImage::build(header(), sources, modules, DecodeLimits::default()).unwrap()
}

fn sections(bytes: &[u8]) -> [std::ops::Range<usize>; 4] {
    let mut offset = HEADER_BYTES;
    std::array::from_fn(|_| {
        let length = u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap()) as usize;
        offset += 8;
        let range = offset..offset + length;
        offset += length;
        range
    })
}

fn rehash_body(bytes: &mut [u8]) {
    let digest: [u8; 32] = Sha256::digest(&bytes[HEADER_BYTES..]).into();
    bytes[24..56].copy_from_slice(&digest);
}

fn read_u64(bytes: &[u8], offset: &mut usize) -> u64 {
    let value = u64::from_le_bytes(bytes[*offset..*offset + 8].try_into().unwrap());
    *offset += 8;
    value
}

fn skip_string(bytes: &[u8], offset: &mut usize) -> std::ops::Range<usize> {
    let length = read_u64(bytes, offset) as usize;
    let range = *offset..*offset + length;
    *offset += length;
    range
}

#[derive(Debug)]
struct ModuleWire {
    source_ordinal: usize,
    entry: std::ops::Range<usize>,
    module_name_len: usize,
    module_name: std::ops::Range<usize>,
    on_load_tag: usize,
    on_load_arity: Option<usize>,
    type_tag: usize,
    payload_offset: usize,
    payload_len: usize,
}

fn module_wires(bytes: &[u8]) -> Vec<ModuleWire> {
    let directory = sections(bytes)[2].clone();
    let mut offset = directory.start;
    let count = read_u64(bytes, &mut offset) as usize;
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let source_ordinal = offset;
        offset += 8;
        let entry = skip_string(bytes, &mut offset);
        offset += 32;
        let module_name_len = offset;
        let module_name = skip_string(bytes, &mut offset);
        offset += 16;
        let on_load_tag_offset = offset;
        let on_load_tag = bytes[offset];
        offset += 1;
        let on_load_arity = if on_load_tag == 1 {
            skip_string(bytes, &mut offset);
            skip_string(bytes, &mut offset);
            let arity = offset;
            offset += 4;
            Some(arity)
        } else {
            None
        };
        let type_tag = offset;
        let present = bytes[offset];
        offset += 1;
        if present == 1 {
            offset += 4;
        }
        let atoms = read_u64(bytes, &mut offset) as usize;
        for _ in 0..atoms {
            skip_string(bytes, &mut offset);
        }
        let payload_offset = offset;
        offset += 8;
        let payload_len = offset;
        offset += 8 + 32;
        records.push(ModuleWire {
            source_ordinal,
            entry,
            module_name_len,
            module_name,
            on_load_tag: on_load_tag_offset,
            on_load_arity,
            type_tag,
            payload_offset,
            payload_len,
        });
    }
    records
}

fn insert_into_section(bytes: &mut Vec<u8>, section: usize, at: usize, inserted: &[u8]) {
    let ranges = sections(bytes);
    let range = ranges[section].clone();
    assert!(range.contains(&at) || at == range.end);
    let length_offset = range.start - 8;
    let new_length = range.len() + inserted.len();
    bytes.splice(at..at, inserted.iter().copied());
    bytes[length_offset..length_offset + 8].copy_from_slice(&(new_length as u64).to_le_bytes());
    let body_len = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    bytes[16..24].copy_from_slice(&(body_len + inserted.len() as u64).to_le_bytes());
    rehash_body(bytes);
}

fn source_wires(bytes: &[u8]) -> Vec<(usize, std::ops::Range<usize>)> {
    let sources = sections(bytes)[1].clone();
    let mut offset = sources.start;
    let count = read_u64(bytes, &mut offset) as usize;
    let mut records = Vec::with_capacity(count);
    for _ in 0..count {
        let tag = offset;
        offset += 4;
        let root = skip_string(bytes, &mut offset);
        offset += 32;
        records.push((tag, root));
    }
    records
}

fn requirements() -> ImageRequirements {
    ImageRequirements {
        schemas: SchemaVersions::CURRENT,
        otp_release: "29.0.5".to_owned(),
    }
}

#[test]
fn canonical_permutations_match_golden_and_lookup_is_bounded() {
    let forward = sample(false);
    let reverse = sample(true);
    assert_eq!(forward.canonical_bytes(), reverse.canonical_bytes());
    assert_eq!(
        forward.sources()[0].locator().role(),
        SourceRole::OtpRuntime
    );
    assert_eq!(forward.modules().len(), 3);

    let digest: [u8; 32] = Sha256::digest(forward.canonical_bytes()).into();
    assert_eq!(forward.canonical_bytes().len(), 915);
    // This golden follows SchemaVersions::CURRENT; update it only after a
    // deliberate schema change and an independent canonical-byte reproduction.
    // Last moved by relocatable IR schema 5 -> 6 (the breakpoint-line table):
    // reproduced by dumping the canonical bytes at each version, which differ in
    // exactly one semantic byte -- the `ir_wire` field at offset 64, 5 -> 6 --
    // plus the body checksum it feeds. Length is unchanged at 915.
    assert_eq!(
        digest,
        [
            128, 200, 208, 149, 208, 142, 89, 207, 145, 219, 58, 32, 10, 179, 3, 201, 77, 191, 178,
            45, 177, 4, 187, 65, 9, 130, 44, 8, 230, 184, 83, 93,
        ],
        "schema-v2 canonical bytes changed"
    );

    let otp = source(SourceRole::OtpRuntime, "/otp", 0x11);
    let a = ModuleLocator::new(
        otp.locator().clone(),
        EntryPath::new("lib/a/ebin/a.beam").unwrap(),
    );
    assert_eq!(forward.lookup(&a).unwrap().unwrap().payload(), b"opaque-a");

    // Corrupt only b's per-payload digest relationship while preserving the
    // whole-body checksum. Looking up a does not inspect b; selecting b does.
    let mut bytes = forward.canonical_bytes().to_vec();
    let payloads = sections(&bytes)[3].clone();
    bytes[payloads.start + b"opaque-a".len()] ^= 0x80;
    rehash_body(&mut bytes);
    let corrupted = BootImage::decode(bytes, DecodeLimits::default()).unwrap();
    assert_eq!(
        corrupted.lookup(&a).unwrap().unwrap().payload(),
        b"opaque-a"
    );
    let b = ModuleLocator::new(
        otp.locator().clone(),
        EntryPath::new("lib/b/ebin/b.beam").unwrap(),
    );
    assert!(matches!(
        corrupted.lookup(&b),
        Err(FormatError::PayloadChecksum(locator)) if locator == b
    ));
}

#[test]
fn applicability_is_distinct_from_format_failure() {
    let image = sample(false);
    assert_eq!(
        image.applicability(&requirements()),
        ImageApplicability::Applicable
    );

    let mut wrong_schema = requirements();
    wrong_schema.schemas.type_facts += 1;
    assert_eq!(
        image.applicability(&wrong_schema),
        ImageApplicability::Rejected(ApplicabilityRejection::SchemaMismatch {
            dimension: SchemaDimension::TypeFacts,
            image: SchemaVersions::CURRENT.type_facts,
            runtime: wrong_schema.schemas.type_facts,
        })
    );
    let mut wrong_binding_schema = requirements();
    wrong_binding_schema.schemas.bif_binding += 1;
    assert_eq!(
        image.applicability(&wrong_binding_schema),
        ImageApplicability::Rejected(ApplicabilityRejection::SchemaMismatch {
            dimension: SchemaDimension::BifBinding,
            image: SchemaVersions::CURRENT.bif_binding,
            runtime: wrong_binding_schema.schemas.bif_binding,
        })
    );
    let mut wrong_otp = requirements();
    wrong_otp.otp_release = "30.0".to_owned();
    assert!(matches!(
        image.applicability(&wrong_otp),
        ImageApplicability::Rejected(ApplicabilityRejection::OtpReleaseMismatch { .. })
    ));

    let otp = source(SourceRole::OtpRuntime, "/otp", 0x11);
    let input = module(&otp, "lib/a/ebin/a.beam", "a", b"unused");
    let mut expected = ModuleExpectation {
        source: input.source,
        entry: input.entry,
        raw_beam_sha256: input.raw_beam_sha256,
        loaded: input.loaded,
        type_chunk_version: input.type_chunk_version,
    };
    assert!(matches!(
        image.select_module(&requirements(), &expected).unwrap(),
        ModuleApplicability::Applicable(selected) if selected.payload() == b"opaque-a"
    ));

    let source_expected = SourceModuleExpectation {
        source: expected.source.clone(),
        entry: expected.entry.clone(),
        raw_beam_sha256: expected.raw_beam_sha256,
    };
    assert!(matches!(
        image
            .select_source_module(&requirements(), &source_expected)
            .unwrap(),
        ModuleApplicability::Applicable(selected) if selected.payload() == b"opaque-a"
    ));

    expected.source = source(SourceRole::OtpRuntime, "/otp", 0x99);
    assert!(matches!(
        image.select_module(&requirements(), &expected).unwrap(),
        ModuleApplicability::Rejected(ModuleRejection::SourceDigestMismatch(_))
    ));
    expected.source = otp;
    expected.raw_beam_sha256 = RawBeamSha256::new([0xff; 32]);
    assert!(matches!(
        image.select_module(&requirements(), &expected).unwrap(),
        ModuleApplicability::Rejected(ModuleRejection::RawBeamMismatch(_))
    ));
    expected.raw_beam_sha256 = RawBeamSha256::new([b'a'; 32]);
    expected.loaded.md5[0] ^= 1;
    assert!(matches!(
        image.select_module(&requirements(), &expected).unwrap(),
        ModuleApplicability::Rejected(ModuleRejection::LoadedModuleInfoMismatch(_))
    ));
    expected.loaded.md5[0] ^= 1;
    expected.type_chunk_version = None;
    assert!(matches!(
        image.select_module(&requirements(), &expected).unwrap(),
        ModuleApplicability::Rejected(ModuleRejection::TypeChunkVersionMismatch(_))
    ));
    expected.entry = EntryPath::new("lib/missing/ebin/a.beam").unwrap();
    assert!(matches!(
        image.select_module(&requirements(), &expected).unwrap(),
        ModuleApplicability::Rejected(ModuleRejection::ModuleMissing(_))
    ));
}

#[test]
fn every_prefix_is_a_typed_truncation_or_other_format_error() {
    let bytes = sample(false).canonical_bytes().to_vec();
    for end in 0..bytes.len() {
        assert!(
            BootImage::decode(bytes[..end].to_vec(), DecodeLimits::default()).is_err(),
            "prefix {end} unexpectedly decoded"
        );
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(matches!(
        BootImage::decode(trailing, DecodeLimits::default()),
        Err(FormatError::TrailingBytes(1))
    ));
}

#[test]
fn checksums_schema_tags_and_boolean_tags_are_rejected() {
    let image = sample(false);

    let mut flags = image.canonical_bytes().to_vec();
    flags[12..16].copy_from_slice(&1_u32.to_le_bytes());
    assert!(matches!(
        BootImage::decode(flags, DecodeLimits::default()),
        Err(FormatError::HeaderFlags(1))
    ));

    let mut bytes = image.canonical_bytes().to_vec();
    let payloads = sections(&bytes)[3].clone();
    bytes[payloads.start] ^= 1;
    assert!(matches!(
        BootImage::decode(bytes, DecodeLimits::default()),
        Err(FormatError::BodyChecksum)
    ));

    let mut version = image.canonical_bytes().to_vec();
    version[8..12].copy_from_slice(&99_u32.to_le_bytes());
    assert!(matches!(
        BootImage::decode(version, DecodeLimits::default()),
        Err(FormatError::UnsupportedEnvelopeSchema(99))
    ));

    let mut role = image.canonical_bytes().to_vec();
    let source_section = sections(&role)[1].clone();
    role[source_section.start + 8..source_section.start + 12]
        .copy_from_slice(&99_u32.to_le_bytes());
    rehash_body(&mut role);
    assert!(matches!(
        BootImage::decode(role, DecodeLimits::default()),
        Err(FormatError::UnknownTag {
            kind: "source role",
            tag: 99
        })
    ));

    let mut option = image.canonical_bytes().to_vec();
    let wire = module_wires(&option);
    option[wire[0].type_tag] = 2;
    rehash_body(&mut option);
    assert!(matches!(
        BootImage::decode(option, DecodeLimits::default()),
        Err(FormatError::UnknownTag {
            kind: "optional u32",
            tag: 2
        })
    ));

    let mut on_load = image.canonical_bytes().to_vec();
    let wire = module_wires(&on_load);
    on_load[wire[0].on_load_tag] = 2;
    rehash_body(&mut on_load);
    assert!(matches!(
        BootImage::decode(on_load, DecodeLimits::default()),
        Err(FormatError::UnknownTag {
            kind: "optional on_load MFA",
            tag: 2
        })
    ));
}

#[test]
fn unsafe_duplicate_noncanonical_and_contradictory_metadata_are_rejected() {
    for invalid in [
        "",
        "/absolute.beam",
        "trailing/",
        "a\\b.beam",
        "a//b.beam",
        "a/./b.beam",
        "a/../b.beam",
    ] {
        assert!(EntryPath::new(invalid).is_err(), "accepted {invalid:?}");
    }

    let mut empty_header = header();
    empty_header.otp_release.clear();
    assert!(matches!(
        BootImage::build(empty_header, vec![], vec![], DecodeLimits::default()),
        Err(FormatError::EmptyOtpRelease)
    ));
    for invalid in [
        "",
        "/",
        "relative",
        "/trailing/",
        "/a//b",
        "/a/./b",
        "/a/../b",
    ] {
        assert!(VirtualRoot::new(invalid).is_err(), "accepted {invalid:?}");
    }

    let otp = source(SourceRole::OtpRuntime, "/otp", 1);
    let duplicate_source = BootImage::build(
        header(),
        vec![otp.clone(), otp.clone()],
        vec![],
        DecodeLimits::default(),
    );
    assert!(matches!(
        duplicate_source,
        Err(FormatError::DuplicateSource(_))
    ));

    let one = module(&otp, "lib/a/ebin/a.beam", "a", b"a");
    let duplicate_module = BootImage::build(
        header(),
        vec![otp.clone()],
        vec![one.clone(), one],
        DecodeLimits::default(),
    );
    assert!(matches!(
        duplicate_module,
        Err(FormatError::DuplicateModule(_))
    ));

    let mut wrong_source = module(&otp, "lib/a/ebin/a.beam", "a", b"a");
    wrong_source.source = source(SourceRole::OtpRuntime, "/otp", 2);
    assert!(matches!(
        BootImage::build(
            header(),
            vec![otp.clone()],
            vec![wrong_source],
            DecodeLimits::default()
        ),
        Err(FormatError::ContradictorySource(_))
    ));

    let mut contradictory = module(&otp, "lib/a/ebin/a.beam", "a", b"a");
    contradictory.loaded.on_load = Some(Mfa::new(atom("other"), atom("init"), 0));
    assert!(matches!(
        BootImage::build(
            header(),
            vec![otp],
            vec![contradictory],
            DecodeLimits::default()
        ),
        Err(FormatError::ContradictoryModule(_))
    ));
}

#[test]
fn decoder_rejects_unsafe_paths_order_duplicates_overlap_and_contradiction() {
    let image = sample(false);

    let mut source_order = image.canonical_bytes().to_vec();
    let source_records = source_wires(&source_order);
    source_order[source_records[0].0..source_records[0].0 + 4]
        .copy_from_slice(&2_u32.to_le_bytes());
    source_order[source_records[1].0..source_records[1].0 + 4]
        .copy_from_slice(&1_u32.to_le_bytes());
    rehash_body(&mut source_order);
    assert!(matches!(
        BootImage::decode(source_order, DecodeLimits::default()),
        Err(FormatError::NonCanonicalSourceOrder)
    ));

    let mut duplicate_source = image.canonical_bytes().to_vec();
    let source_records = source_wires(&duplicate_source);
    duplicate_source[source_records[1].0..source_records[1].0 + 4]
        .copy_from_slice(&1_u32.to_le_bytes());
    let first_root = duplicate_source[source_records[0].1.clone()].to_vec();
    duplicate_source[source_records[1].1.clone()].copy_from_slice(&first_root);
    rehash_body(&mut duplicate_source);
    assert!(matches!(
        BootImage::decode(duplicate_source, DecodeLimits::default()),
        Err(FormatError::DuplicateSource(_))
    ));

    let mut invalid_utf8 = image.canonical_bytes().to_vec();
    let source_records = source_wires(&invalid_utf8);
    invalid_utf8[source_records[0].1.start] = 0xff;
    rehash_body(&mut invalid_utf8);
    assert!(matches!(
        BootImage::decode(invalid_utf8, DecodeLimits::default()),
        Err(FormatError::InvalidUtf8("virtual root"))
    ));

    let mut invalid_atom = image.canonical_bytes().to_vec();
    let wire = module_wires(&invalid_atom);
    let name_end = wire[0].module_name.end;
    invalid_atom[wire[0].module_name_len..wire[0].module_name_len + 8]
        .copy_from_slice(&256_u64.to_le_bytes());
    insert_into_section(&mut invalid_atom, 2, name_end, &[b'a'; 255]);
    assert!(matches!(
        BootImage::decode(invalid_atom, DecodeLimits::default()),
        Err(FormatError::InvalidAtom("module name"))
    ));

    let mut unsafe_path = image.canonical_bytes().to_vec();
    let wires = module_wires(&unsafe_path);
    let range = wires[0].entry.clone();
    assert_eq!(&unsafe_path[range.clone()], b"lib/a/ebin/a.beam");
    unsafe_path[range.clone()].copy_from_slice(b"lib/./ebin/a.beam");
    rehash_body(&mut unsafe_path);
    assert!(matches!(
        BootImage::decode(unsafe_path, DecodeLimits::default()),
        Err(FormatError::Locator(_))
    ));

    let mut reversed = image.canonical_bytes().to_vec();
    let wires = module_wires(&reversed);
    reversed[wires[0].entry.clone()].copy_from_slice(b"lib/b/ebin/b.beam");
    reversed[wires[1].entry.clone()].copy_from_slice(b"lib/a/ebin/a.beam");
    rehash_body(&mut reversed);
    assert!(matches!(
        BootImage::decode(reversed, DecodeLimits::default()),
        Err(FormatError::NonCanonicalModuleOrder)
    ));

    let mut duplicate = image.canonical_bytes().to_vec();
    let wires = module_wires(&duplicate);
    duplicate[wires[1].entry.clone()].copy_from_slice(b"lib/a/ebin/a.beam");
    rehash_body(&mut duplicate);
    assert!(matches!(
        BootImage::decode(duplicate, DecodeLimits::default()),
        Err(FormatError::DuplicateModule(_))
    ));

    let mut overlap = image.canonical_bytes().to_vec();
    let wires = module_wires(&overlap);
    overlap[wires[1].payload_offset..wires[1].payload_offset + 8]
        .copy_from_slice(&0_u64.to_le_bytes());
    rehash_body(&mut overlap);
    assert!(matches!(
        BootImage::decode(overlap, DecodeLimits::default()),
        Err(FormatError::PayloadOverlap)
    ));

    let mut gap = image.canonical_bytes().to_vec();
    let wires = module_wires(&gap);
    let first_len = b"opaque-a".len() as u64;
    gap[wires[1].payload_offset..wires[1].payload_offset + 8]
        .copy_from_slice(&(first_len + 1).to_le_bytes());
    rehash_body(&mut gap);
    assert!(matches!(
        BootImage::decode(gap, DecodeLimits::default()),
        Err(FormatError::NonCanonicalPayloadLayout)
    ));

    let mut trailing_payload = image.canonical_bytes().to_vec();
    let payload_end = sections(&trailing_payload)[3].end;
    insert_into_section(&mut trailing_payload, 3, payload_end, &[0]);
    assert!(matches!(
        BootImage::decode(trailing_payload, DecodeLimits::default()),
        Err(FormatError::NonCanonicalPayloadLayout)
    ));

    let mut bounds = image.canonical_bytes().to_vec();
    let wires = module_wires(&bounds);
    bounds[wires[0].payload_len..wires[0].payload_len + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    rehash_body(&mut bounds);
    assert!(matches!(
        BootImage::decode(bounds, DecodeLimits::default()),
        Err(FormatError::Limit {
            what: "module payload bytes",
            ..
        }) | Err(FormatError::PayloadBounds)
    ));

    let mut contradiction = image.canonical_bytes().to_vec();
    let wires = module_wires(&contradiction);
    let arity = wires[0].on_load_arity.unwrap();
    contradiction[arity..arity + 4].copy_from_slice(&1_u32.to_le_bytes());
    rehash_body(&mut contradiction);
    assert!(matches!(
        BootImage::decode(contradiction, DecodeLimits::default()),
        Err(FormatError::ContradictoryModule(_))
    ));

    // Source ordinals participate in module identity and canonical order.
    let mut wrong_ordinal = image.canonical_bytes().to_vec();
    let wires = module_wires(&wrong_ordinal);
    wrong_ordinal[wires[0].source_ordinal..wires[0].source_ordinal + 8]
        .copy_from_slice(&99_u64.to_le_bytes());
    rehash_body(&mut wrong_ordinal);
    assert!(matches!(
        BootImage::decode(wrong_ordinal, DecodeLimits::default()),
        Err(FormatError::SourceOrdinal(99))
    ));

    let mut source_trailing = image.canonical_bytes().to_vec();
    let source_end = sections(&source_trailing)[1].end;
    insert_into_section(&mut source_trailing, 1, source_end, &[0]);
    assert!(matches!(
        BootImage::decode(source_trailing, DecodeLimits::default()),
        Err(FormatError::SectionTrailing("source section"))
    ));

    let mut directory_trailing = image.canonical_bytes().to_vec();
    let directory_end = sections(&directory_trailing)[2].end;
    insert_into_section(&mut directory_trailing, 2, directory_end, &[0]);
    assert!(matches!(
        BootImage::decode(directory_trailing, DecodeLimits::default()),
        Err(FormatError::SectionTrailing("module directory"))
    ));
}

#[test]
fn every_hard_limit_is_checked_before_use() {
    let image = sample(false);
    let bytes = image.canonical_bytes().to_vec();
    let sections = sections(&bytes);
    let cases = [
        DecodeLimits {
            max_image_bytes: bytes.len() - 1,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_body_bytes: bytes.len() - HEADER_BYTES - 1,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_metadata_bytes: sections[2].len() - 1,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_payload_bytes: sections[3].len() - 1,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_sources: 1,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_modules: 2,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_string_bytes: 3,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_atoms_per_module: 1,
            ..DecodeLimits::default()
        },
        DecodeLimits {
            max_module_payload_bytes: b"opaque-elixir".len() - 1,
            ..DecodeLimits::default()
        },
    ];
    for limits in cases {
        assert!(matches!(
            BootImage::decode(bytes.clone(), limits),
            Err(FormatError::Limit { .. })
        ));
    }
}

#[test]
fn real_pinned_module_preserves_loader_owned_identity_and_metadata() {
    let beam = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr = parse_beam(beam).unwrap();
    let BeamSourceIdentity::RawBeam(raw_beam_sha256) = repr.source_identity else {
        panic!("fixture must have raw source identity");
    };
    let loaded = repr.loaded_info();
    let type_chunk_version = repr.type_chunk_version;
    let otp = SourceIdentity::new(
        SourceLocator::new(
            SourceRole::OtpRuntime,
            VirtualRoot::new("/__dream_embedded_otp__").unwrap(),
        ),
        ArchiveSha256::digest(b"exact compressed runtime archive bytes"),
    );
    let payload = b"DREAMIR\0 opaque pinned factorial payload".to_vec();
    let input = ModuleInput {
        source: otp.clone(),
        entry: EntryPath::new("lib/test/ebin/factorial.beam").unwrap(),
        raw_beam_sha256,
        loaded: loaded.clone(),
        type_chunk_version,
        atom_plan: AtomAdmissionPlan::new(vec![atom("factorial"), atom("fact")]).unwrap(),
        payload: payload.clone(),
    };
    let image = BootImage::build(
        header(),
        vec![otp.clone()],
        vec![input],
        DecodeLimits::default(),
    )
    .unwrap();
    let reparsed = BootImage::decode(
        Arc::<[u8]>::from(image.canonical_bytes()),
        DecodeLimits::default(),
    )
    .unwrap();
    let expected = ModuleExpectation {
        source: otp,
        entry: EntryPath::new("lib/test/ebin/factorial.beam").unwrap(),
        raw_beam_sha256,
        loaded,
        type_chunk_version,
    };
    let ModuleApplicability::Applicable(selected) =
        reparsed.select_module(&requirements(), &expected).unwrap()
    else {
        panic!("pinned module should be applicable");
    };
    assert_eq!(selected.payload(), payload);
    assert_eq!(selected.metadata().raw_beam_sha256(), raw_beam_sha256);
    assert_eq!(selected.metadata().loaded(), &expected.loaded);
    assert_eq!(selected.metadata().type_chunk_version(), type_chunk_version);
    assert_eq!(
        selected
            .metadata()
            .atom_plan()
            .atoms()
            .iter()
            .map(Atom::as_str)
            .collect::<Vec<_>>(),
        ["factorial", "fact"]
    );
}
