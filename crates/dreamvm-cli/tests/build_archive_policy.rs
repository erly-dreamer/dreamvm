//! Deterministic contracts for the build script's embedded-runtime packer.

#![allow(missing_docs)]

#[path = "../build_support.rs"]
mod build_support;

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
    let bytes = build_support::pack_source_workspaces(&dream, &erly).unwrap();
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

    let bundle = dreamvm_core_code::RuntimeBundle::otp(
        hybrid,
        dreamvm_core_code::ApplicationBundle::empty(),
    )
    .expect("runtime validation must accept the hybrid methods");
    let archive = bundle.otp_archive().unwrap();
    let kernel_ebin =
        Path::new(dreamvm_core_code::EMBEDDED_OTP_ROOT).join("lib/kernel-dynamic/ebin");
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

#[cfg(feature = "embedded-otp")]
#[test]
fn real_build_script_artifacts_are_exact_and_reproducible() {
    let out_dir = Path::new(env!("OUT_DIR"));
    let archive = std::fs::read(out_dir.join("embedded_otp.zip")).unwrap();
    let selected = build_support::select_otp_boot_image_source(&archive).unwrap();
    let stats = build_support::inspect_archive(&archive).unwrap();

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
}
