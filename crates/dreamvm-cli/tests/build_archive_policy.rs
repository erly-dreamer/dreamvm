//! Deterministic contracts for the build script's embedded-runtime packer.

#![allow(missing_docs)]

#[path = "../boot_image_producer.rs"]
mod boot_image_producer;
#[path = "../build_support.rs"]
mod build_support;
#[path = "../build.rs"]
#[allow(dead_code)]
mod source_build;

use std::io::Read;
use std::path::{Path, PathBuf};

use build_support::{OtpZipPolicy, archive_stamp, inspect_archive, pack_tree};

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("fixture file has a parent")).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn source_bundle_excludes_text_and_cbor_crash_dumps() {
    let temp = tempfile::tempdir().unwrap();
    let dream = temp.path().join("dreamvm");
    let erly = temp.path().join("erly");
    for root in [&dream, &erly] {
        write(&root.join("Cargo.toml"), b"[workspace]\n");
        write(
            &root.join("crates/example/src/lib.rs"),
            b"pub fn run() {}\n",
        );
        write(&root.join("crates/example/erl_crash.dump"), b"text dump");
        write(
            &root.join("crates/example/erl_crash.dump.cbor"),
            b"cbor dump",
        );
        write(
            &root.join("crates/example/src/erl_crash.dump.cbor.txt"),
            b"source input",
        );
    }
    let bytes = source_build::pack_source_workspaces(&dream, &erly).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    for prefix in ["dreamvm", "erly"] {
        assert!(archive.by_name(&format!("{prefix}/Cargo.toml")).is_ok());
        assert!(
            archive
                .by_name(&format!("{prefix}/crates/example/src/lib.rs"))
                .is_ok()
        );
        assert!(
            archive
                .by_name(&format!(
                    "{prefix}/crates/example/src/erl_crash.dump.cbor.txt"
                ))
                .is_ok()
        );
        for name in ["erl_crash.dump", "erl_crash.dump.cbor"] {
            assert!(
                archive
                    .by_name(&format!("{prefix}/crates/example/{name}"))
                    .is_err()
            );
        }
    }
}

fn fixture() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("releases/start_erl.data"), b"14.0 29\n");
    write(
        &root.join("releases/29/no_dot_erlang.script"),
        br#"{script,{"Erlang/OTP","29"},
             [{path,["$ROOT/lib/kernel-dynamic/ebin",
                     "$ROOT/lib/stdlib-dynamic/ebin"]},
              {primLoad,[alpha,beta]},
              {path,["$ROOT/lib/stdlib-dynamic/ebin"]},
              {primLoad,[gamma]}]}.
"#,
    );
    write(&root.join("releases/29/OTP_VERSION"), b"29.0.5\n");
    write(&root.join("releases/29/no_dot_erlang.boot"), b"boot");
    write(&root.join("bin/no_dot_erlang.boot"), b"named boot");
    write(
        &root.join("lib/kernel-dynamic/ebin/alpha.beam"),
        b"alpha beam",
    );
    write(
        &root.join("lib/kernel-dynamic/ebin/beta.beam"),
        b"beta beam",
    );
    write(
        &root.join("lib/kernel-dynamic/ebin/kernel.app"),
        b"kernel app",
    );
    write(
        &root.join("lib/stdlib-dynamic/ebin/gamma.beam"),
        b"gamma beam",
    );
    write(
        &root.join("lib/stdlib-dynamic/ebin/stdlib.app"),
        b"stdlib app",
    );
    write(&root.join("lib/other-1/ebin/other.beam"), b"other beam");
    write(&root.join("lib/other-1/include/other.hrl"), b"header");
    write(&root.join("lib/other-1/priv/data.txt"), b"private data");
    write(&root.join("LICENSE"), b"install license");
    temp
}

fn archive_entries(bytes: &[u8]) -> Vec<(String, zip::CompressionMethod, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..zip.len())
        .map(|index| {
            let mut file = zip.by_index(index).unwrap();
            let name = file.name().to_string();
            let method = file.compression();
            let mut contents = Vec::new();
            file.read_to_end(&mut contents).unwrap();
            (name, method, contents)
        })
        .collect()
}

