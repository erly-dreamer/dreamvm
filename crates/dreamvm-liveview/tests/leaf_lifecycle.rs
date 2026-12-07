//! The lifecycle contract against a view served by a hot-reloaded leaf crate.
//! This binary links `dreamvm-liveview` but registers no view of its own.

#![cfg(all(
    unix,
    debug_assertions,
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#![forbid(unsafe_code)]

#[path = "lifecycle/driver.rs"]
mod driver;
#[path = "lifecycle/leaf.rs"]
mod leaf;
#[path = "lifecycle/protocol.rs"]
mod protocol;

use dreamvm::prelude::*;

#[test]
fn leaf_callbacks_await_on_the_phoenix_process() {
    let scratch = tempfile::tempdir().unwrap();
    let leaves = leaf::Leaves::new(scratch.path());
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload()).unwrap();
    let lifecycle = [
        ("lib.rs", "pub mod protocol;\npub mod view;\n"),
        ("protocol.rs", include_str!("lifecycle/protocol.rs")),
        ("view.rs", include_str!("lifecycle/view.rs")),
    ];
    let report = leaves.load("lv_lifecycle", &lifecycle).unwrap();
    assert_eq!(report.changed_liveviews.len(), 1);
    assert_eq!(report.changed_liveviews[0].0, "lifecycle");
    driver::assert_lifecycle(&vm, "leaf", scratch.path());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
