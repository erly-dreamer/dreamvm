//! Deterministic contracts for the build script's embedded OTP/Elixir packer.

#![allow(missing_docs)]

#[path = "../build_support.rs"]
mod build_support;

use std::io::Read;
use std::path::{Path, PathBuf};

use build_support::{
    ElixirZipPolicy, OtpZipPolicy, archive_stamp, choose_elixir_root, elixir_version_matches_pin,
    inspect_archive, pack_tree,
};
use std::time::{Duration, Instant};

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("fixture file has a parent")).unwrap();
    std::fs::write(path, bytes).unwrap();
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
    assert!(error.contains("unknown DREAMVM_EMBED_OTP_ZIP_POLICY"));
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

#[cfg(unix)]
#[test]
fn stamp_identity_keeps_distinct_non_utf8_roots_distinct() {
    use std::os::unix::ffi::OsStrExt;
    let first = PathBuf::from(std::ffi::OsStr::from_bytes(b"/otp/\xff"));
    let second = PathBuf::from(std::ffi::OsStr::from_bytes(b"/otp/\xfe"));
    assert_ne!(
        archive_stamp(7, &first, "29.0.5", 11, OtpZipPolicy::Deflated),
        archive_stamp(7, &second, "29.0.5", 11, OtpZipPolicy::Deflated)
    );
}

#[test]
fn hybrid_stores_exact_script_primload_set_and_preserves_every_byte_and_order() {
    let fixture = fixture();
    let licenses = tempfile::tempdir().unwrap();
    write(&licenses.path().join("LICENSE"), b"repo license");
    write(&licenses.path().join("NOTICE"), b"repo notice");
    let licenses = build_support::read_licenses(licenses.path()).unwrap();

    let deflated = pack_tree(fixture.path(), &licenses, "otp", OtpZipPolicy::Deflated).unwrap();
    let hybrid = pack_tree(
        fixture.path(),
        &licenses,
        "otp",
        OtpZipPolicy::BootBeamsStored,
    )
    .unwrap();
    assert_eq!(
        hybrid,
        pack_tree(
            fixture.path(),
            &licenses,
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
            "lib/kernel-dynamic/ebin/kernel.app",
            "lib/stdlib-dynamic/ebin/gamma.beam",
            "lib/stdlib-dynamic/ebin/stdlib.app",
            "releases/29/no_dot_erlang.boot",
            "bin/no_dot_erlang.boot",
        ]
    );
    for name in [
        "lib/other-1/ebin/other.beam",
        "lib/other-1/include/other.hrl",
        "lib/other-1/priv/data.txt",
        "releases/29/no_dot_erlang.script",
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
    assert_eq!(stats.stored.entries, 7);
    assert_eq!(
        stats.stored.uncompressed_bytes,
        (b"alpha beam".len()
            + b"beta beam".len()
            + b"kernel app".len()
            + b"gamma beam".len()
            + b"stdlib app".len()
            + b"boot".len()
            + b"named boot".len()) as u64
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
    let error = pack_tree(fixture.path(), &[], "otp", OtpZipPolicy::BootBeamsStored).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("missing files"));
}

#[test]
fn configured_prepacked_archive_is_validated_without_repacking() {
    let fixture = fixture();
    let bytes = pack_tree(fixture.path(), &[], "otp", OtpZipPolicy::BootBeamsStored).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("prepacked.zip");
    write(&path, &bytes);

    let (validated, stats) = build_support::read_configured_archive(&path).unwrap();
    assert_eq!(validated, bytes);
    assert_eq!(stats.stored.entries, 7);
    assert_eq!(
        build_support::classify_otp_archive_policy(&validated).unwrap(),
        OtpZipPolicy::BootBeamsStored
    );
}

#[test]
fn elixir_ebin_stored_policy_stores_ebin_beams_and_apps_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        &root.join("lib/elixir/ebin/Elixir.Kernel.beam"),
        b"kernel beam",
    );
    write(&root.join("lib/elixir/ebin/elixir.app"), b"elixir app");
    write(&root.join("lib/elixir/priv/unicode.txt"), b"priv data");
    let deflated =
        build_support::pack_elixir_tree(root, &[], "elixir", ElixirZipPolicy::Deflated).unwrap();
    assert_eq!(
        build_support::classify_elixir_archive_policy(&deflated).unwrap(),
        ElixirZipPolicy::Deflated
    );
    let stored_zip =
        build_support::pack_elixir_tree(root, &[], "elixir", ElixirZipPolicy::EbinStored).unwrap();
    assert_eq!(
        build_support::classify_elixir_archive_policy(&stored_zip).unwrap(),
        ElixirZipPolicy::EbinStored
    );
    assert_eq!(inspect_archive(&stored_zip).unwrap().stored.entries, 2);
}