fn repack_with_stored(bytes: &[u8], stored: &[&str]) -> Vec<u8> {
    let entries = archive_entries(bytes);
    let mut output = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut output));
        for (name, _, contents) in entries {
            let method = if stored.contains(&name.as_str()) {
                zip::CompressionMethod::Stored
            } else {
                zip::CompressionMethod::Deflated
            };
            zip.start_file(
                name,
                zip::write::FileOptions::default().compression_method(method),
            )
            .unwrap();
            std::io::Write::write_all(&mut zip, &contents).unwrap();
        }
        zip.finish().unwrap();
    }
    output
}

fn archive_with_duplicate_name() -> Vec<u8> {
    let mut output = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut output));
        for contents in [b"first".as_slice(), b"second".as_slice()] {
            zip.start_file(
                "lib/kernel-1/ebin/duplicate.beam",
                zip::write::FileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            std::io::Write::write_all(&mut zip, contents).unwrap();
        }
        zip.finish().unwrap();
    }
    output
}

#[test]
fn policies_are_strict_default_to_the_measured_boot_set_and_keep_a_compact_opt_out() {
    assert_eq!(OtpZipPolicy::DEFAULT, OtpZipPolicy::BootBeamsStored);
    assert_eq!(OtpZipPolicy::parse(None).unwrap(), OtpZipPolicy::DEFAULT);
    assert_eq!(
        OtpZipPolicy::parse(Some("deflated".as_ref())).unwrap(),
        OtpZipPolicy::Deflated
    );
    assert_eq!(
        OtpZipPolicy::parse(Some("boot-beams-stored".as_ref())).unwrap(),
        OtpZipPolicy::BootBeamsStored
    );
    let error = OtpZipPolicy::parse(Some("store-everything".as_ref())).unwrap_err();
    assert!(error.contains("unknown DREAM_EMBED_OTP_ZIP_POLICY"));
    assert!(OtpZipPolicy::parse(Some("".as_ref())).is_err());
}

#[test]
fn stamp_identity_includes_the_policy() {
    let root = PathBuf::from("/otp/root");
    let deflated = archive_stamp(7, &root, "29.0.5", 11, OtpZipPolicy::Deflated);
    let hybrid = archive_stamp(7, &root, "29.0.5", 11, OtpZipPolicy::BootBeamsStored);
    assert_ne!(deflated, hybrid);
    assert!(deflated.ends_with("deflated\n"));
    assert!(hybrid.ends_with("boot-beams-stored\n"));
}

#[test]
fn hybrid_stores_exact_script_primload_set_and_preserves_every_byte_and_order() {
    let fixture = fixture();
    let licenses = tempfile::tempdir().unwrap();
    write(&licenses.path().join("LICENSE"), b"repo license");
    write(&licenses.path().join("NOTICE"), b"repo notice");

    let deflated = pack_tree(
        fixture.path(),
        licenses.path(),
        "otp",
        OtpZipPolicy::Deflated,
    )
    .unwrap();
    let hybrid = pack_tree(
        fixture.path(),
        licenses.path(),
        "otp",
        OtpZipPolicy::BootBeamsStored,
    )
    .unwrap();
    assert_eq!(
        hybrid,
        pack_tree(
            fixture.path(),
            licenses.path(),
            "otp",
            OtpZipPolicy::BootBeamsStored
        )
        .unwrap(),
        "packing must be deterministic"
    );

    let deflated_entries = archive_entries(&deflated);
    let hybrid_entries = archive_entries(&hybrid);
    assert_eq!(inspect_archive(&deflated).unwrap().stored.entries, 0);
    assert_eq!(
        build_support::classify_otp_archive_policy(&deflated).unwrap(),
        OtpZipPolicy::Deflated
    );
    assert_eq!(
        build_support::classify_otp_archive_policy(&hybrid).unwrap(),
        OtpZipPolicy::BootBeamsStored
    );
    assert_eq!(
        deflated_entries
            .iter()
            .map(|(name, _, bytes)| (name, bytes))
            .collect::<Vec<_>>(),
        hybrid_entries
            .iter()
            .map(|(name, _, bytes)| (name, bytes))
            .collect::<Vec<_>>(),
        "policy may change only the ZIP method"
    );

    let stored: Vec<_> = hybrid_entries
        .iter()
        .filter(|(_, method, _)| *method == zip::CompressionMethod::Stored)
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert_eq!(
        stored,
        [
            "lib/kernel-dynamic/ebin/alpha.beam",
            "lib/kernel-dynamic/ebin/beta.beam",
            "lib/stdlib-dynamic/ebin/gamma.beam",
        ]
    );
    for name in [
        "lib/kernel-dynamic/ebin/kernel.app",
        "lib/stdlib-dynamic/ebin/stdlib.app",
        "lib/other-1/ebin/other.beam",
        "releases/29/no_dot_erlang.boot",
        "bin/no_dot_erlang.boot",
        "licenses/otp/LICENSE",
    ] {
        assert_eq!(
            hybrid_entries
                .iter()
                .find(|(entry, _, _)| entry == name)
                .unwrap()
                .1,
            zip::CompressionMethod::Deflated,
            "{name} must remain Deflated"
        );
    }

    let stats = inspect_archive(&hybrid).unwrap();
    assert_eq!(stats.stored.entries, 3);
    assert_eq!(
        stats.stored.uncompressed_bytes,
        b"alpha beam".len() as u64 + b"beta beam".len() as u64 + b"gamma beam".len() as u64
    );
    assert_eq!(
        stats.stored.compressed_bytes,
        stats.stored.uncompressed_bytes
    );
    assert_eq!(
        stats.stored.entries + stats.deflated.entries,
        hybrid_entries.len() as u64
    );

    let bundle = dreamvm_code_server::RuntimeBundle::otp(
        hybrid,
        dreamvm_code_server::ApplicationBundle::empty(),
    )
    .expect("runtime validation must accept the hybrid methods");
    let archive = bundle.otp_archive().unwrap();
    let kernel_ebin =
        Path::new(dreamvm_code_server::EMBEDDED_OTP_ROOT).join("lib/kernel-dynamic/ebin");
    assert_eq!(
        archive.read_module_bytes(&kernel_ebin, "alpha").as_deref(),
        Some(b"alpha beam".as_slice())
    );
}

