//! Real-fixture walk tests.
//!
//! Decodes committed fixture tarballs, walks them with `from_tarball_bytes`,
//! and asserts the walker produces the structural summary recorded in
//! `tests/fixtures/release_fixtures.toml`.
//!
//! The archives were built with the Rust `tar` and `flate2` crates.

use erly_release::{ApplicationStartType, decompress_if_gzip, from_tarball_bytes};
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Fixture index schema
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct FixtureFile {
    fixture: Vec<FixtureEntry>,
}

#[derive(Debug, Deserialize)]
struct FixtureEntry {
    description: String,
    tarball: String,
    gzip: bool,
    release_name: String,
    release_vsn: String,
    erts_vsn: String,
    app_names: Vec<String>,
    beam_counts: Vec<BeamCount>,
    has_relup: bool,
    has_script: bool,
    has_boot: bool,
    has_sys_config: bool,
    has_vm_args: bool,
}

#[derive(Debug, Deserialize)]
struct BeamCount {
    app: String,
    count: usize,
}

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn fixtures_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load_index() -> Vec<FixtureEntry> {
    let path = fixtures_dir().join("release_fixtures.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read release_fixtures.toml: {e}"));
    let file: FixtureFile = toml::from_str(&text).expect("valid TOML");
    file.fixture
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn test_all_fixtures_walk_ok() {
    let index = load_index();
    assert!(!index.is_empty(), "fixture index is empty");

    for entry in &index {
        let tarball_path = fixtures_dir().join(&entry.tarball);
        let raw_bytes = std::fs::read(&tarball_path)
            .unwrap_or_else(|e| panic!("cannot read {:?}: {e}", tarball_path));

        // The index's `gzip` flag must match the archive's actual framing;
        // `decompress_if_gzip` autodetects from the magic bytes alone and
        // would silently pass a mislabelled tarball through either branch.
        assert_eq!(
            raw_bytes.starts_with(b"\x1f\x8b"),
            entry.gzip,
            "{}: gzip flag does not match archive magic",
            entry.description
        );

        let decompressed = decompress_if_gzip(&raw_bytes)
            .unwrap_or_else(|e| panic!("decompress {:?}: {e}", entry.description));

        let release = from_tarball_bytes(&decompressed)
            .unwrap_or_else(|e| panic!("from_tarball_bytes {:?}: {e}", entry.description));

        // Name and version from the .rel file.
        assert_eq!(
            release.name, entry.release_name,
            "{}: release name mismatch",
            entry.description
        );
        assert_eq!(
            release.vsn, entry.release_vsn,
            "{}: release vsn mismatch",
            entry.description
        );
        assert_eq!(
            release.rel.erts_vsn, entry.erts_vsn,
            "{}: erts_vsn mismatch",
            entry.description
        );

        // Application names (BTreeMap is sorted; compare sorted expected list).
        let mut expected_names = entry.app_names.clone();
        expected_names.sort();
        let actual_names: Vec<String> = release
            .applications
            .keys()
            .map(|a| a.as_str().to_owned())
            .collect();
        assert_eq!(
            actual_names, expected_names,
            "{}: application names mismatch",
            entry.description
        );

        // BEAM counts per application. The index supplies exactly one row
        // per expected application; check coverage alongside each count.
        let mut count_apps: Vec<&str> =
            entry.beam_counts.iter().map(|bc| bc.app.as_str()).collect();
        count_apps.sort();
        count_apps.dedup();
        assert_eq!(
            count_apps.len(),
            entry.beam_counts.len(),
            "{}: duplicate BEAM count rows",
            entry.description
        );
        let expected_by_app: Vec<&str> = expected_names.iter().map(String::as_str).collect();
        assert_eq!(
            count_apps, expected_by_app,
            "{}: BEAM count rows must cover each expected application",
            entry.description
        );
        for bc in &entry.beam_counts {
            let app_atom = erly_symbols::Atom::from_utf8(bc.app.as_bytes()).unwrap();
            let dir = release
                .applications
                .get(&app_atom)
                .unwrap_or_else(|| panic!("{}: app {:?} not found", entry.description, bc.app));
            assert_eq!(
                dir.beams.len(),
                bc.count,
                "{}: BEAM count for {:?} expected {} got {}",
                entry.description,
                bc.app,
                bc.count,
                dir.beams.len()
            );
        }

        // Optional field presence.
        assert_eq!(
            release.relup_bytes.is_some(),
            entry.has_relup,
            "{}: relup_bytes presence",
            entry.description
        );
        assert_eq!(
            release.script_bytes.is_some(),
            entry.has_script,
            "{}: script_bytes presence",
            entry.description
        );
        assert_eq!(
            release.boot_bytes.is_some(),
            entry.has_boot,
            "{}: boot_bytes presence",
            entry.description
        );
        assert_eq!(
            release.sys_config_bytes.is_some(),
            entry.has_sys_config,
            "{}: sys_config_bytes presence",
            entry.description
        );
        assert_eq!(
            release.vm_args_bytes.is_some(),
            entry.has_vm_args,
            "{}: vm_args_bytes presence",
            entry.description
        );

        eprintln!(
            "fixture {:?}: ok ({} apps, {} rel apps)",
            entry.description,
            release.applications.len(),
            release.rel.applications.len()
        );
    }
}