#[test]
fn configured_archive_rejects_a_wrong_stored_set() {
    let fixture = fixture();
    let deflated = pack_tree(fixture.path(), &[], "otp", OtpZipPolicy::Deflated).unwrap();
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

#[test]
fn frozen_atoms_builder_is_order_invariant_over_zip_entry_layout() {
    fn minimal_beam_with_atoms(names: &[&str]) -> Vec<u8> {
        let mut atu8 = Vec::new();
        atu8.extend_from_slice(&(names.len() as u32).to_be_bytes());
        for name in names {
            atu8.push(name.len() as u8);
            atu8.extend_from_slice(name.as_bytes());
        }
        let pad = (4 - (atu8.len() % 4)) % 4;
        let form_size = (4 + 8 + atu8.len() + pad) as u32;
        let mut beam = Vec::new();
        beam.extend_from_slice(b"FOR1");
        beam.extend_from_slice(&form_size.to_be_bytes());
        beam.extend_from_slice(b"BEAM");
        beam.extend_from_slice(b"AtU8");
        beam.extend_from_slice(&(atu8.len() as u32).to_be_bytes());
        beam.extend_from_slice(&atu8);
        beam.resize(beam.len() + pad, 0);
        beam
    }

    let make_zip = |entries: &[(&str, Vec<u8>)]| -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
            for (name, data) in entries {
                zip.start_file(
                    *name,
                    zip::write::FileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
                std::io::Write::write_all(&mut zip, data).unwrap();
            }
            zip.finish().unwrap();
        }
        out
    };

    let beam_a = minimal_beam_with_atoms(&["mod_a", "ok", "shared_fn", "zebra"]);
    let beam_b = minimal_beam_with_atoms(&["mod_b", "apple", "shared_fn", "true"]);
    let zip_forward = make_zip(&[
        ("lib/a/ebin/mod_a.beam", beam_a.clone()),
        ("lib/b/ebin/mod_b.beam", beam_b.clone()),
    ]);
    let zip_reverse = make_zip(&[
        ("lib/b/ebin/mod_b.beam", beam_b),
        ("lib/a/ebin/mod_a.beam", beam_a),
    ]);

    let bin_fwd = build_support::build_frozen_atoms_from_archives(&[&zip_forward]).unwrap();
    let bin_rev = build_support::build_frozen_atoms_from_archives(&[&zip_reverse]).unwrap();
    assert_eq!(
        bin_fwd, bin_rev,
        "frozen_atoms.bin must be byte-for-byte deterministic"
    );

    let frozen = dreamvm_core_word::FrozenAtomBase::from_bytes(&bin_fwd).unwrap();
    assert_eq!(frozen.len(), 48 + 5);
    assert_eq!(frozen.lookup("ok"), Some(1));
    assert_eq!(frozen.lookup("apple"), Some(49));
    assert_eq!(frozen.lookup("mod_a"), Some(50));
    assert_eq!(frozen.lookup("mod_b"), Some(51));
    assert_eq!(frozen.lookup("shared_fn"), Some(52));
    assert_eq!(frozen.lookup("zebra"), Some(53));
}

#[cfg(feature = "embedded-otp")]
#[test]
fn real_build_script_artifacts_are_exact_and_reproducible() {
    let archive = dreamvm_embedded_bundles::embedded_otp_zip()
        .expect("embedded-otp feature embeds the OTP archive");
    let stats = build_support::inspect_archive(archive).unwrap();

    assert_eq!(
        dreamvm_embedded_bundles::OTP_ZIP_POLICY,
        Some("boot-beams-stored"),
        "an ordinary build must use the measured production archive policy"
    );
    assert_eq!(
        build_support::classify_otp_archive_policy(archive).unwrap(),
        OtpZipPolicy::BootBeamsStored
    );
    assert!(
        stats.stored.entries > 202,
        "expected primLoad + compiler + .app + .boot Stored entries, got {}",
        stats.stored.entries
    );
    #[cfg(feature = "embedded-elixir")]
    {
        let ex_archive = dreamvm_embedded_bundles::embedded_elixir_zip()
            .expect("embedded-elixir feature embeds the Elixir archive");
        assert_eq!(
            dreamvm_embedded_bundles::ELIXIR_ZIP_POLICY,
            Some("ebin-stored")
        );
        assert_eq!(
            build_support::classify_elixir_archive_policy(ex_archive).unwrap(),
            ElixirZipPolicy::EbinStored
        );
    }
}

