//! Source guard for selected `prim_tty` readiness publication.

use std::fs;
use std::path::Path;

#[test]
fn selected_tty_readiness_uses_the_owned_destination_recipe() {
    let source = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("prim_tty.rs"),
    )
    .expect("read prim_tty source");
    let start = source
        .find("fn arm_select_watcher(")
        .expect("readiness watcher must exist");
    let end = source[start..]
        .find("async fn await_readable(")
        .map(|offset| start + offset)
        .expect("watcher boundary must exist");
    let watcher = &source[start..end];

    for required in [
        "OwnedMessageEnvelope::from_recipe(",
        "OwnedMessageBuildRecipe::PrimTtySelect { tty, reader_ref }",
        "StagedToken::Preserve",
        "false,",
    ] {
        assert!(
            watcher.contains(required),
            "selected watcher lost required carrier text: {required}"
        );
    }
    assert!(source.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nuse dreamvm_term::OffHeapTerm;"
    ));
    assert!(!watcher.contains("message: OffHeapTerm"));
}

#[test]
fn selected_exit_reason_records_the_lexical_argument_prerequisite() {
    let docs = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("docs")
            .join("crates")
            .join("dreamvm-bif-erlang.md"),
    )
    .expect("read erlang scope");
    for required in [
        "selected process-pole exit path remains pending at its argument boundary",
        "not admitted by the selected process table",
        "future lexical row must",
        "retain the exact `exit/2` reason",
        "detach it under the caller's complete roots",
        "before installing an opaque `ResidentSignalRoot`",
        "`Term`, `OffHeapTerm`, or an inactive owned-signal precursor",
    ] {
        assert!(
            docs.contains(required),
            "selected exit prerequisite lost its lexical ownership clause: {required}"
        );
    }
}