#[test]
fn hybrid_refuses_a_script_and_installation_mismatch() {
    let fixture = fixture();
    std::fs::remove_file(fixture.path().join("lib/stdlib-dynamic/ebin/gamma.beam")).unwrap();
    let error = pack_tree(
        fixture.path(),
        Path::new("/missing-licenses"),
        "otp",
        OtpZipPolicy::BootBeamsStored,
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("missing files"));
}

#[test]
fn configured_prepacked_archive_is_validated_without_repacking() {
    let fixture = fixture();
    let bytes = pack_tree(
        fixture.path(),
        Path::new("/missing-licenses"),
        "otp",
        OtpZipPolicy::BootBeamsStored,
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("prepacked.zip");
    write(&path, &bytes);

    let (validated, stats) = build_support::read_configured_archive(&path).unwrap();
    assert_eq!(validated, bytes);
    assert_eq!(stats.stored.entries, 3);
    assert_eq!(
        build_support::classify_otp_archive_policy(&validated).unwrap(),
        OtpZipPolicy::BootBeamsStored
    );
}

#[test]
fn configured_archive_rejects_a_wrong_stored_set() {
    let fixture = fixture();
    let deflated = pack_tree(
        fixture.path(),
        Path::new("/missing-licenses"),
        "otp",
        OtpZipPolicy::Deflated,
    )
    .unwrap();
    let wrong = repack_with_stored(&deflated, &["lib/other-1/ebin/other.beam"]);
    let error = build_support::classify_otp_archive_policy(&wrong).unwrap_err();
    assert!(error.contains("Stored entries do not match"));
    assert!(error.contains("lib/other-1/ebin/other.beam"));
}

#[test]
fn configured_archive_rejects_an_explicit_selector_mismatch() {
    let error = build_support::resolve_configured_policy(
        Some(OtpZipPolicy::BootBeamsStored),
        OtpZipPolicy::Deflated,
    )
    .unwrap_err();
    assert!(error.contains("boot-beams-stored"));
    assert!(error.contains("deflated"));
}

#[test]
fn configured_archive_rejects_duplicate_entry_names() {
    let error = build_support::inspect_archive(&archive_with_duplicate_name()).unwrap_err();
    assert!(error.contains("duplicate ZIP entry name"));
}

fn real_boot_archive(script_modules: &[&str], files: &[(&str, &[u8])]) -> Vec<u8> {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("releases/start_erl.data"), b"14.0 29\n");
    write(&root.join("releases/29/OTP_VERSION"), b"29.0.5\n");
    let script = format!(
        "{{script,{{\"Erlang/OTP\",\"29\"}},[{{path,[\"$ROOT/lib/kernel-1/ebin\"]}},{{primLoad,[{}]}}]}}.\n",
        script_modules.join(",")
    );
    write(
        &root.join("releases/29/no_dot_erlang.script"),
        script.as_bytes(),
    );
    for (module, bytes) in files {
        write(
            &root.join(format!("lib/kernel-1/ebin/{module}.beam")),
            bytes,
        );
    }
    pack_tree(
        root,
        Path::new("/missing-licenses"),
        "otp",
        OtpZipPolicy::Deflated,
    )
    .unwrap()
}

