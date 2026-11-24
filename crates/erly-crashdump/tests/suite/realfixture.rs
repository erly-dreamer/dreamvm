//! Real-fixture tests for erly-crashdump.
//!
//! Each test reads one of the committed crash dump fixtures and asserts
//! shape invariants. These tests exercise the parser against real OTP output.

use erly_crashdump::{HeapEntry, TermValue, from_bytes};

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
    assert!(
        cd.atoms.atoms.iter().any(|atom| atom.as_str() == "X"),
        "quoted atom 'X' should decode without source quotes"
    );
    assert!(
        cd.atoms.atoms.iter().any(|atom| atom.as_str() == "\\"),
        "quoted atom '\\\\' should decode its escaped backslash"
    );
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
    let with_current_call = cd
        .processes
        .processes
        .iter()
        .filter(|p| p.current_call.is_some() || p.last_scheduled_in_for.is_some())
        .count();
    let with_heap_fragments = cd
        .processes
        .processes
        .iter()
        .filter(|p| p.heap_fragment_count.is_some() && p.heap_fragment_data.is_some())
        .count();
    let with_binary_heap_unused = cd
        .processes
        .processes
        .iter()
        .filter(|p| p.bin_vheap_unused.is_some() && p.old_bin_vheap_unused.is_some())
        .count();
    assert!(
        with_memory > 0,
        "at least one process should have memory_bytes parsed"
    );
    assert!(
        with_pc > 0,
        "at least one process should have program_counter parsed"
    );
    assert!(
        with_current_call > 0,
        "at least one process should have current-call fields parsed"
    );
    assert!(
        with_heap_fragments > 0,
        "at least one process should have heap-fragment fields parsed"
    );
    assert!(
        with_binary_heap_unused > 0,
        "at least one process should have binary vheap unused fields parsed"
    );
}

#[test]
fn minimal_dump_lazy_proc_heaps_have_entries() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    // Term-section fields are empty by default after from_bytes.
    assert!(
        cd.proc_heaps.is_empty(),
        "from_bytes is lazy for term sections"
    );
    let mut total = 0;
    let mut with_entries = 0;
    // Content-level: capture the first entry to assert shape.
    let mut first_addr: Option<u64> = None;
    let mut first_entry_is_tuple = false;
    cd.iter_proc_heaps(|h, _| {
        total += 1;
        if !h.entries.is_empty() {
            with_entries += 1;
        }
        // Capture the first heap entry we see for shape assertions.
        if first_addr.is_none()
            && let Some((addr, entry)) = h.entries.first()
        {
            first_addr = Some(*addr);
            first_entry_is_tuple = matches!(entry, HeapEntry::Tuple(_));
        }
    });
    assert!(total > 0, "minimal.dump should have proc_heap sections");
    assert!(with_entries > 0, "at least one heap should have entries");
    // The first heap's first entry address should be parseable as u64
    // (non-zero hex address) and the entry type should be a Tuple (the
    // init process heap starts with a tuple representing its state record).
    let addr = first_addr.expect("should have at least one heap entry");
    assert!(addr > 0, "heap entry address should be non-zero");
    assert!(
        first_entry_is_tuple,
        "first heap entry should be a Tuple (state record)"
    );
}

#[test]
fn minimal_dump_lazy_literals() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(cd.literals.is_none(), "literals empty by default");
    let (lit, _warnings) = cd
        .parse_literals()
        .expect("minimal.dump should have literals");
    assert!(!lit.entries.is_empty(), "literals should have entries");
    // Content-level: at least one literal entry has a non-zero address
    // (the literals section stores shared heap objects at real addresses).
    let first_addr = lit.entries[0].0;
    assert!(
        first_addr > 0,
        "first literal entry address should be non-zero"
    );
}

#[test]
fn minimal_dump_lazy_binaries_decode_correctly() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(cd.binaries.is_empty(), "binaries empty by default");
    let mut count = 0;
    cd.iter_binaries(|b, _warnings| {
        // All sections in the fixture should decode successfully.
        let b = b.expect("binary section should decode");
        // Decoded data should match the size header (catches a
        // base64-decode regression).
        assert_eq!(
            b.data.len() as u64,
            b.size,
            "binary decoded size mismatch at addr {:x}",
            b.address
        );
        count += 1;
    });
    assert!(count > 0, "minimal.dump should have binary sections");
}

