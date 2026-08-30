//! Source guards for the selected owned codec and its first live consumers.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace_root().join(relative)).expect("guarded source")
}

#[test]
fn selected_nif_owns_only_canonical_sources_and_destination_recipes() {
    let source = read("crates/dreamvm-nif/src/selected.rs");
    let recipe = source
        .split("pub struct SelectedEncodeRecipe")
        .nth(1)
        .and_then(|source| source.split("impl std::fmt::Debug").next())
        .expect("selected encode recipe");
    let session = source
        .split("pub struct OwnedDecodeSession")
        .nth(1)
        .and_then(|source| source.split("impl<T: Decode> OwnedDecodeSession").next())
        .expect("selected decode session");

    assert!(source.contains(
        "pub use dreamvm_term::{CanonicalMapBuildBudget, OwnedTerm, Pid, Port, Ref, ResourceRef};"
    ));
    assert!(recipe.contains("owned_roles: Vec<OwnedTerm>"));
    assert!(recipe.contains("plan: PreparedTermBuildPlan"));
    assert!(session.contains("phase: OwnedDecodePhase<T>"));
    assert!(source.contains("cursor: OwnedTermVisitCursor"));
    assert!(source.contains("pub fn into_source(self) -> OwnedTerm"));
    assert!(source.contains("pub fn into_parts(self) -> (Vec<OwnedTerm>, PreparedTermBuildPlan)"));

    for forbidden in [
        "OffHeapTerm",
        "ExecutionWord",
        "TermRef",
        "from_raw",
        "into_raw",
        "DecodeRef",
    ] {
        assert!(
            !source.contains(forbidden),
            "selected NIF authority retains forbidden {forbidden}"
        );
    }
}

#[test]
fn selected_messaging_walks_once_and_selects_same_backing_roles() {
    let delivery = read("crates/dreamvm-messaging/src/selected_delivery.rs");
    let reply = read("crates/dreamvm-messaging/src/selected_reply.rs");
    let kernel = read("crates/dreamvm-messaging/src/selected_kernel.rs");

    assert!(delivery.contains("OwnedDecodeSession"));
    assert!(delivery.contains("OwnedTermRolePath"));
    assert!(delivery.contains("select_same_backing_roles"));
    assert!(delivery.contains("OwnedTermRoleSelectionFailure"));
    assert!(reply.contains("tag: OwnedTerm"));

    for (name, source) in [
        ("delivery", delivery.as_str()),
        ("reply", reply.as_str()),
        ("kernel", kernel.as_str()),
    ] {
        for forbidden in [
            "OffHeapTerm",
            "ExecutionWord",
            "TermRef",
            "from_raw",
            "into_raw",
        ] {
            assert!(
                !source.contains(forbidden),
                "selected messaging {name} retains forbidden {forbidden}"
            );
        }
    }
}

#[test]
fn selected_fiber_channel_uses_owned_resumes_and_encode_recipes() {
    let channel = read("crates/dreamvm-fiber/src/channel.rs");
    let handle = read("crates/dreamvm-fiber/src/handle.rs");
    let selected_cfg = "#[cfg(feature = \"term-heap-kernel-migration\")]";

    assert!(channel.contains(&format!(
        "{selected_cfg}\nuse dreamvm_nif::SelectedEncodeRecipe;"
    )));
    assert!(channel.contains(&format!("{selected_cfg}\nuse dreamvm_term::OwnedTerm;")));
    assert!(channel.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        msg: SelectedEncodeRecipe"
    ));
    assert!(channel.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        reason: SelectedEncodeRecipe"
    ));
    assert!(channel.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        req: SelectedEncodeRecipe"
    ));
    assert!(handle.contains("OwnedDecodeSession::<T>::new(source)"));
    assert!(handle.contains("Desire::DecodeYield"));

    for forbidden in [
        "#[cfg(feature = \"term-heap-kernel-migration\")] OffHeapTerm",
        "#[cfg(feature = \"term-heap-kernel-migration\")] Term",
        "#[cfg(feature = \"term-heap-kernel-migration\")] TermRef",
    ] {
        assert!(
            !channel.contains(forbidden),
            "selected fiber channel contains forbidden field {forbidden}"
        );
    }
}
