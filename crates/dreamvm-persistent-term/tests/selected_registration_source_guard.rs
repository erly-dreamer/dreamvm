//! Selected persistent-term registration authority guard.
//!
//! This test proves that the heap-kernel migration feature reaches every
//! registration dependency and the interpreter consumer. It also verifies
//! that the selected inventory exposes only the resident `NativeCall` and
//! `BifArgs` surface, with no owning `Term` adapter or legacy `BifFn` provider.

use std::fs;
use std::path::PathBuf;

fn crate_file(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("failed to read {}: {error}", path.display());
    })
}

#[test]
fn selected_registration_has_no_owning_term_adapter() {
    let manifest = crate_file("Cargo.toml");
    let dispatch = crate_file("src/dispatch.rs");
    let interp_manifest = crate_file("../dreamvm-interp/Cargo.toml");

    assert!(manifest.contains("dreamvm-bif-traits/term-heap-kernel-migration"));
    assert!(manifest.contains("dreamvm-error/term-heap-kernel-migration"));
    assert!(manifest.contains("dreamvm-term/term-heap-kernel-migration"));
    assert!(interp_manifest.contains("dreamvm-persistent-term/term-heap-kernel-migration"));

    let selected = dispatch
        .split("pub type BifEntry = BifRegistration;")
        .nth(1)
        .expect("selected registration section")
        .split("/// MFA index")
        .next()
        .expect("selected registration boundary");
    assert!(selected.contains("inventory::submit!"));
    assert!(selected.contains("NativeCall<'call>"));
    assert!(selected.contains("BifArgs<'call>"));
    assert!(!selected.contains("args: &[Term]"));
    assert!(!selected.contains("pub use dreamvm_error::BifFn"));
}
