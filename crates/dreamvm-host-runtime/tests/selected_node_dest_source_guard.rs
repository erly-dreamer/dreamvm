//! Source laws for selected semantic `global` and `via` destinations.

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

fn rust_sources_below(root: &Path) -> Vec<PathBuf> {
    fn visit(path: &Path, sources: &mut Vec<PathBuf>) {
        let mut entries = fs::read_dir(path)
            .unwrap_or_else(|error| panic!("failed to list {}: {error}", path.display()))
            .map(|entry| entry.expect("source directory entry").path())
            .collect::<Vec<_>>();
        entries.sort();
        for entry in entries {
            if entry.is_dir() {
                visit(&entry, sources);
            } else if entry.extension().is_some_and(|extension| extension == "rs") {
                sources.push(entry);
            }
        }
    }

    let mut sources = Vec::new();
    visit(root, &mut sources);
    sources
}

fn production_prefix(source: &str) -> &str {
    source
        .split_once("#[cfg(test)]\nmod tests")
        .map_or(source, |(production, _)| production)
}

fn declaration_attributes<'a>(source: &'a str, marker: &str) -> &'a str {
    let declaration = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing declaration {marker:?}"));
    let attributes = source[..declaration]
        .rfind("\n\n")
        .map_or(0, |offset| offset + 2);
    &source[attributes..declaration]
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

fn assert_ordered(source: &str, markers: &[&str]) {
    let mut cursor = 0usize;
    for marker in markers {
        let offset = source[cursor..]
            .find(marker)
            .unwrap_or_else(|| panic!("missing ordered marker {marker:?}"));
        cursor += offset + marker.len();
    }
}

#[test]
fn selected_semantic_document_is_source_free_and_value_canonical() {
    let root = workspace_root();
    let codec_path = root.join("crates/dreamvm-nif/src/selected.rs");
    let codec = read(&codec_path);
    let document_line = codec
        .lines()
        .find(|line| line.contains("pub struct SelectedSemanticTermDocument("))
        .expect("semantic document declaration");
    assert_eq!(
        document_line.trim(),
        "pub struct SelectedSemanticTermDocument(dreamvm_bif_traits::NifCallTermDocument);"
    );

    let equality = item_body(&codec, "impl PartialEq for SelectedSemanticTermDocument");
    let ordering = item_body(&codec, "impl Ord for SelectedSemanticTermDocument");
    let hashing = item_body(
        &codec,
        "impl std::hash::Hash for SelectedSemanticTermDocument",
    );
    let encoding = item_body(&codec, "impl Encode for SelectedSemanticTermDocument");
    assert!(equality.contains("self.0 == other.0"));
    assert!(ordering.contains("self.0.cmp(&other.0)"));
    assert!(hashing.contains("std::hash::Hash::hash(&self.0, state)"));
    assert!(encoding.contains("encode_nif_call_term(&self.0, context)"));

    let projected = item_body(&codec, "fn from_projected(");
    assert!(projected.contains("NifCallTermDocument::Bounded"));
    assert_ordered(
        projected,
        &["let node = document.root();", "Arc::new(document)", "node,"],
    );

    let atom = item_body(&codec, "impl From<Atom> for SelectedSemanticTermDocument");
    assert!(atom.contains("NifCallTermDocument::Atom(atom)"));
    assert!(!codec.contains("impl From<OwnedTerm> for SelectedSemanticTermDocument"));

    for forbidden in [
        "pub struct SelectedSemanticTermDocument(pub ",
        "impl Clone for SelectedSemanticTermDocumentSource",
        "impl Clone for SelectedSemanticTermDocumentSession",
        "impl Copy for SelectedSemanticTermDocumentSource",
        "impl Copy for SelectedSemanticTermDocumentSession",
    ] {
        assert!(!codec.contains(forbidden));
    }
    for declaration in [
        "pub struct SelectedSemanticTermDocumentSource",
        "pub struct SelectedSemanticTermDocumentSession",
        "pub struct SelectedSemanticTermDocumentCapacityFailure",
    ] {
        let attributes = declaration_attributes(&codec, declaration);
        assert!(!attributes.contains("derive(Clone"));
        assert!(!attributes.contains("derive(Copy"));
    }

    let semantic_start = codec
        .find("const SELECTED_SEMANTIC_TERM_DOCUMENT_SLICE_WORK")
        .expect("semantic-document authority start");
    let semantic_end = codec[semantic_start..]
        .find("/// One move-only destination-owned selected encoding.")
        .map(|offset| semantic_start + offset)
        .expect("semantic-document authority end");
    let semantic_authority = &codec[semantic_start..semantic_end];
    for forbidden in [
        "OffHeapTerm",
        "OwnedTerm::from_raw",
        "Term::from_raw",
        ".into_raw(",
        ".view()",
        "ReprView",
        "PreparedTermBuildPlan",
    ] {
        assert!(
            !semantic_authority.contains(forbidden),
            "semantic-document authority retains forbidden raw carrier {forbidden:?}"
        );
    }

    for path in rust_sources_below(&root.join("crates/dreamvm-nif/src")) {
        if path != codec_path {
            assert!(
                !production_prefix(&read(&path)).contains("SelectedSemanticTermDocument"),
                "a second semantic-document authority escaped into {}",
                path.display()
            );
        }
    }
    let node_path = root.join("crates/dreamvm-host-runtime/src/node.rs");
    for path in rust_sources_below(&root.join("crates/dreamvm-host-runtime/src")) {
        if path != node_path {
            assert!(
                !production_prefix(&read(&path)).contains("SelectedSemanticTermDocument"),
                "a host authority outside NodeDest escaped into {}",
                path.display()
            );
        }
    }
}