#[test]
fn test_minimal_fixture_detailed() {
    let fixtures_dir = fixtures_dir();
    let raw = std::fs::read(fixtures_dir.join("minimal_release.tar")).expect("minimal fixture");
    let dec = decompress_if_gzip(&raw).expect("decompress");
    let rel = from_tarball_bytes(&dec).expect("parse");

    // No optional files.
    assert!(rel.relup_bytes.is_none(), "minimal should have no relup");
    assert!(rel.script_bytes.is_none(), "minimal should have no script");
    assert!(rel.boot_bytes.is_none(), "minimal should have no boot");
    assert!(
        rel.sys_config_bytes.is_none(),
        "minimal should have no sys.config"
    );
    assert!(
        rel.vm_args_bytes.is_none(),
        "minimal should have no vm.args"
    );

    // RelSpec structure.
    assert_eq!(rel.rel.name, "myapp");
    assert_eq!(rel.rel.vsn, "1.0.0");
    assert_eq!(rel.rel.erts_vsn, "14.0");
    assert_eq!(rel.rel.applications.len(), 4);

    // All default start types for 2-tuple forms.
    for app in &rel.rel.applications {
        assert_eq!(
            app.start_type,
            ApplicationStartType::Permanent,
            "minimal: all apps should be Permanent, {} is not",
            app.name.as_str()
        );
    }

    // myapp has two BEAMs.
    let myapp_atom = erly_symbols::Atom::from_utf8(b"myapp").unwrap();
    let myapp_dir = rel.applications.get(&myapp_atom).expect("myapp dir");
    assert_eq!(myapp_dir.beams.len(), 2, "myapp should have 2 beams");
    assert!(
        myapp_dir.app_file_bytes.is_some(),
        "myapp should have .app bytes"
    );
}