#[test]
fn packaged_bundle_licenses_and_fallback_pins_match_workspace_sources() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ws_root = manifest_dir.parent().unwrap().parent().unwrap();
    let mise_toml = match std::fs::read_to_string(ws_root.join("mise.toml")) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("cannot read workspace mise.toml: {error}"),
    };

    for rel in [
        "licenses/otp/LICENSE.txt",
        "licenses/otp/NOTICE",
        "licenses/elixir/LICENSE",
    ] {
        let pkg_bytes = std::fs::read(manifest_dir.join(rel))
            .unwrap_or_else(|e| panic!("missing packaged {rel}: {e}"));
        assert!(
            !pkg_bytes.trim_ascii_end().is_empty(),
            "empty packaged {rel}"
        );
        if mise_toml.is_none() {
            continue;
        }
        let ws_bytes = std::fs::read(ws_root.join(rel))
            .unwrap_or_else(|e| panic!("missing workspace {rel}: {e}"));
        assert_eq!(
            pkg_bytes.trim_ascii_end(),
            ws_bytes.trim_ascii_end(),
            "packaged {rel} drifted from workspace"
        );
    }

    let Some(mise_toml) = mise_toml else {
        return;
    };
    let build_rs = std::fs::read_to_string(manifest_dir.join("build.rs")).unwrap();
    for (const_name, mise_key) in [
        ("FALLBACK_OTP_PIN", "erlang"),
        ("FALLBACK_ELIXIR_PIN", "elixir"),
    ] {
        let fallback_val = build_rs
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix(&format!("const {const_name}: &str = \""))
                    .and_then(|r| r.strip_suffix("\";"))
            })
            .unwrap_or_else(|| panic!("missing {const_name} in build.rs"));
        let mise_val = mise_toml
            .lines()
            .find_map(|l| {
                let rest = l.trim().strip_prefix(mise_key)?.trim_start();
                let rest = rest.strip_prefix('=')?.trim_start();
                rest.split('"').nth(1)
            })
            .unwrap_or_else(|| panic!("missing {mise_key} in mise.toml"));
        assert_eq!(
            fallback_val, mise_val,
            "{const_name} in build.rs drifted from mise.toml `{mise_key}`"
        );
    }
}

#[test]
fn elixir_version_file_matches_its_mise_pin() {
    // mise names Elixir installs `<version>-otp-<major>`; `VERSION` holds the version.
    assert!(elixir_version_matches_pin("1.20.5", "1.20.5-otp-29"));
    assert!(elixir_version_matches_pin("1.20.5", "1.20.5"));
    assert!(elixir_version_matches_pin(
        "1.20.0-rc.6",
        "1.20.0-rc.6-otp-29"
    ));
    assert!(!elixir_version_matches_pin("1.19.4", "1.20.5-otp-29"));
    assert!(!elixir_version_matches_pin("1.20.0", "1.20.0-rc.6-otp-29"));
}

