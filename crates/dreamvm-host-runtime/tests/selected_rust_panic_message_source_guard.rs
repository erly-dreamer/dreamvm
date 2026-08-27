//! Exact source contract for the selected supervised panic DTO.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("the guarded source must be readable")
}

#[test]
fn watcher_bridge_carries_only_the_sealed_bounded_dto() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let resources = read(manifest.join("../dreamvm-resources/src/native_panic.rs"));
    let message = resources
        .split_once("pub struct RustPanicMessage")
        .expect("the sealed panic DTO remains present")
        .1
        .split_once("pub struct RustPanicMessageSnapshotError")
        .expect("the DTO precedes its snapshot failure")
        .0;
    assert!(message.contains("text: Arc<str>"));

    let substrate = read(manifest.join("../dreamvm-node-substrate/src/host_op.rs"));
    let selected = substrate
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n        message:")
        .expect("the selected panic field remains feature-bound")
        .1
        .split_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("the selected field precedes default compatibility")
        .0;

    let watcher = read(manifest.join("src/supervise.rs"));
    let bridge = watcher
        .split_once(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn supervised_panic_outcome(",
        )
        .expect("the selected bridge remains present")
        .1
        .split_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("the selected bridge precedes default compatibility")
        .0;
    assert!(selected.contains("RustPanicMessage"));
    assert!(bridge.contains("RustPanicMessage"));
    assert!(bridge.contains("SupervisedHostTaskOutcome::Panicked { message }"));

    for (name, source) in [("selected outcome", selected), ("watcher bridge", bridge)] {
        for forbidden in ["String", "Term", "OffHeapTerm", "OwnedTerm"] {
            assert!(!source.contains(forbidden), "{name} contains `{forbidden}`");
        }
    }

    for path in [
        "../../docs/crates/dreamvm-resources.md",
        "../../docs/crates/dreamvm-node-substrate.md",
        "../../docs/crates/dreamvm-host-runtime.md",
    ] {
        assert!(
            read(manifest.join(path)).contains("RustPanicMessage"),
            "{path} must name the sealed DTO"
        );
    }
}
