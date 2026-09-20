//! Source boundary for universal MagicPayload terminal containment.

use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/rust_source.rs"]
mod rust_source;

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

fn names_direct_magic_payload_authority(source: &str) -> bool {
    rust_source::names_identifier(source, &["MagicPayload", "MagicRef"])
}

#[test]
fn magic_authority_scan_ignores_every_rust_literal_and_comment_form() {
    for (form, inert) in [
        ("line comment", "// MagicRef MagicPayload"),
        (
            "nested block comment",
            "/* MagicRef /* MagicPayload */ MagicRef */",
        ),
        (
            "ordinary string",
            r#"const VALUE: &str = "MagicRef MagicPayload";"#,
        ),
        (
            "byte string",
            r#"const VALUE: &[u8] = b"MagicRef MagicPayload";"#,
        ),
        (
            "C string",
            r#"const VALUE: &CStr = c"MagicRef MagicPayload";"#,
        ),
        (
            "zero-hash raw string",
            r#"const VALUE: &str = r"MagicRef MagicPayload";"#,
        ),
        (
            "hashed raw string",
            r##"const VALUE: &str = r#"MagicRef " MagicPayload"#;"##,
        ),
        (
            "raw byte string",
            r###"const VALUE: &[u8] = br##"MagicRef "# MagicPayload"##;"###,
        ),
        (
            "raw C string",
            r####"const VALUE: &CStr = cr###"MagicRef "## MagicPayload"###;"####,
        ),
        (
            "lifetime",
            "fn value<'MagicRef>(value: &'MagicRef str) -> &'MagicRef str { value }",
        ),
    ] {
        assert!(
            !names_direct_magic_payload_authority(inert),
            "the lexical scan must ignore {form} syntax"
        );
    }

    for authority in [
        "MagicRef",
        "MagicPayload",
        "r#MagicRef",
        "Option<&MagicRef>",
        "use crate::{MagicPayload};",
        "fn value() -> (MagicRef, MagicPayload) { unreachable!() }",
    ] {
        assert!(
            names_direct_magic_payload_authority(authority),
            "the lexical scan must recognize authority in `{authority}`"
        );
    }
}

#[test]
fn magic_payload_owns_the_only_magic_program_terminal_firewall() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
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
    let source_views = sources
        .iter()
        .map(|path| {
            (
                path.clone(),
                rust_source::ProfiledSource::new(
                    fs::read_to_string(path).expect("workspace Rust source"),
                ),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();

    let magic_path = manifest.join("src/magic.rs");
    let magic_view = source_views.get(&magic_path).expect("MagicPayload source");
    let transfer_path = manifest.join("src/transfer.rs");
    let transfer_view = source_views.get(&transfer_path).expect("transfer source");
    let transfer = transfer_view.raw();
    let storage_path = manifest.join("src/execution_word/region_set/storage.rs");
    let storage = source_views
        .get(&storage_path)
        .expect("B5 storage source")
        .raw();
    let lifecycle_path = manifest.join("src/execution_word/fragment_lifecycle.rs");
    let lifecycle = source_views
        .get(&lifecycle_path)
        .expect("Fragment lifecycle source")
        .raw();
    let yielding_destination_path = workspace.join("crates/dreamvm-sched/src/process_kernel.rs");
    let magic_production = magic_view
        .production_if_any(&["MagicPayload", "MagicRef"])
        .expect("MagicPayload source must name its authority");
    let transfer_production = transfer_view
        .production_if_any(&["MagicPayload", "MagicRef"])
        .expect("transfer source must name its Magic payload");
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

    let raw_magic_owners: Vec<_> = sources
        .iter()
        .filter(|path| {
            source_views
                .get(*path)
                .expect("cached Rust source")
                .production_if_any(&[
                    ": Arc<dyn Any + Send + Sync>",
                    ": Option<Arc<dyn Any + Send + Sync>>",
                ])
                .is_some_and(|production| {
                    production.lines().any(|line| {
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
            let source = source_views.get(&path).expect("cached authority source");
            if let Some(production) = source.production_if_any(&["MagicPayload", "MagicRef"]) {
                if path == yielding_destination_path {
                    assert_eq!(
                        production.matches("dreamvm_term::MagicPayload").count(),
                        2,
                        "the yielding destination has exactly one recovery result and one save borrow",
                    );
                    let destination = rust_source::item(
                        production,
                        "impl dreamvm_error::YieldingResumeDestination for RunningYieldingResumeDestination",
                    );
                    assert_eq!(destination.matches("dreamvm_term::MagicPayload").count(), 2);
                    let recover = rust_source::item(&destination, "fn recover_etf_magic(");
                    assert!(recover.contains(
                        ") -> Result<Option<dreamvm_term::MagicPayload>, dreamvm_error::YieldingResumeFailure>"
                    ));
                    assert!(recover.contains(".identity_domain()"));
                    assert_eq!(
                        recover
                            .matches(".recover_magic_reference(reference)")
                            .count(),
                        1
                    );
                    let save = rust_source::item(&destination, "fn save_etf_magic_reference(");
                    assert!(save.contains("payload: &dreamvm_term::MagicPayload"));
                    assert_eq!(
                        save.matches("Ok(payload.save_reference(reference).is_ok())")
                            .count(),
                        1,
                    );
                    assert!(
                        !names_direct_magic_payload_authority(
                            &production.replace("dreamvm_term::MagicPayload", "")
                        ),
                        "the scheduler may name no Magic payload authority outside the typed yielding destination"
                    );
                    continue;
                }
                assert!(
                    !names_direct_magic_payload_authority(production),
                    "{} must not gain Magic payload scanning or rejection policy",
                    path.display()
                );
            }
        }
    }
}
