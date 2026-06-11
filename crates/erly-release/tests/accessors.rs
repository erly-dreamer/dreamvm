//! Typed-accessor round-trip tests.
//!
//! Walks the committed fixture tarballs and parses the boot-script (`.boot`
//! ETF and `.script` source), `relup`, and `.app` byte slices through the
//! typed accessors that compose the ready sibling parsers (`erly-boot-script`,
//! `erly-relup`, `erly-app-resource`).
//!
//! The comprehensive fixture ships all four artefacts; the minimal fixture
//! ships none of the release-level ones, exercising the `None` arms.

use erly_release::{decompress_if_gzip, from_tarball_bytes};
use erly_symbols::Atom;

fn fixtures_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn read_fixture(name: &str) -> Vec<u8> {
    let path = fixtures_dir().join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("cannot read {path:?}: {e}"))
}

// ---------------------------------------------------------------------------
// Comprehensive fixture: every accessor resolves to a typed value.
// ---------------------------------------------------------------------------

#[test]
fn test_boot_accessor_parses_etf() {
    let raw = read_fixture("comprehensive_release.tar.gz");
    let bytes = decompress_if_gzip(&raw).expect("decompress");
    let release = from_tarball_bytes(&bytes).expect("walk");

    let boot = release
        .boot()
        .expect("comprehensive fixture has a .boot entry")
        .expect("`.boot` ETF parses into a BootScript");
    assert_eq!(boot.name, "myapp");
    assert_eq!(boot.vsn, "2.0.0");
    assert!(boot.instructions.is_empty());
}

#[test]
fn test_script_accessor_parses_source_text() {
    let raw = read_fixture("comprehensive_release.tar.gz");
    let bytes = decompress_if_gzip(&raw).expect("decompress");
    let release = from_tarball_bytes(&bytes).expect("walk");

    let script = release
        .script()
        .expect("comprehensive fixture has a .script entry")
        .expect("`.script` source text parses into a BootScript");
    assert_eq!(script.name, "myapp");
    assert_eq!(script.vsn, "2.0.0");
    assert!(script.instructions.is_empty());

    // `.script` is the source-text twin of `.boot`; both decode to the same
    // BootScript value.
    let boot = release.boot().unwrap().unwrap();
    assert_eq!(script, boot);
}

#[test]
fn test_relup_accessor_parses_source_text() {
    let raw = read_fixture("comprehensive_release.tar.gz");
    let bytes = decompress_if_gzip(&raw).expect("decompress");
    let release = from_tarball_bytes(&bytes).expect("walk");

    let relup = release
        .relup()
        .expect("comprehensive fixture has a relup entry")
        .expect("relup source text parses into a Relup");
    assert_eq!(relup.current_vsn.0, "2.0.0");
    assert_eq!(relup.upgrades.len(), 1);
    assert_eq!(relup.upgrades[0].from_or_to.0, "1.0.0");
    assert_eq!(relup.downgrades.len(), 1);
    assert_eq!(relup.downgrades[0].from_or_to.0, "1.0.0");
}

#[test]
fn test_app_accessor_parses_source_text() {
    let raw = read_fixture("comprehensive_release.tar.gz");
    let bytes = decompress_if_gzip(&raw).expect("decompress");
    let release = from_tarball_bytes(&bytes).expect("walk");

    let myapp_atom = Atom::from_utf8(b"myapp").unwrap();
    let dir = release
        .applications
        .get(&myapp_atom)
        .expect("myapp application present");

    let app = dir
        .app()
        .expect("myapp ships an .app file")
        .expect("`.app` source text parses into an App");
    assert_eq!(app.name.as_str(), "myapp");
    assert_eq!(
        app.modules.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        vec!["myapp", "myapp_server", "myapp_sup"]
    );
}

// ---------------------------------------------------------------------------
// Minimal fixture: release-level accessors are absent -> None.
// ---------------------------------------------------------------------------

#[test]
fn test_absent_release_accessors_are_none() {
    let bytes = read_fixture("minimal_release.tar");
    let release = from_tarball_bytes(&bytes).expect("walk");

    assert!(release.boot().is_none(), "minimal fixture has no .boot");
    assert!(release.script().is_none(), "minimal fixture has no .script");
    assert!(release.relup().is_none(), "minimal fixture has no relup");
}

/// Every application in the minimal fixture ships a `.app` file, so the
/// per-application accessor resolves to a parsed `App`.
#[test]
fn test_minimal_app_accessor_parses() {
    let bytes = read_fixture("minimal_release.tar");
    let release = from_tarball_bytes(&bytes).expect("walk");

    let kernel_atom = Atom::from_utf8(b"kernel").unwrap();
    let dir = release
        .applications
        .get(&kernel_atom)
        .expect("kernel present");
    let app = dir
        .app()
        .expect("kernel ships an .app file")
        .expect("kernel .app parses");
    assert_eq!(app.name.as_str(), "kernel");
}

// ---------------------------------------------------------------------------
// Parse-failure surface: malformed bytes surface as a typed ReleaseError.
// ---------------------------------------------------------------------------

#[test]
fn test_boot_accessor_surfaces_typed_parse_error() {
    use erly_release::ReleaseError;

    // Hand-build a tarball whose start.boot is not valid ETF.
    let mut builder = tar::Builder::new(Vec::new());
    let rel = b"{release, {\"myapp\", \"1.0.0\"}, {erts, \"14.0\"}, \
        [{kernel, \"9.0\"}, {stdlib, \"5.0\"}]}.\n";
    add(&mut builder, "releases/1.0.0/myapp.rel", rel);
    add(&mut builder, "releases/1.0.0/start.boot", b"not valid etf");
    let tar = builder.into_inner().expect("tar build");

    let release = from_tarball_bytes(&tar).expect("walk");
    let err = release
        .boot()
        .expect("a .boot entry is present")
        .expect_err("garbage bytes must not parse as a BootScript");
    assert!(matches!(err, ReleaseError::BootScript { .. }));
}

fn add(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, path, data)
        .expect("append");
}