#[test]
fn boot_image_selector_derives_the_sorted_exact_primload_set() {
    let factorial = dreamvm_test_fixtures::fixture_bytes("factorial");
    let arith = dreamvm_test_fixtures::fixture_bytes("arith");
    let archive = real_boot_archive(
        &["factorial", "arith"],
        &[("factorial", factorial), ("arith", arith)],
    );
    let selected = build_support::select_otp_boot_image_source(&archive).unwrap();
    assert_eq!(selected.otp_release, "29.0.5");
    assert_eq!(
        selected
            .modules
            .iter()
            .map(|module| module.entry.as_str())
            .collect::<Vec<_>>(),
        [
            "lib/kernel-1/ebin/arith.beam",
            "lib/kernel-1/ebin/factorial.beam",
        ]
    );
    assert_eq!(selected.modules[0].bytes, arith);
    assert_eq!(selected.modules[1].bytes, factorial);
}

#[test]
fn boot_image_generation_is_deterministic_and_records_exact_source_identity() {
    use dreamvm_boot_image::{ArchiveSha256, BootImage, DecodeLimits, SchemaVersions};
    use dreamvm_ir::{RelocatableDecodeLimits, prepare_relocatable_module};
    use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256, parse_beam};

    let factorial = dreamvm_test_fixtures::fixture_bytes("factorial");
    let arith = dreamvm_test_fixtures::fixture_bytes("arith");
    let archive = real_boot_archive(
        &["factorial", "arith"],
        &[("factorial", factorial), ("arith", arith)],
    );
    let bifs = dreamvm::build_bif_table();
    let first = boot_image_producer::produce_otp_boot_image(&archive, &bifs).unwrap();
    let second = boot_image_producer::produce_otp_boot_image(&archive, &bifs).unwrap();
    assert_eq!(first, second);
    boot_image_producer::verify_otp_boot_image(&archive, &first).unwrap();

    let image = BootImage::decode(first.clone(), DecodeLimits::default()).unwrap();
    assert_eq!(image.header().schemas, SchemaVersions::CURRENT);
    assert_eq!(image.header().otp_release, "29.0.5");
    assert_eq!(image.sources().len(), 1);
    assert_eq!(
        image.sources()[0].archive_sha256(),
        ArchiveSha256::digest(&archive)
    );
    assert_eq!(
        image.sources()[0].locator().virtual_root().as_str(),
        dreamvm_code_server::EMBEDDED_OTP_ROOT
    );

    let expected = [("arith", arith), ("factorial", factorial)];
    let modules: Vec<_> = image.modules().collect();
    assert_eq!(modules.len(), expected.len());
    for (metadata, (name, raw)) in modules.into_iter().zip(expected) {
        let repr = parse_beam(raw).unwrap();
        assert_eq!(metadata.loaded(), &repr.loaded_info());
        assert_eq!(metadata.type_chunk_version(), repr.type_chunk_version);
        assert_eq!(metadata.raw_beam_sha256(), RawBeamSha256::digest(raw));
        assert_eq!(
            metadata.locator().entry().as_str(),
            format!("lib/kernel-1/ebin/{name}.beam")
        );
        assert!(!metadata.atom_plan().is_empty());

        let selected = image.lookup(metadata.locator()).unwrap().unwrap();
        let prepared = prepare_relocatable_module(
            selected.payload(),
            &bifs,
            BeamSourceIdentity::RawBeam(metadata.raw_beam_sha256()),
            dreamvm_ir::type_chunk_version_trusted(metadata.type_chunk_version()),
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert_eq!(prepared.loaded_info(), metadata.loaded());
        assert_eq!(prepared.atom_plan(), metadata.atom_plan());
    }

    let mut corrupt = first.clone();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0x01;
    assert!(
        boot_image_producer::verify_otp_boot_image(&archive, &corrupt)
            .unwrap_err()
            .contains("decode")
    );

    let different_archive = real_boot_archive(
        &["factorial", "arith"],
        &[("factorial", factorial), ("arith", factorial)],
    );
    assert!(
        boot_image_producer::verify_otp_boot_image(&different_archive, &first)
            .unwrap_err()
            .contains("source identity")
    );

    let complete = BootImage::decode(first, DecodeLimits::default()).unwrap();
    let metadata = complete.modules().next().unwrap();
    let payload = complete
        .lookup(metadata.locator())
        .unwrap()
        .unwrap()
        .payload()
        .to_vec();
    let partial = BootImage::build(
        complete.header().clone(),
        complete.sources().to_vec(),
        vec![dreamvm_boot_image::ModuleInput {
            source: metadata.source().clone(),
            entry: metadata.locator().entry().clone(),
            raw_beam_sha256: metadata.raw_beam_sha256(),
            loaded: metadata.loaded().clone(),
            type_chunk_version: metadata.type_chunk_version(),
            atom_plan: metadata.atom_plan().clone(),
            payload,
        }],
        DecodeLimits::default(),
    )
    .unwrap();
    assert!(
        boot_image_producer::verify_otp_boot_image(&archive, partial.canonical_bytes())
            .unwrap_err()
            .contains("expected the 2-module no-dot set")
    );
}