#[test]
fn selected_document_session_recovers_or_retires_one_exact_source() {
    let codec = read(workspace_root().join("crates/dreamvm-nif/src/selected.rs"));
    let session = item_body(&codec, "impl SelectedSemanticTermDocumentSession");
    assert!(session.contains("NifLoadTermDocumentSession::new(source)"));
    assert!(session.contains("SELECTED_SEMANTIC_TERM_DOCUMENT_SLICE_WORK"));
    assert!(session.contains("SELECTED_SEMANTIC_TERM_DOCUMENT_MAX_WORK"));
    let reserve = item_body(&codec, "pub fn reserve_cursor_capacity(");
    assert_ordered(
        reserve,
        &[
            "let session = self.take_session();",
            "session.reserve_cursor_capacity(required)",
            "Err(failure)",
            "Self::from_session(failure.session, self.work_remaining)",
            "map_semantic_document_capacity_rejection(failure.rejection)",
        ],
    );

    let resume = item_body(
        &codec,
        "pub fn resume(mut self) -> SelectedSemanticTermDocumentProgress",
    );
    assert_ordered(
        resume,
        &[
            "let session = self.take_session();",
            "if self.work_remaining == 0",
            "SelectedSemanticTermDocumentProgress::Failed",
            "SelectedSemanticTermDocumentSource::from_owned(session.into_source())",
            "SelectedSemanticTermDocumentRejection::WorkLimit",
            "NifLoadTermDocumentProgress::Pending",
            "SelectedSemanticTermDocumentProgress::Pending",
            "NifLoadTermDocumentProgress::NeedCapacity",
            "SelectedSemanticTermDocumentProgress::NeedCapacity",
            "NifLoadTermDocumentProgress::Ready",
            "SelectedSemanticTermDocumentSource::from_owned(source)",
            "SelectedSemanticTermDocument::from_projected(document)",
            "NifLoadTermDocumentProgress::Failed",
            "SelectedSemanticTermDocumentSource::from_owned(source)",
            "map_semantic_document_rejection(rejection)",
        ],
    );
    assert!(!session.contains("OwnedTerm::from_raw"));
    assert!(!session.contains("PreparedTermBuildPlan"));

    let retirement = item_body(&codec, "pub fn retire(");
    assert_ordered(
        retirement,
        &[
            "self.take_source()",
            "catch_unwind(AssertUnwindSafe(|| drop(source)))",
            "contain_selected_encode_panic(incident)",
            "SelectedSemanticTermDocumentRetirementIncident",
        ],
    );

    let source_drop = item_body(&codec, "impl Drop for SelectedSemanticTermDocumentSource");
    assert!(source_drop.contains("self.source.take()"));
    assert!(source_drop.contains("catch_unwind(AssertUnwindSafe(|| drop(source)))"));
    assert!(source_drop.contains("contain_selected_encode_panic(incident)"));

    let session_drop = item_body(&codec, "impl Drop for SelectedSemanticTermDocumentSession");
    assert_ordered(
        session_drop,
        &[
            "self.session.take()",
            "SelectedSemanticTermDocumentSource::from_owned",
            "session.into_source()",
        ],
    );

    for (test_name, required) in [
        (
            "fn selected_semantic_document_capacity_failure_recovers_the_exact_source()",
            [
                "reserve_cursor_capacity(usize::MAX)",
                "failure.session.into_source().into_owned()",
                "drive::<Atom>(OwnedDecodeSession::new(source))",
            ],
        ),
        (
            "fn selected_semantic_document_work_limit_recovers_the_exact_source()",
            [
                "NifLoadTermDocumentSession::new(source)",
                "SelectedSemanticTermDocumentRejection::WorkLimit",
                "source.into_owned()",
            ],
        ),
    ] {
        let evidence = item_body(&codec, test_name);
        assert_ordered(evidence, &required);
    }

    let continuation = item_body(&codec, "fn project_semantic_document(");
    assert_ordered(
        continuation,
        &[
            "SelectedSemanticTermDocumentProgress::NeedCapacity",
            "SelectedSemanticTermDocumentCapacityRequest::CursorWork(required)",
            "cursor_reservations = cursor_reservations.saturating_add(1)",
            "session = pending",
            ".reserve_cursor_capacity(required)",
            "SelectedSemanticTermDocumentProgress::Ready",
        ],
    );
}

