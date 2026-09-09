//! Source laws for selected process-handle encoding.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-host-runtime remains below <workspace>/crates")
        .to_path_buf()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn item_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker {marker:?}"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("source marker {marker:?} has no body"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().copied().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("source marker {marker:?} is unbalanced"));
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("source marker {marker:?} has an unterminated body")
}

fn assert_immediately_default_only(source: &str, marker: &str) {
    let offset = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing default-only marker {marker:?}"));
    assert!(
        source[..offset]
            .trim_end()
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "{marker:?} must remain immediately default-only"
    );
}

#[test]
fn selected_handles_encode_only_their_canonical_pid_identity() {
    let node = read(workspace_root().join("crates/dreamvm-host-runtime/src/node.rs"));
    assert_eq!(node.matches("impl Encode for ProcessHandle").count(), 2);
    assert_eq!(node.matches("impl Encode for SupervisorHandle").count(), 2);

    let process = item_body(
        &node,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl Encode for ProcessHandle",
    );
    assert!(process.contains("self.identity.encode_selected(context)"));
    assert!(!process.contains("selected_owned_role_count"));

    let supervisor = item_body(
        &node,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl Encode for SupervisorHandle",
    );
    assert!(supervisor.contains("self.process.encode_selected(context)"));
    assert!(!supervisor.contains("selected_owned_role_count"));

    for (name, implementation) in [("process", process), ("supervisor", supervisor)] {
        for forbidden in [
            "Term::",
            "TermBuilder",
            "TermRef",
            "OffHeapTerm",
            "OwnedTerm",
            "from_raw",
            "into_raw",
            "detach(",
            "link_witness",
            ".control",
            ".node",
            ".clone()",
        ] {
            assert!(
                !implementation.contains(forbidden),
                "selected {name} handle encoding retained {forbidden}"
            );
        }
    }

    let codec = read(workspace_root().join("crates/dreamvm-nif/src/selected.rs"));
    let pid = item_body(&codec, "impl Encode for Pid");
    assert!(pid.contains("context.pid(self.clone())"));
    assert!(
        !pid.contains("selected_owned_role_count"),
        "the canonical pid encoder must keep the zero-role default"
    );
}

#[test]
fn default_handle_encoder_and_legacy_imports_remain_default_only() {
    let node = read(workspace_root().join("crates/dreamvm-host-runtime/src/node.rs"));
    for marker in [
        "use dreamvm_nif::{TermBuilder, TermRef, encode_owned_to_term};",
        "impl Encode for SupervisorHandle {\n    fn encode(&self, builder: &mut TermBuilder) {\n        self.process.encode(builder);\n    }\n}",
        "impl Encode for ProcessHandle {\n    fn encode(&self, builder: &mut TermBuilder) {\n        self.identity.encode(builder);\n    }\n}",
    ] {
        assert_immediately_default_only(&node, marker);
    }
    assert!(node.contains(concat!(
        "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]\n",
        "use dreamvm_nif::encode_to_term;"
    )));

    let shared_import = "use dreamvm_nif::{BeamException, ConvError, Decode, Encode, OwnedTerm};";
    assert!(node.contains(shared_import));
    let selected_process = item_body(
        &node,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl Encode for ProcessHandle",
    );
    let selected_supervisor = item_body(
        &node,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl Encode for SupervisorHandle",
    );
    assert!(!selected_process.contains("fn encode("));
    assert!(!selected_supervisor.contains("fn encode("));
}

#[test]
fn process_handle_fixture_covers_both_provider_contracts() {
    let fixture = read(
        workspace_root().join("crates/dreamvm-host-runtime/tests/process_handle_isolation.rs"),
    );
    assert!(fixture.contains("dreamvm_nif::encode_to_term(&process_a)"));
    assert!(fixture.contains("dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(&process_a)"));
    assert!(fixture.contains("dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(&supervisor)"));
    assert_eq!(
        fixture
            .matches("a pid identity must not introduce an owned graph role")
            .count(),
        1
    );
    assert_eq!(
        fixture
            .matches("supervisor control authority must not enter the encoded value")
            .count(),
        1
    );
}