#[cfg(feature = "embedded-otp")]
#[test]
fn real_build_script_artifacts_are_exact_and_reproducible() {
    use dreamvm_boot_image::{ArchiveSha256, BootImage, DecodeLimits, SchemaVersions};
    use dreamvm_loader::{RawBeamSha256, parse_beam};

    let out_dir = Path::new(env!("OUT_DIR"));
    let archive = std::fs::read(out_dir.join("embedded_otp.zip")).unwrap();
    let image_bytes = std::fs::read(out_dir.join("embedded_boot_image.bin")).unwrap();
    let selected = build_support::select_otp_boot_image_source(&archive).unwrap();
    let stats = build_support::inspect_archive(&archive).unwrap();
    let image = BootImage::decode(image_bytes.clone(), DecodeLimits::default()).unwrap();
    boot_image_producer::verify_otp_boot_image(&archive, &image_bytes).unwrap();

    assert_eq!(
        option_env!("DREAM_EMBED_OTP_ZIP_POLICY"),
        Some("boot-beams-stored"),
        "an ordinary build must use the measured production archive policy"
    );
    assert_eq!(
        build_support::classify_otp_archive_policy(&archive).unwrap(),
        OtpZipPolicy::BootBeamsStored
    );
    assert_eq!(selected.modules.len(), 202);
    assert_eq!(stats.stored.entries, 202);

    assert_eq!(image.canonical_bytes(), image_bytes);
    assert_eq!(image.header().schemas, SchemaVersions::CURRENT);
    assert_eq!(image.header().otp_release, selected.otp_release);
    assert_eq!(image.sources().len(), 1);
    assert_eq!(
        image.sources()[0].archive_sha256(),
        ArchiveSha256::digest(&archive)
    );

    let modules: Vec<_> = image.modules().collect();
    assert_eq!(modules.len(), selected.modules.len());
    for (metadata, source) in modules.into_iter().zip(&selected.modules) {
        let repr = parse_beam(&source.bytes).unwrap();
        assert_eq!(metadata.locator().entry().as_str(), source.entry);
        assert_eq!(
            metadata.raw_beam_sha256(),
            RawBeamSha256::digest(&source.bytes)
        );
        assert_eq!(metadata.loaded(), &repr.loaded_info());
        assert_eq!(metadata.type_chunk_version(), repr.type_chunk_version);
        assert!(!metadata.atom_plan().is_empty());
    }

    let regenerated =
        boot_image_producer::produce_otp_boot_image(&archive, &dreamvm::build_bif_table()).unwrap();
    assert_eq!(regenerated, image_bytes);
}