#[test]
fn node_dest_switches_representation_and_public_constructors_atomically() {
    let node = read(workspace_root().join("crates/dreamvm-host-runtime/src/node.rs"));
    let representation = item_body(&node, "enum NodeDestRepr");
    assert!(representation.contains("Global(OwnedTerm)"));
    assert!(representation.contains("Global(SelectedSemanticTermDocument)"));
    assert!(representation.contains("Via(Atom, OwnedTerm)"));
    assert!(representation.contains("Via(Atom, SelectedSemanticTermDocument)"));

    let default_global = item_body(&node, "pub fn global(name: impl Encode) -> Self");
    assert!(default_global.contains("OwnedTerm::encode_owned(name)"));
    let selected_global = item_body(
        &node,
        "pub fn global(name: impl Into<SelectedSemanticTermDocument>) -> Self",
    );
    assert!(selected_global.contains("NodeDestRepr::Global(name.into())"));
    let default_via = item_body(&node, "pub fn via(module: Atom, name: impl Encode) -> Self");
    assert!(default_via.contains("OwnedTerm::encode_owned(name)"));
    let selected_via = item_body(
        &node,
        "pub fn via(module: Atom, name: impl Into<SelectedSemanticTermDocument>) -> Self",
    );
    assert!(selected_via.contains("NodeDestRepr::Via(module, name.into())"));

    for marker in [
        "pub fn global(name: impl Encode) -> Self",
        "pub fn via(module: Atom, name: impl Encode) -> Self",
        "pub fn as_global(&self) -> Option<&OwnedTerm>",
        "pub fn as_via(&self) -> Option<(&Atom, &OwnedTerm)>",
    ] {
        let offset = node.find(marker).expect("default NodeDest item");
        assert!(
            node[..offset].trim_end().ends_with(
                "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]\n    #[must_use]"
            ) || node[..offset].trim_end().ends_with(
                "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]"
            ),
            "{marker:?} must remain directly default-only"
        );
    }
}

#[test]
fn selected_resolvers_build_route_decode_and_retire_without_raw_terms() {
    let node = read(workspace_root().join("crates/dreamvm-host-runtime/src/node.rs"));
    let async_marker = concat!(
        "async fn resolve_whereis(\n",
        "        &self,\n",
        "        module: Atom,\n",
        "        name: &SelectedSemanticTermDocument,"
    );
    let blocking_marker = concat!(
        "fn resolve_whereis_blocking(\n",
        "        &self,\n",
        "        module: Atom,\n",
        "        name: &SelectedSemanticTermDocument,"
    );
    let asynchronous = item_body(&node, async_marker);
    let blocking = item_body(&node, blocking_marker);
    for resolver in [asynchronous, blocking] {
        assert_ordered(
            resolver,
            &[
                "whereis_name",
                "SelectedEncodeSource::from_owned(name.clone())",
                "selected_resolved_pid(registry, outcome",
            ],
        );
        for forbidden in [
            "into_off_heap",
            "OwnedTerm::from_raw",
            ".view()",
            "ReprView",
        ] {
            assert!(!resolver.contains(forbidden));
        }
    }

    let decode = item_body(&node, "fn selected_resolved_pid(");
    assert!(decode.contains("OwnedDecodeSession::<DreamPid>::new(outcome)"));
    assert!(decode.contains("SELECTED_RESOLVE_PID_SLICE_WORK.min(work_remaining)"));
    assert!(decode.contains("pending.reserve_cursor_capacity(required)"));
    assert!(decode.contains("returned: failure.session.into_source()"));
    assert!(decode.contains("OwnedDecodeRejection::Typed(_)"));
    assert!(decode.contains("returned: source"));
    assert_ordered(
        decode,
        &[
            "SelectedSemanticTermDocumentSource::from_owned(source)",
            ".retire()",
            "pid_to_send_dest(value, identity_domain)",
        ],
    );
    assert!(!decode.contains("into_raw"));
    assert!(!decode.contains("from_raw"));
}

#[test]
fn selected_behavior_uses_atom_convenience_without_facade_forwarding() {
    let root = workspace_root();
    let behavior = read(root.join("crates/dreamvm-host-runtime/tests/selected_node_dest.rs"));
    let facade = read(root.join("crates/dreamvm-native/src/lib.rs"));

    let destinations = item_body(&behavior, "fn atom_names_are_source_free_value_keys()");
    assert_ordered(
        destinations,
        &[
            "SelectedSemanticTermDocument::from(name.clone())",
            "NodeDest::global(document.clone())",
            "NodeDest::via(Atom::known(\"selected_registry\"), document)",
            "NodeDest::global(name.clone())",
            "NodeDest::via(Atom::known(\"selected_registry\"), name)",
        ],
    );
    assert!(!facade.contains("SelectedSemanticTermDocument"));
}
