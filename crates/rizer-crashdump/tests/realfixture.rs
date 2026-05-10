//! Real-fixture tests for rizer-crashdump.
//!
//! Each test reads one of the committed crash dump fixtures and asserts
//! shape invariants. These tests exercise the parser against real OTP output.

use rizer_crashdump::from_bytes;

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

// ===========================================================================
// minimal.dump
// ===========================================================================

#[test]
fn minimal_dump_parses_without_error() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse without error");
    assert_eq!(cd.header.slogan, "test crash", "slogan mismatch");
    assert!(
        cd.header.system_version.contains("OTP"),
        "system_version should mention OTP"
    );
    assert!(cd.header.atom_count > 0, "atom_count should be positive");
    assert!(
        !cd.header.triggering_thread.is_empty(),
        "triggering_thread should be non-empty"
    );
    assert!(!cd.header.created.is_empty(), "created should be non-empty");
}

#[test]
fn minimal_dump_not_truncated() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(!cd.is_truncated(), "minimal.dump should have =end marker");
}

#[test]
fn minimal_dump_has_processes() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.processes.processes.is_empty(),
        "minimal.dump should have at least one process"
    );
}

#[test]
fn minimal_dump_has_atoms() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(!cd.atoms.atoms.is_empty(), "minimal.dump should have atoms");
}

#[test]
fn minimal_dump_memory_total_is_positive() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        cd.memory.total.unwrap_or(0) > 0,
        "memory.total should be positive"
    );
}

#[test]
fn minimal_dump_no_distribution() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        cd.distribution.no_distribution,
        "minimal.dump should have =no_distribution"
    );
    assert!(cd.distribution.visible_nodes.is_empty());
    assert!(cd.distribution.hidden_nodes.is_empty());
}

#[test]
fn minimal_dump_has_taints_field() {
    // OTP 26+ always emits a Taints: line. The fixture's line is empty
    // (no NIFs / drivers with native code), so we expect Some("") not None.
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert_eq!(
        cd.header.taints.as_deref(),
        Some(""),
        "minimal.dump should expose the empty Taints line as Some(\"\")"
    );
}

#[test]
fn minimal_dump_has_schedulers() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.schedulers.is_empty(),
        "minimal.dump should have at least one scheduler"
    );
    let first = &cd.schedulers[0];
    // OTP fixture: scheduler 1 was running when the dump was taken
    // (Current Process Program counter: erts_internal:gc/...).
    let any_running = cd.schedulers.iter().any(|s| s.current_process.is_some());
    assert!(any_running, "at least one scheduler should be running");
    let _ = first;
}

#[test]
fn minimal_dump_has_allocators() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.allocators.is_empty(),
        "minimal.dump should have allocator sections"
    );
    let sys = cd.allocators.iter().find(|a| a.name == "sys_alloc");
    assert!(sys.is_some(), "expected sys_alloc allocator");
    let sys = sys.unwrap();
    assert!(
        !sys.options.is_empty(),
        "sys_alloc should have option lines"
    );
}

#[test]
fn minimal_dump_has_funs() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.funs.is_empty(),
        "minimal.dump should have =fun sections"
    );
    // At least one fun should have a module set.
    let with_module = cd.funs.iter().filter(|f| f.module.is_some()).count();
    assert!(with_module > 0, "at least one fun should have a module");
}

#[test]
fn minimal_dump_has_proc_stacks() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.stacks.is_empty(),
        "minimal.dump should have proc_stack sections"
    );
    // At least one stack should have a frame with an MFA extracted.
    let with_mfa = cd
        .stacks
        .iter()
        .flat_map(|s| s.frames.iter())
        .any(|f| f.mfa.is_some());
    assert!(with_mfa, "at least one stack frame should have an MFA");
}

#[test]
fn minimal_dump_processes_have_extra_fields() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    // At least one process should expose Memory bytes and a program counter.
    let with_memory = cd
        .processes
        .processes
        .iter()
        .filter(|p| p.memory_bytes.is_some())
        .count();
    let with_pc = cd
        .processes
        .processes
        .iter()
        .filter(|p| p.program_counter.is_some())
        .count();
    assert!(
        with_memory > 0,
        "at least one process should have memory_bytes parsed"
    );
    assert!(
        with_pc > 0,
        "at least one process should have program_counter parsed"
    );
}

#[test]
fn minimal_dump_has_proc_heaps_with_entries() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.proc_heaps.is_empty(),
        "minimal.dump should have proc_heap sections"
    );
    let with_entries = cd
        .proc_heaps
        .iter()
        .filter(|h| !h.entries.is_empty())
        .count();
    assert!(
        with_entries > 0,
        "at least one proc_heap should have entries"
    );
}

#[test]
fn minimal_dump_has_literals() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    let lit = cd.literals.expect("minimal.dump should have literals");
    assert!(!lit.entries.is_empty(), "literals should have entries");
}

#[test]
fn minimal_dump_has_binaries() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.binaries.is_empty(),
        "minimal.dump should have binary sections"
    );
    let first = &cd.binaries[0];
    // Decoded data should match the size header (assertion catches a
    // base64-decode regression).
    assert_eq!(
        first.data.len() as u64,
        first.size,
        "binary decoded size mismatch"
    );
}

#[test]
fn minimal_dump_has_persistent_terms() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        !cd.persistent_terms.is_empty(),
        "minimal.dump should have persistent term entries"
    );
}

#[test]
fn minimal_dump_section_index_has_all_sections() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    let tags: std::collections::HashSet<&str> =
        cd.sections.sections.iter().map(|s| s.tag).collect();
    assert!(tags.contains("erl_crash_dump"));
    assert!(tags.contains("atoms"));
    assert!(tags.contains("memory"));
}

// ===========================================================================
// with-many-processes.dump
// ===========================================================================

#[test]
fn many_processes_dump_has_over_1000_processes() {
    let bytes = read_fixture("with-many-processes.dump");
    let cd = from_bytes(&bytes).expect("with-many-processes.dump should parse");
    assert!(
        cd.processes.processes.len() > 1000,
        "expected > 1000 processes, got {}",
        cd.processes.processes.len()
    );
}

#[test]
fn many_processes_dump_slogan() {
    let bytes = read_fixture("with-many-processes.dump");
    let cd = from_bytes(&bytes).expect("with-many-processes.dump should parse");
    assert_eq!(cd.header.slogan, "many processes");
}

// ===========================================================================
// with-distribution.dump (hand-crafted)
// ===========================================================================

#[test]
fn distribution_dump_visible_nodes() {
    let bytes = read_fixture("with-distribution.dump");
    let cd = from_bytes(&bytes).expect("with-distribution.dump should parse");
    assert!(
        !cd.distribution.no_distribution,
        "with-distribution.dump should NOT have =no_distribution"
    );
    assert_eq!(
        cd.distribution.visible_nodes.len(),
        2,
        "expected 2 visible nodes"
    );
    assert_eq!(
        cd.distribution.hidden_nodes.len(),
        1,
        "expected 1 hidden node"
    );
    assert_eq!(
        cd.distribution.not_connected_nodes.len(),
        1,
        "expected 1 not_connected node"
    );
}

#[test]
fn distribution_dump_local_node() {
    let bytes = read_fixture("with-distribution.dump");
    let cd = from_bytes(&bytes).expect("with-distribution.dump should parse");
    assert!(
        cd.distribution.local_node.is_some(),
        "local_node should be present"
    );
    assert_eq!(
        cd.distribution.local_node.as_ref().unwrap().as_str(),
        "testnode@localhost"
    );
}