#[test]
fn minimal_dump_lazy_persistent_terms() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    let (pt, _warnings) = cd.parse_persistent_terms();
    assert!(!pt.is_empty(), "minimal.dump should have persistent terms");
    // Content-level: at least one entry must have a non-empty key.
    // The fixture has entries like `H<addr>|H<addr>` (heap-pointer pairs)
    // and `A<len>:<atom>|...` (atom keys). None should be Nil/default.
    let first = &pt[0];
    assert!(
        !matches!(first.key, TermValue::Nil),
        "first persistent_term key should not be Nil"
    );
    assert!(
        !matches!(first.value, TermValue::Nil),
        "first persistent_term value should not be Nil"
    );
}

#[test]
fn load_all_terms_populates_fields() {
    let bytes = read_fixture("minimal.dump");
    let mut cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(cd.proc_heaps.is_empty());
    cd.load_all_terms();
    assert!(!cd.proc_heaps.is_empty(), "proc_heaps populated");
    assert!(cd.literals.is_some(), "literals populated");
    assert!(!cd.binaries.is_empty(), "binaries populated");
    assert!(
        !cd.persistent_terms.is_empty(),
        "persistent_terms populated"
    );

    // Idempotent.
    let n = cd.proc_heaps.len();
    cd.load_all_terms();
    assert_eq!(cd.proc_heaps.len(), n);
}

#[test]
fn sections_containing_atom_filters_out_irrelevant_sections() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    // Atom that probably doesn't appear in many term sections; the bloom
    // filter should let us prove it's not present in most sections.
    // We can't assert exact counts (depends on hash collisions), but we
    // can assert the filtered set is no larger than the unfiltered one.
    let total_term_sections = cd
        .sections
        .sections
        .iter()
        .filter(|s| {
            matches!(
                s.tag,
                "proc_heap" | "proc_messages" | "proc_dictionary" | "persistent_terms" | "literals"
            )
        })
        .count();
    let candidates: Vec<_> = cd
        .sections_containing_atom("nonexistent_atom_xyz")
        .collect();
    assert!(candidates.len() <= total_term_sections);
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

// ===========================================================================
// Section coverage: dirty run queues, timers
//
// The funs / proc_stacks / allocators tests above already exercise the
// end-to-end from_bytes path for those sections. dirty_cpu_run_queue,
// dirty_io_run_queue, and timers were the remaining unexercised
// integration paths -- pinned below.
// ===========================================================================

#[test]
fn minimal_dump_has_dirty_run_queues() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    assert!(
        cd.dirty_cpu_run_queue.is_some(),
        "minimal.dump =dirty_cpu_run_queue should project to dirty_cpu_run_queue"
    );
    assert!(
        cd.dirty_io_run_queue.is_some(),
        "minimal.dump =dirty_io_run_queue should project to dirty_io_run_queue"
    );
}

#[test]
fn minimal_dump_has_timers() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    // The fixture has =timer:Pid sections; assert at least one was decoded.
    assert!(
        !cd.timers.is_empty(),
        "minimal.dump =timer sections should project to timers"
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

#[test]
fn parse_persistent_terms_returns_cached_after_load_all_terms() {
    let bytes = read_fixture("minimal.dump");
    let mut cd = from_bytes(&bytes).expect("minimal.dump should parse");

    // load_all_terms populates the cache.
    cd.load_all_terms();
    assert!(
        !cd.persistent_terms.is_empty(),
        "load_all_terms should populate persistent_terms"
    );

    // parse_persistent_terms should return the same result as the cache.
    let (first_entries, _) = cd.parse_persistent_terms();
    let (second_entries, _) = cd.parse_persistent_terms();
    assert_eq!(
        first_entries, second_entries,
        "parse_persistent_terms should return consistent results"
    );
    assert_eq!(
        first_entries, cd.persistent_terms,
        "parse_persistent_terms should return the cached value after load_all_terms"
    );
}

#[test]
fn parse_literals_returns_cached_after_load_all_terms() {
    let bytes = read_fixture("minimal.dump");
    let mut cd = from_bytes(&bytes).expect("minimal.dump should parse");

    // load_all_terms populates the cache.
    cd.load_all_terms();
    assert!(
        cd.literals.is_some(),
        "load_all_terms should populate literals"
    );

    // parse_literals should return the same result as the cache.
    let first_call = cd.parse_literals();
    let second_call = cd.parse_literals();
    assert_eq!(
        first_call.is_some(),
        second_call.is_some(),
        "parse_literals should return consistent results"
    );
    // The cached literal area and the on-demand parse should have the same entry count.
    let cached_len = cd.literals.as_ref().unwrap().entries.len();
    let (parsed_lit, _) = first_call.unwrap();
    assert_eq!(
        cached_len,
        parsed_lit.entries.len(),
        "parse_literals should return the cached value after load_all_terms"
    );
}