#[cfg(feature = "embedded-otp")]
#[test]
fn produced_image_is_admitted_only_when_explicitly_attached() {
    use dreamvm_code_server::{
        ApplicationBundle, BootImageAdmission, CodePath, RuntimeProfile, prepare_resolved_module,
    };

    let archive = std::fs::read(Path::new(env!("OUT_DIR")).join("embedded_otp.zip")).unwrap();
    let selected = build_support::select_otp_boot_image_source(&archive).unwrap();
    let source = selected.modules.first().expect("nonempty no-dot boot set");
    let module_name = Path::new(&source.entry)
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .expect("canonical UTF-8 BEAM entry");
    let module = erly_symbols::Atom::from_utf8(module_name.as_bytes()).unwrap();
    let profile = if cfg!(feature = "embedded-elixir") {
        RuntimeProfile::Elixir
    } else {
        RuntimeProfile::Otp
    };
    let bifs = dreamvm_cli::build_bif_table();

    let production =
        dreamvm_cli::compiled_runtime_bundle(profile, ApplicationBundle::empty()).unwrap();
    assert!(!production.has_otp_boot_image());
    let mut production_path = CodePath::new();
    production.install(&mut production_path);
    let production_resolved = production_path.resolve_module(&module).unwrap().unwrap();
    assert_eq!(production_resolved.bytes, source.bytes);
    let production_prepared =
        prepare_resolved_module(&module, &production_resolved, &bifs).unwrap();
    assert!(matches!(
        production_prepared.admission,
        BootImageAdmission::NotConsidered
    ));

    let image_bytes =
        std::fs::read(Path::new(env!("OUT_DIR")).join("embedded_boot_image.bin")).unwrap();
    let comparison = dreamvm_cli::compiled_runtime_bundle(profile, ApplicationBundle::empty())
        .unwrap()
        .with_otp_boot_image(image_bytes, dreamvm_interp::pinned_otp_version())
        .unwrap();
    let mut comparison_path = CodePath::new();
    comparison.install(&mut comparison_path);
    let comparison_resolved = comparison_path.resolve_module(&module).unwrap().unwrap();
    let comparison_prepared =
        prepare_resolved_module(&module, &comparison_resolved, &bifs).unwrap();
    assert!(matches!(
        comparison_prepared.admission,
        BootImageAdmission::Accepted
    ));
}

struct NoBifs;

impl dreamvm_term::BifResolver for NoBifs {
    fn resolve_bif(
        &self,
        _module: &erly_symbols::Atom,
        _function: &erly_symbols::Atom,
        _arity: u32,
    ) -> Option<dreamvm_term::BifRef> {
        None
    }
}

impl dreamvm_term::BifSymbolizer for NoBifs {
    fn symbolize_bif(&self, _bif: dreamvm_term::BifRef) -> Option<erly_symbols::Mfa> {
        None
    }
}

struct Unsymbolizable(dreamvm_bif_erlang::BifTable);

impl dreamvm_term::BifResolver for Unsymbolizable {
    fn resolve_bif(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<dreamvm_term::BifRef> {
        dreamvm_term::BifResolver::resolve_bif(&self.0, module, function, arity)
    }

    fn resolve_static_bif(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<dreamvm_term::BifRef> {
        dreamvm_term::BifResolver::resolve_static_bif(&self.0, module, function, arity)
    }

    fn resolve_process_bif_index(
        &self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Option<u32> {
        dreamvm_term::BifResolver::resolve_process_bif_index(&self.0, module, function, arity)
    }
}

impl dreamvm_term::BifSymbolizer for Unsymbolizable {
    fn symbolize_bif(&self, _bif: dreamvm_term::BifRef) -> Option<erly_symbols::Mfa> {
        None
    }
}

#[test]
fn boot_image_generation_fails_loud_for_every_selected_module_phase() {
    let factorial = dreamvm_test_fixtures::fixture_bytes("factorial");
    let bifs = dreamvm::build_bif_table();

    let missing = real_boot_archive(&["factorial"], &[]);
    let error = boot_image_producer::produce_otp_boot_image(&missing, &bifs).unwrap_err();
    assert!(error.contains("missing files"));

    let malformed = real_boot_archive(&["factorial"], &[("factorial", b"not a BEAM")]);
    let error = boot_image_producer::produce_otp_boot_image(&malformed, &bifs).unwrap_err();
    assert!(error.contains("cannot parse selected boot module"));
    assert!(error.contains("factorial.beam"));

    let valid = real_boot_archive(&["factorial"], &[("factorial", factorial)]);
    let error = boot_image_producer::produce_otp_boot_image(&valid, &NoBifs).unwrap_err();
    assert!(error.contains("cannot lower selected boot module"));
    assert!(error.contains("factorial.beam"));

    let error = boot_image_producer::produce_otp_boot_image(
        &valid,
        &Unsymbolizable(dreamvm::build_bif_table()),
    )
    .unwrap_err();
    assert!(error.contains("cannot encode selected boot module"));
    assert!(error.contains("factorial.beam"));
}
