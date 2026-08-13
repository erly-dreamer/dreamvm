//! Source boundary for universal MagicPayload terminal containment.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_sources(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_sources(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            output.push(path);
        }
    }
}

fn production_prefix(source: &str) -> &str {
    source
        .find("#[cfg(test)]\nmod ")
        .map_or(source, |boundary| &source[..boundary])
}

#[test]
fn magic_payload_owns_the_only_magic_program_terminal_firewall() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let magic = fs::read_to_string(manifest.join("src/magic.rs")).expect("MagicPayload source");
    let transfer = fs::read_to_string(manifest.join("src/transfer.rs")).expect("transfer source");
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let magic_production = production_prefix(&magic);
    let transfer_production = production_prefix(&transfer);
    let payload_struct = magic_production
        .split_once("pub struct MagicPayload {")
        .map(|(_, tail)| {
            tail.split_once("\n}\n\nimpl Clone for MagicPayload")
                .expect("MagicPayload structure end")
                .0
        })
        .expect("MagicPayload structure");
    let payload_drop = magic_production
        .split_once("impl Drop for MagicPayload {")
        .map(|(_, tail)| {
            tail.split_once("\n}\n\nimpl fmt::Debug for MagicPayload")
                .expect("MagicPayload Drop end")
                .0
        })
        .expect("MagicPayload Drop");
    let payload_clone = magic_production
        .split_once("impl Clone for MagicPayload {")
        .map(|(_, tail)| {
            tail.split_once("\n}\n\nimpl MagicPayload")
                .expect("MagicPayload Clone end")
                .0
        })
        .expect("MagicPayload Clone");

    for required in [
        "impl Clone for MagicPayload",
        "fn opaque(&self) -> &Arc<dyn Any + Send + Sync>",
        "pub fn downcast_arc<T: Any + Send + Sync>",
    ] {
        assert!(
            magic_production.contains(required),
            "the central MagicPayload firewall must retain {required}"
        );
    }
    assert!(payload_struct.contains("\n    opaque: Option<Arc<dyn Any + Send + Sync>>,"));
    assert!(!payload_struct.contains("pub opaque:"));
    assert!(!payload_struct.contains("pub(crate) opaque:"));
    assert_eq!(
        magic_production
            .matches("impl Clone for MagicPayload")
            .count(),
        1
    );
    assert_eq!(
        magic_production
            .matches("impl Drop for MagicPayload")
            .count(),
        1
    );
    assert!(payload_clone.contains("opaque: Some(Arc::clone(self.opaque()))"));
    for required in [
        "let Some(opaque) = self.opaque.take() else",
        "std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(opaque)))",
        "core::mem::forget(panic_payload);",
    ] {
        assert!(
            payload_drop.contains(required),
            "the central MagicPayload Drop must retain {required}"
        );
    }
    assert_eq!(
        payload_drop.matches("std::panic::catch_unwind(").count(),
        1,
        "one central MagicPayload Drop owns program-destructor containment"
    );
    assert_eq!(
        payload_drop.matches("core::mem::forget(").count(),
        1,
        "one central MagicPayload Drop forgets the caught panic payload"
    );
    assert!(!magic_production.contains("unsafe {"));
    assert!(!magic_production.contains("AtomicUsize"));
    assert!(!magic_production.contains("pub enum MagicPayload"));

    assert!(
        !transfer.contains("struct ContainedMagicPayload"),
        "transfer must rely on the central payload firewall"
    );
    assert!(
        transfer_production.contains("payload: MagicPayload,"),
        "the exact transfer census retains the complete payload shell directly"
    );
    assert!(
        !storage.contains("contained_magic_ref_retirement_incidents"),
        "B5 must not expose a second Magic-only incident channel"
    );
    assert!(
        !storage.contains("impl Drop for ContainedMagicRefDescriptor"),
        "the B5 move-only shell must not duplicate central containment"
    );
    assert!(
        !lifecycle.contains("impl Drop for ContainedFragmentMagicOwner"),
        "the Fragment test source shell must not duplicate central containment"
    );
    assert!(
        lifecycle.contains("impl Drop for ContainedFragmentLeaseOwner"),
        "the generic Fragment carrier keeps its non-Magic terminal boundary"
    );
    assert!(
        storage.contains("draft_descriptor_retirement_incidents"),
        "generic injected B5 descriptor incidents remain observable"
    );
    assert!(
        storage.contains("contained_resource_retirement_incidents"),
        "Resource-specific terminal evidence remains independent"
    );

    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let root = entry.expect("crate entry").path().join("src");
        if root.is_dir() {
            rust_sources(&root, &mut sources);
        }
    }
    let raw_magic_owners: Vec<_> = sources
        .iter()
        .filter(|path| {
            fs::read_to_string(path).is_ok_and(|source| {
                production_prefix(&source).lines().any(|line| {
                    let code = line.trim();
                    !code.starts_with("//")
                        && code.contains(":")
                        && (code.contains(": Arc<dyn Any + Send + Sync>")
                            || code.contains(": Option<Arc<dyn Any + Send + Sync>>"))
                        && code.ends_with(',')
                })
            })
        })
        .collect();
    assert_eq!(
        raw_magic_owners,
        vec![&manifest.join("src/magic.rs")],
        "only MagicPayload may store a raw opaque-program Arc field"
    );

    for crate_name in [
        "dreamvm-code-server",
        "dreamvm-code-server-cluster",
        "dreamvm-loader",
        "dreamvm-sched",
        "dreamvm-interp",
        "dreamvm-process",
        "dreamvm-node",
        "dreamvm-node-substrate",
        "dreamvm-host-runtime",
        "dreamvm-native",
        "dreamvm-native-code",
        "dreamvm-native-statepoint",
        "dreamvm-jit-cranelift",
        "dreamvm",
    ] {
        let source_root = workspace.join("crates").join(crate_name).join("src");
        assert!(source_root.is_dir(), "{crate_name} source root must exist");
        let mut authority_sources = Vec::new();
        rust_sources(&source_root, &mut authority_sources);
        for path in authority_sources {
            let source = fs::read_to_string(&path).expect("authority source");
            let production = production_prefix(&source);
            assert!(
                !production.contains("MagicPayload") && !production.contains("MagicRef"),
                "{} must not gain Magic payload scanning or rejection policy",
                path.display()
            );
        }
    }
}
