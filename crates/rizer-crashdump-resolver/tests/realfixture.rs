//! Real-fixture tests for rizer-crashdump-resolver.
//!
//! Loads each committed crash dump fixture, materialises all term sections
//! via `load_all_terms`, builds a `HeapResolver`, walks every reachable
//! pointer source (proc_heap entries, proc_dictionary, proc_messages,
//! persistent_terms, and literal area), and asserts on a committed
//! `resolver_expected.toml` digest. See the crate scope doc for the
//! rationale.

use rizer_crashdump::from_bytes;
use rizer_crashdump_resolver::{HeapResolver, ResolvedTerm};
use serde::Deserialize;
use std::collections::HashMap;

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("rizer-crashdump/tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

fn read_expected_toml() -> HashMap<String, FixtureDigest> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/resolver_expected.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read resolver_expected.toml: {e}"));
    toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse resolver_expected.toml: {e}"))
}

#[derive(Debug, Deserialize)]
struct FixtureDigest {
    resolved: u64,
    #[serde(default)]
    nonexisting_binary: u64,
    #[serde(default)]
    incomplete_heap: u64,
    cycle: u64,
    depth_cut: u64,
    #[serde(default)]
    truncated: u64,
}

/// Counts of resolved / marker / cycle / depth_cut / truncated variants
/// encountered when walking all reachable pointers in a dump.
#[derive(Debug, Default)]
struct ResolveCounts {
    resolved: u64,
    nonexisting_binary: u64,
    incomplete_heap: u64,
    cycle: u64,
    depth_cut: u64,
    truncated: u64,
}

fn count_result(result: &ResolvedTerm, counts: &mut ResolveCounts) {
    match result {
        ResolvedTerm::NonexistingBinary { .. } => counts.nonexisting_binary += 1,
        ResolvedTerm::IncompleteHeap { .. } => counts.incomplete_heap += 1,
        ResolvedTerm::Cycle { .. } => counts.cycle += 1,
        ResolvedTerm::DepthCut { .. } => counts.depth_cut += 1,
        ResolvedTerm::Truncated { .. } => counts.truncated += 1,
        // Any other variant counts as resolved (markers are typed
        // and are handled above; everything else is a materialised value).
        _ => counts.resolved += 1,
    }
}

/// Walk all reachable heap pointer sources in the dump, resolve each, and
/// accumulate counts. The sources are:
///   - Every heap entry in every process heap and the literal area
///     (these are the address-keyed entries the resolver was built from).
///   - Every entry in proc_dictionaries, proc_messages, and persistent_terms
///     (these are inline TermValue entries that may contain HeapPointers).
fn walk_all_pointers(bytes: &[u8]) -> ResolveCounts {
    let mut cd = from_bytes(bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);
    let mut counts = ResolveCounts::default();

    // Walk every registered address (proc_heap + literal area).
    // Use resolve_at so each call gets a fresh visited set.
    for (addr, _owner) in resolver.iter_addresses() {
        let result = resolver.resolve_at(addr);
        count_result(&result, &mut counts);
    }

    // Walk the inline TermValue sources the scope-doc walker is documented
    // to cover: proc_dictionaries, proc_messages, persistent_terms. Each
    // TermValue may contain HeapPointer entries that drive resolver paths
    // distinct from the address-keyed walk above.
    for pd in &cd.proc_dictionaries {
        for entry in &pd.entries {
            count_result(&resolver.resolve(entry), &mut counts);
        }
    }
    for pm in &cd.proc_messages_list {
        for msg in &pm.messages {
            count_result(&resolver.resolve(msg), &mut counts);
        }
    }
    for pt in &cd.persistent_terms {
        count_result(&resolver.resolve(&pt.key), &mut counts);
        count_result(&resolver.resolve(&pt.value), &mut counts);
    }

    counts
}

fn run_fixture_test(name: &str, expected: &FixtureDigest) {
    let bytes = read_fixture(name);
    let counts = walk_all_pointers(&bytes);

    assert_eq!(
        counts.resolved, expected.resolved,
        "{name}: resolved count mismatch (got {}, expected {})",
        counts.resolved, expected.resolved
    );
    assert_eq!(
        counts.nonexisting_binary, expected.nonexisting_binary,
        "{name}: nonexisting_binary count mismatch (got {}, expected {})",
        counts.nonexisting_binary, expected.nonexisting_binary
    );
    assert_eq!(
        counts.incomplete_heap, expected.incomplete_heap,
        "{name}: incomplete_heap count mismatch (got {}, expected {})",
        counts.incomplete_heap, expected.incomplete_heap
    );
    assert_eq!(
        counts.cycle, expected.cycle,
        "{name}: cycle count mismatch (got {}, expected {})",
        counts.cycle, expected.cycle
    );
    assert_eq!(
        counts.depth_cut, expected.depth_cut,
        "{name}: depth_cut count mismatch (got {}, expected {})",
        counts.depth_cut, expected.depth_cut
    );
    assert_eq!(
        counts.truncated, expected.truncated,
        "{name}: truncated count mismatch (got {}, expected {})",
        counts.truncated, expected.truncated
    );
}

#[test]
fn minimal_dump_resolver_digest() {
    let expected = read_expected_toml();
    run_fixture_test(
        "minimal.dump",
        expected
            .get("minimal")
            .expect("resolver_expected.toml should have [minimal] section"),
    );
}

#[test]
fn with_distribution_dump_resolver_digest() {
    let expected = read_expected_toml();
    run_fixture_test(
        "with-distribution.dump",
        expected
            .get("with_distribution")
            .expect("resolver_expected.toml should have [with_distribution] section"),
    );
}

#[test]
fn with_many_processes_dump_resolver_digest() {
    let expected = read_expected_toml();
    run_fixture_test(
        "with-many-processes.dump",
        expected
            .get("with_many_processes")
            .expect("resolver_expected.toml should have [with_many_processes] section"),
    );
}