#[test]
fn exact_mise_elixir_pin_outranks_a_same_version_path_install() {
    let temp = tempfile::tempdir().unwrap();
    let install = |dir: &str, version: &str| {
        let root = temp.path().join(dir);
        write(&root.join("VERSION"), version.as_bytes());
        root
    };
    let mise_otp29 = install("mise/installs/elixir/1.20.5-otp-29", "1.20.5\n");
    let path_otp28 = install("path/elixir-1.20.5-otp-28", "1.20.5\n");
    let path_old = install("path/elixir-1.19.4", "1.19.4\n");
    let version_of = |root: &Path| {
        std::fs::read_to_string(root.join("VERSION"))
            .unwrap()
            .trim()
            .to_owned()
    };
    let pin = Some("1.20.5-otp-29");

    assert_eq!(
        choose_elixir_root(
            pin,
            Some(mise_otp29.clone()),
            vec![path_old.clone(), path_otp28.clone()],
            version_of
        ),
        Some(mise_otp29)
    );
    assert_eq!(
        choose_elixir_root(
            pin,
            None,
            vec![path_old.clone(), path_otp28.clone()],
            version_of
        ),
        Some(path_otp28)
    );
    assert_eq!(
        choose_elixir_root(pin, None, vec![path_old.clone()], version_of),
        Some(path_old)
    );
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// Two distinct non-UTF-8 file names would collapse to one lossy ZIP entry name,
/// so the packer refuses them instead of publishing an archive that drops a file.
#[cfg(unix)]
#[test]
fn packer_refuses_file_names_that_have_no_faithful_archive_spelling() {
    use std::os::unix::ffi::OsStrExt;
    let root = fixture();
    let ebin = root.path().join("lib/other-1/ebin");
    write(
        &ebin.join(std::ffi::OsStr::from_bytes(b"first_\xff.beam")),
        b"one",
    );
    let error = pack_tree(root.path(), &[], "otp", OtpZipPolicy::Deflated)
        .expect_err("a non-UTF-8 ebin file name cannot be packed");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");

    let licenses = scratch();
    write(
        &licenses
            .path()
            .join(std::ffi::OsStr::from_bytes(b"LICENSE_\xfe")),
        b"license",
    );
    let error = build_support::read_licenses(licenses.path())
        .expect_err("a non-UTF-8 license file name cannot be packed");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{error}");
}

#[test]
fn license_key_follows_names_and_bytes_not_mtimes() {
    let dir = scratch();
    write(&dir.path().join("LICENSE"), b"one");
    let key = |dir: &Path| build_support::licenses_key(&build_support::read_licenses(dir).unwrap());
    let before = key(dir.path());
    write(&dir.path().join("LICENSE"), b"two");
    assert_ne!(before, key(dir.path()), "edited bytes change the key");
    write(&dir.path().join("LICENSE"), b"one");
    assert_eq!(before, key(dir.path()));
    write(&dir.path().join("NOTICE"), b"one");
    assert_ne!(before, key(dir.path()), "an added file changes the key");
    assert!(build_support::read_licenses(&dir.path().join("absent")).is_err());
}

#[test]
fn source_hash_reports_unreadable_inputs_and_tracks_the_file_set() {
    let dir = scratch();
    write(&dir.path().join("a"), b"a");
    write(&dir.path().join("b"), b"b");
    let only_a = build_support::source_hash(dir.path(), &["a"]).unwrap();
    let both = build_support::source_hash(dir.path(), &["a", "b"]).unwrap();
    assert_ne!(only_a, both);
    let error = build_support::source_hash(dir.path(), &["a", "missing"]).unwrap_err();
    assert!(error.contains("missing"), "{error}");
}

#[test]
fn generation_stamp_binds_every_output_and_the_key() {
    let dir = scratch();
    let zip = dir.path().join("a.zip");
    let sha = dir.path().join("a.zip.sha256");
    let meta = dir.path().join("a.meta");
    write(&zip, b"zip-one");
    write(&sha, b"digest-one");
    write(&meta, b"meta-one");
    let outputs = [zip.as_path(), sha.as_path(), meta.as_path()];
    let stamp = build_support::generation_stamp("key\n", &outputs).unwrap();
    assert_eq!(
        stamp,
        build_support::generation_stamp("key\n", &outputs).unwrap()
    );
    assert_ne!(
        stamp,
        build_support::generation_stamp("other\n", &outputs).unwrap()
    );
    // A zip and digest pair copied from another build.
    write(&zip, b"zip-two");
    write(&sha, b"digest-two");
    assert_ne!(
        stamp,
        build_support::generation_stamp("key\n", &outputs).unwrap()
    );
    write(&zip, b"zip-one");
    write(&sha, b"digest-one");
    assert_eq!(
        stamp,
        build_support::generation_stamp("key\n", &outputs).unwrap()
    );
    // An edited metadata sidecar.
    write(&meta, b"meta-edited");
    assert_ne!(
        stamp,
        build_support::generation_stamp("key\n", &outputs).unwrap()
    );
    std::fs::remove_file(&meta).unwrap();
    assert!(build_support::generation_stamp("key\n", &outputs).is_none());
}

#[test]
fn otp_meta_rejects_extra_columns_and_rows() {
    let good = "deflated\n1\t2\t3\n4\t5\t6\n";
    let (policy, stats) = build_support::parse_otp_meta(good).unwrap();
    assert_eq!(policy, OtpZipPolicy::Deflated);
    assert_eq!(
        (stats.stored.entries, stats.deflated.uncompressed_bytes),
        (1, 6)
    );
    assert!(build_support::parse_otp_meta("deflated\n1\t2\t3\t9\n4\t5\t6\n").is_none());
    assert!(build_support::parse_otp_meta(&format!("{good}7\t8\t9\n")).is_none());
    assert!(build_support::parse_otp_meta("deflated\n1\t2\n4\t5\t6\n").is_none());
}

#[test]
fn write_if_changed_replaces_whole_files_and_leaves_no_staging_file() {
    let dir = scratch();
    let path = dir.path().join("out.bin");
    assert!(build_support::write_if_changed(&path, b"first"));
    assert!(!build_support::write_if_changed(&path, b"first"));
    assert!(build_support::write_if_changed(&path, b"second!"));
    assert_eq!(std::fs::read(&path).unwrap(), b"second!");
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["out.bin"]);
}

