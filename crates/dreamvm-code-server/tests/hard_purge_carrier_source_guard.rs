//! Source boundary for default and selected hard-purge signal ownership.

use std::fs;
use std::path::Path;

fn read(workspace: &Path, relative: &str) -> String {
    fs::read_to_string(workspace.join(relative)).expect("guarded source")
}

fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).expect("guarded function signature");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded function body");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open + 1..open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("balanced guarded function body");
}

#[test]
fn hard_purge_delivery_uses_only_the_owner_for_each_term_configuration() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let registry = read(workspace, "crates/dreamvm-code-server/src/registry.rs");
    let facade = read(workspace, "crates/dreamvm-code-server/src/lib.rs");
    let manifest = read(workspace, "crates/dreamvm-code-server/Cargo.toml");
    let interp_manifest = read(workspace, "crates/dreamvm-interp/Cargo.toml");

    let signature =
        "pub fn kill_pids_in_old(processes: &mut ProcessTable, pids_in_old: &[dreamvm_term::Pid])";
    let declaration = registry.find(signature).expect("legacy purge helper");
    let prefix = &registry[..declaration];
    assert!(prefix.ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n"));

    let body = function_body(&registry, signature);
    for required in [
        "reason: OffHeapTerm::detach(&kill_term)",
        "processes.try_route_cross_sched(routed)",
        "reason: ExitReason::Kill",
        "proc.push_signal(signal)",
    ] {
        assert!(
            body.contains(required),
            "missing default purge route: {required}"
        );
    }
    assert!(!body.contains("OwnedTerm"));

    assert!(facade.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub use registry::kill_pids_in_old;"
    ));
    for forwarded in [
        "dreamvm-process/term-heap-kernel-migration",
        "dreamvm-persistent-term/term-heap-kernel-migration",
        "dreamvm-resources/term-heap-kernel-migration",
        "dreamvm-term/term-heap-kernel-migration",
    ] {
        assert!(
            manifest.contains(forwarded),
            "selected code-server omits carrier owner {forwarded}"
        );
    }
    assert!(
        interp_manifest.contains("dreamvm-code-server/term-heap-kernel-migration"),
        "selected interpreter omits the code-server carrier boundary"
    );
}