#[test]
fn test_comprehensive_fixture_detailed() {
    let fixtures_dir = fixtures_dir();
    let raw = std::fs::read(fixtures_dir.join("comprehensive_release.tar.gz"))
        .expect("comprehensive fixture");
    let dec = decompress_if_gzip(&raw).expect("gzip decompress");
    let rel = from_tarball_bytes(&dec).expect("parse");

    // All optional files present.
    assert!(rel.relup_bytes.is_some(), "comprehensive should have relup");
    assert!(
        rel.script_bytes.is_some(),
        "comprehensive should have script"
    );
    assert!(rel.boot_bytes.is_some(), "comprehensive should have boot");
    assert!(
        rel.sys_config_bytes.is_some(),
        "comprehensive should have sys.config"
    );
    assert!(
        rel.vm_args_bytes.is_some(),
        "comprehensive should have vm.args"
    );

    // Varied start types.
    let sasl_app = rel
        .rel
        .applications
        .iter()
        .find(|a| a.name.as_str() == "sasl")
        .unwrap();
    assert_eq!(
        sasl_app.start_type,
        ApplicationStartType::Transient,
        "sasl should be Transient"
    );

    let mylib_app = rel
        .rel
        .applications
        .iter()
        .find(|a| a.name.as_str() == "mylib")
        .unwrap();
    assert_eq!(
        mylib_app.start_type,
        ApplicationStartType::Temporary,
        "mylib should be Temporary"
    );

    // myapp has included_apps.
    let myapp_rel = rel
        .rel
        .applications
        .iter()
        .find(|a| a.name.as_str() == "myapp")
        .unwrap();
    let myapp_incs = myapp_rel
        .included_apps
        .as_ref()
        .expect("myapp should have included_apps");
    assert_eq!(myapp_incs[0].as_str(), "mylib");

    // myapp has 3 BEAMs and an .appup.
    let myapp_atom = erly_symbols::Atom::from_utf8(b"myapp").unwrap();
    let myapp_dir = rel.applications.get(&myapp_atom).expect("myapp dir");
    assert_eq!(myapp_dir.beams.len(), 3, "myapp should have 3 beams");
    assert!(
        myapp_dir.appup_bytes.is_some(),
        "myapp should have .appup bytes"
    );

    // Mix-style extras land at the release level under their archive paths.
    for extra in ["releases/COOKIE", "releases/start_erl.data"] {
        assert!(
            rel.extras.contains_key(extra),
            "comprehensive should have {extra:?} in extras: {:?}",
            rel.extras.keys().collect::<Vec<_>>()
        );
    }

    // sasl has an .appup file.
    let sasl_atom = erly_symbols::Atom::from_utf8(b"sasl").unwrap();
    let sasl_dir = rel.applications.get(&sasl_atom).expect("sasl dir");
    assert!(
        sasl_dir.appup_bytes.is_some(),
        "sasl should have .appup bytes"
    );

    // kernel has a priv/ extra under its archive path.
    let kernel_atom = erly_symbols::Atom::from_utf8(b"kernel").unwrap();
    let kernel_dir = rel.applications.get(&kernel_atom).expect("kernel dir");
    assert!(
        kernel_dir
            .extras
            .contains_key("lib/kernel-9.0/priv/origin.txt"),
        "kernel priv/origin.txt should be in extras: {:?}",
        kernel_dir.extras.keys().collect::<Vec<_>>()
    );
}

#[test]
fn test_gzip_auto_detection() {
    let fixtures_dir = fixtures_dir();

    // The uncompressed fixture passes through decompress_if_gzip unchanged.
    let raw_tar = std::fs::read(fixtures_dir.join("minimal_release.tar")).expect("minimal");
    assert!(
        !raw_tar.starts_with(b"\x1f\x8b"),
        "minimal_release.tar should not be gzip"
    );
    let dec = decompress_if_gzip(&raw_tar).expect("pass-through");
    assert_eq!(dec, raw_tar, "non-gzip input should be returned unchanged");

    // The gzip fixture is decompressed.
    let raw_gz =
        std::fs::read(fixtures_dir.join("comprehensive_release.tar.gz")).expect("comprehensive");
    assert!(
        raw_gz.starts_with(b"\x1f\x8b"),
        "comprehensive_release.tar.gz should be gzip"
    );
    let dec_gz = decompress_if_gzip(&raw_gz).expect("decompress");
    assert_ne!(
        dec_gz, raw_gz,
        "gzip input should be different after decompression"
    );
    assert!(
        dec_gz.len() > raw_gz.len(),
        "comprehensive_release.tar.gz fixture: decompressed bytes should be \
         larger than the compressed bytes"
    );
}