#[test]
fn remove_if_present_tolerates_absence_only() {
    let dir = scratch();
    let file = dir.path().join("stamp");
    build_support::remove_if_present(&file);
    write(&file, b"x");
    build_support::remove_if_present(&file);
    assert!(!file.exists());
    let result = std::panic::catch_unwind(|| {
        // A directory cannot be removed as a file, so this is not absence.
        let blocked = tempfile::tempdir().unwrap();
        build_support::remove_if_present(blocked.path());
    });
    assert!(result.is_err());
}

#[test]
fn absolute_keeps_a_crate_relative_root_valid() {
    let resolved = build_support::absolute(Path::new("some/root"));
    assert!(resolved.is_absolute());
    assert!(resolved.ends_with("some/root"));
}

#[cfg(unix)]
fn shell(script: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("sh");
    cmd.args(["-c", script]);
    cmd
}

#[cfg(unix)]
#[test]
fn run_bounded_captures_output_and_status() {
    let run = build_support::run_bounded(
        &mut shell("echo out; echo err >&2; exit 7"),
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(run.status.unwrap().code(), Some(7));
    assert_eq!(run.stdout, b"out\n");
    assert_eq!(run.stderr, b"err\n");
}

#[cfg(unix)]
#[test]
fn run_bounded_kills_a_child_that_outlives_the_limit() {
    let started = Instant::now();
    let run = build_support::run_bounded(
        &mut shell("echo partial; exec sleep 30"),
        Duration::from_millis(500),
    )
    .unwrap();
    assert!(run.status.is_none());
    assert_eq!(run.stdout, b"partial\n");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[cfg(unix)]
#[test]
fn run_bounded_does_not_wait_for_a_descendant_holding_the_pipes() {
    let started = Instant::now();
    let run = build_support::run_bounded(
        &mut shell("echo done; sleep 3 & exit 7"),
        Duration::from_millis(500),
    )
    .unwrap();
    assert_eq!(run.status.unwrap().code(), Some(7));
    assert_eq!(run.stdout, b"done\n");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn archive_names_are_plain_relative_paths_the_runtime_accepts() {
    assert_eq!(
        build_support::archive_name(Path::new("lib/kernel/ebin/a.beam")).unwrap(),
        "lib/kernel/ebin/a.beam"
    );
    for bad in ["", "/abs/a.beam", "../a.beam", "a/../b", "./a.beam"] {
        let error = build_support::archive_name(Path::new(bad)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{bad:?}");
    }
}

#[test]
fn archive_names_enforce_the_runtime_path_depth_limit() {
    let path_of = |depth: usize| vec!["d"; depth].join("/");
    let name = build_support::archive_name(Path::new(&path_of(64))).unwrap();
    assert_eq!(name, path_of(64));
    let error = build_support::archive_name(Path::new(&path_of(65))).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("64 components"), "{error}");
}

#[cfg(unix)]
#[test]
fn archive_names_refuse_a_literal_backslash_component() {
    let error = build_support::archive_name(Path::new("lib/odd\\name.beam")).unwrap_err();
    assert!(error.to_string().contains("backslash"), "{error}");
}
