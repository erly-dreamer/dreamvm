//! Unit tests for rizer-crashdump-diff per-axis computation.
//!
//! Each axis is exercised via hand-constructed minimal crash dump byte slices
//! parsed with `rizer_crashdump::from_bytes`. The tests verify:
//!   - Same input -> empty diff (axis-level identity).
//!   - One-side-only addition / removal.
//!   - Both-changed variant.
//!   - Each `ModuleChange` and `EtsChange` variant is reachable.

use rizer_crashdump::from_bytes;
use rizer_crashdump_diff::{
    DirtyRunQueueKind, EtsChange, ModuleChange, StackChange, StatChange, diff,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Minimal valid crash dump prefix shared by all hand-constructed fixtures.
fn dump_prefix() -> String {
    concat!(
        "=erl_crash_dump:0.5\n",
        "Mon Jan  1 00:00:00 2025\n",
        "Slogan: test crash\n",
        "System version: Erlang/OTP 28 [erts-16.2]\n",
        "Taints: \n",
        "Atoms: 2\n",
        "Calling Thread: scheduler:1\n",
        "=no_distribution\n",
        "=memory\n",
        "total: 1000\n",
        "processes: 100\n",
        "=atoms\n",
        "nonode@nohost\n",
        "ok\n",
    )
    .to_string()
}

fn build_dump(body: &str) -> Vec<u8> {
    format!("{}{}=end\n", dump_prefix(), body).into_bytes()
}

fn minimal_dump() -> Vec<u8> {
    build_dump("")
}

// ---------------------------------------------------------------------------
// Identity: diff(x, x) is empty for a minimal dump
// ---------------------------------------------------------------------------

#[test]
fn identity_minimal_dump_is_empty() {
    let bytes = minimal_dump();
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);

    assert!(!d.header.slogan_changed);
    assert!(!d.header.system_version_changed);
    assert!(
        d.memory.is_empty(),
        "memory deltas should be empty for self-diff"
    );
    assert_eq!(d.process_count_delta, 0);
    assert!(d.heap_deltas.is_empty());
    assert!(d.modules.is_empty());
    assert!(d.spawned_as.is_empty());
    assert!(d.ets_tables.is_empty());
    assert!(d.scheduler_deltas.is_empty());
    assert!(d.dirty_run_queue_deltas.is_empty());
    assert!(d.allocator_deltas.is_empty());
    assert!(d.allocators_added.is_empty());
    assert!(d.allocators_removed.is_empty());
    assert!(d.atom_table_delta.added.is_empty());
    assert!(d.atom_table_delta.removed.is_empty());
    assert!(d.stack_trace_deltas.is_empty());
}

// ---------------------------------------------------------------------------
// Header axis
// ---------------------------------------------------------------------------

#[test]
fn header_slogan_changed() {
    let bytes_a = build_dump("");
    let bytes_b = concat!(
        "=erl_crash_dump:0.5\n",
        "Mon Jan  1 00:00:00 2025\n",
        "Slogan: different crash\n",
        "System version: Erlang/OTP 28 [erts-16.2]\n",
        "Taints: \n",
        "Atoms: 2\n",
        "Calling Thread: scheduler:1\n",
        "=no_distribution\n",
        "=memory\n",
        "total: 1000\n",
        "processes: 100\n",
        "=atoms\n",
        "nonode@nohost\n",
        "ok\n",
        "=end\n",
    )
    .as_bytes()
    .to_vec();
    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert!(d.header.slogan_changed);
    assert_eq!(d.header.slogan_a, "test crash");
    assert_eq!(d.header.slogan_b, "different crash");
    assert!(!d.header.system_version_changed);
}

#[test]
fn header_unchanged_when_same() {
    let bytes = minimal_dump();
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(!d.header.slogan_changed);
    assert!(!d.header.system_version_changed);
}

// ---------------------------------------------------------------------------
// Memory axis
// ---------------------------------------------------------------------------

#[test]
fn memory_delta_new_bucket_in_b() {
    // a has total=1000; b has total=2000 + binary=500.
    let prefix_a = concat!(
        "=erl_crash_dump:0.5\n",
        "Mon Jan  1 00:00:00 2025\n",
        "Slogan: test crash\n",
        "System version: Erlang/OTP 28 [erts-16.2]\n",
        "Taints: \n",
        "Atoms: 2\n",
        "Calling Thread: scheduler:1\n",
        "=no_distribution\n",
        "=memory\ntotal: 1000\n",
        "=atoms\nnonode@nohost\nok\n",
        "=end\n",
    );
    let prefix_b = concat!(
        "=erl_crash_dump:0.5\n",
        "Mon Jan  1 00:00:00 2025\n",
        "Slogan: test crash\n",
        "System version: Erlang/OTP 28 [erts-16.2]\n",
        "Taints: \n",
        "Atoms: 2\n",
        "Calling Thread: scheduler:1\n",
        "=no_distribution\n",
        "=memory\ntotal: 2000\nbinary: 500\n",
        "=atoms\nnonode@nohost\nok\n",
        "=end\n",
    );

    let cd_a = from_bytes(prefix_a.as_bytes()).expect("parse a");
    let cd_b = from_bytes(prefix_b.as_bytes()).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    // total changed: 2000 - 1000 = 1000
    let total_delta = d.memory.iter().find(|m| m.name == "total");
    assert!(total_delta.is_some(), "expected total delta");
    let total_delta = total_delta.unwrap();
    assert_eq!(total_delta.bytes_a, 1000);
    assert_eq!(total_delta.bytes_b, 2000);
    assert_eq!(total_delta.delta, 1000);

    // binary: only in b (missing from a treated as zero)
    let binary_delta = d.memory.iter().find(|m| m.name == "binary");
    assert!(binary_delta.is_some(), "expected binary delta");
    let binary_delta = binary_delta.unwrap();
    assert_eq!(binary_delta.bytes_a, 0);
    assert_eq!(binary_delta.bytes_b, 500);
    assert_eq!(binary_delta.delta, 500);
    assert!(
        binary_delta.pct_change.is_none(),
        "pct_change should be None when a is zero"
    );
}

#[test]
fn memory_zero_delta_excluded() {
    // Both sides have the same total; no delta should appear.
    let bytes = minimal_dump();
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(
        d.memory.is_empty(),
        "self-diff should produce no memory deltas"
    );
}

// ---------------------------------------------------------------------------
// Process count + heap delta axis
// ---------------------------------------------------------------------------

#[test]
fn process_count_delta_positive() {
    // a has no processes; b has one. Count delta = +1.
    let bytes_a = minimal_dump();
    let bytes_b = build_dump(concat!(
        "=proc:<0.1.0>\n",
        "State: Waiting\n",
        "Heap0: 233\n",
        "OldHeap: 0\n",
        "Heap unused: 20\n",
        "OldHeap unused: 0\n",
        "New heap start: 0x1\n",
        "New heap top: 0x2\n",
        "Stack top: 0x3\n",
        "Stack end: 0x4\n",
        "Old heap start: 0\n",
        "Old heap top: 0\n",
        "Old heap end: 0\n",
        "Memory: 1000\n",
        "Message queue length: 0\n",
        "Number of heap fragments: 0\n",
        "Heap fragment data: 0\n",
        "Link list: []\n",
        "Reductions: 0\n",
        "Program counter: 0x0 (init:loop/0 + 0)\n",
        "CP: 0x0\n",
        "Spawned as: init:loop/0\n",
        "Spawned by: <0.0.0>\n",
    ));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.process_count_delta, 1);
}

#[test]
fn process_count_delta_negative() {
    let bytes_a = build_dump(concat!(
        "=proc:<0.1.0>\n",
        "State: Waiting\n",
        "Heap0: 233\n",
        "OldHeap: 0\n",
        "Heap unused: 20\n",
        "OldHeap unused: 0\n",
        "New heap start: 0x1\n",
        "New heap top: 0x2\n",
        "Stack top: 0x3\n",
        "Stack end: 0x4\n",
        "Old heap start: 0\n",
        "Old heap top: 0\n",
        "Old heap end: 0\n",
        "Memory: 1000\n",
        "Message queue length: 0\n",
        "Number of heap fragments: 0\n",
        "Heap fragment data: 0\n",
        "Link list: []\n",
        "Reductions: 0\n",
        "Program counter: 0x0 (init:loop/0 + 0)\n",
        "CP: 0x0\n",
        "Spawned as: init:loop/0\n",
        "Spawned by: <0.0.0>\n",
    ));
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.process_count_delta, -1);
}

#[test]
fn heap_delta_excludes_zero_delta_processes() {
    // Two dumps with the same process and same heap size: no heap delta.
    let body = concat!(
        "=proc:<0.1.0>\n",
        "State: Waiting\n",
        "Heap0: 233\n",
        "OldHeap: 0\n",
        "Heap unused: 20\n",
        "OldHeap unused: 0\n",
        "New heap start: 0x1\n",
        "New heap top: 0x2\n",
        "Stack top: 0x3\n",
        "Stack end: 0x4\n",
        "Old heap start: 0\n",
        "Old heap top: 0\n",
        "Old heap end: 0\n",
        "Memory: 1000\n",
        "Message queue length: 0\n",
        "Number of heap fragments: 0\n",
        "Heap fragment data: 0\n",
        "Link list: []\n",
        "Reductions: 0\n",
        "Program counter: 0x0 (init:loop/0 + 0)\n",
        "CP: 0x0\n",
        "Spawned as: init:loop/0\n",
        "Spawned by: <0.0.0>\n",
    );
    let bytes = build_dump(body);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(d.heap_deltas.is_empty(), "same heap -> no heap deltas");
}

// ---------------------------------------------------------------------------
// Module axis
// ---------------------------------------------------------------------------

fn make_module_dump(module_section: &str) -> Vec<u8> {
    let body = format!("=loaded_modules\nModule information: 1 modules\n{module_section}");
    build_dump(&body)
}

fn make_module_section(name: &str, current: u64, old: Option<u64>) -> String {
    let old_line = match old {
        // The parser looks for "Old size: " (not "Old code size:").
        Some(v) => format!("Old size: {v}\n"),
        None => String::new(),
    };
    format!("=mod:{name}\nCurrent size: {current}\n{old_line}")
}

#[test]
fn module_added() {
    let bytes_a = minimal_dump();
    let bytes_b = make_module_dump(&make_module_section("foo", 1000, None));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.modules.len(), 1);
    assert!(matches!(
        d.modules[0].change,
        ModuleChange::Added {
            current_code_size: 1000
        }
    ));
}

#[test]
fn module_removed() {
    let bytes_a = make_module_dump(&make_module_section("foo", 1000, None));
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.modules.len(), 1);
    assert!(matches!(
        d.modules[0].change,
        ModuleChange::Removed {
            code_size: 1000,
            ..
        }
    ));
}

#[test]
fn module_version_changed() {
    let bytes_a = make_module_dump(&make_module_section("foo", 1000, None));
    let bytes_b = make_module_dump(&make_module_section("foo", 2000, None));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.modules.len(), 1);
    assert!(
        matches!(
            d.modules[0].change,
            ModuleChange::VersionChanged {
                old_current: 1000,
                new_current: 2000,
                ..
            }
        ),
        "expected VersionChanged, got {:?}",
        d.modules[0].change
    );
}

#[test]
fn module_hot_code_load_when_b_has_old_code() {
    // Same module in both; b has old code retained -> HotCodeLoad.
    let bytes_a = make_module_dump(&make_module_section("foo", 1000, None));
    let bytes_b = make_module_dump(&make_module_section("foo", 1200, Some(1000)));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.modules.len(), 1);
    assert!(
        matches!(
            d.modules[0].change,
            ModuleChange::HotCodeLoad {
                current_size: 1200,
                old_code_size: 1000,
            }
        ),
        "expected HotCodeLoad, got {:?}",
        d.modules[0].change
    );
}

#[test]
fn module_hot_code_load_new_module_with_old_code() {
    // Module only in b, but b has old code -> HotCodeLoad (loaded and old retained).
    let bytes_a = minimal_dump();
    let bytes_b = make_module_dump(&make_module_section("foo", 1200, Some(800)));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.modules.len(), 1);
    assert!(matches!(
        d.modules[0].change,
        ModuleChange::HotCodeLoad {
            current_size: 1200,
            old_code_size: 800,
        }
    ));
}

#[test]
fn module_no_delta_when_identical() {
    let bytes = make_module_dump(&make_module_section("foo", 1000, None));
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(d.modules.is_empty(), "identical modules -> no deltas");
}

// ---------------------------------------------------------------------------
// Spawned-as axis
// ---------------------------------------------------------------------------

fn make_proc_section(pid: &str, spawned_as: &str) -> String {
    make_proc_section_with_heap(pid, spawned_as, 233)
}

fn make_proc_section_with_heap(pid: &str, spawned_as: &str, stack_heap: u64) -> String {
    format!(
        "=proc:{pid}\n\
         State: Waiting\n\
         Stack+heap: {stack_heap}\n\
         OldHeap: 0\n\
         Heap unused: 20\n\
         OldHeap unused: 0\n\
         New heap start: 0x1\n\
         New heap top: 0x2\n\
         Stack top: 0x3\n\
         Stack end: 0x4\n\
         Old heap start: 0\n\
         Old heap top: 0\n\
         Old heap end: 0\n\
         Memory: 1000\n\
         Message queue length: 0\n\
         Number of heap fragments: 0\n\
         Heap fragment data: 0\n\
         Link list: []\n\
         Reductions: 0\n\
         Program counter: 0x0 (init:loop/0 + 0)\n\
         CP: 0x0\n\
         Spawned as: {spawned_as}\n\
         Spawned by: <0.0.0>\n"
    )
}

#[test]
fn spawned_as_appears_in_b_only() {
    let bytes_a = minimal_dump();
    let body_b = make_proc_section("<0.1.0>", "mymod:myfun/0");
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let sa = d.spawned_as.iter().find(|s| s.mfa == "mymod:myfun/0");
    assert!(sa.is_some(), "expected spawned_as delta for mymod:myfun/0");
    let sa = sa.unwrap();
    assert_eq!(sa.before_count, 0);
    assert_eq!(sa.after_count, 1);
}

#[test]
fn spawned_as_only_in_a() {
    let body_a = make_proc_section("<0.1.0>", "mymod:myfun/0");
    let bytes_a = build_dump(&body_a);
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let sa = d.spawned_as.iter().find(|s| s.mfa == "mymod:myfun/0");
    assert!(sa.is_some());
    let sa = sa.unwrap();
    assert_eq!(sa.before_count, 1);
    assert_eq!(sa.after_count, 0);
}

#[test]
fn spawned_as_count_changed() {
    let body_a = make_proc_section("<0.1.0>", "mymod:myfun/0");
    let body_b = format!(
        "{}{}",
        make_proc_section("<0.1.0>", "mymod:myfun/0"),
        make_proc_section("<0.2.0>", "mymod:myfun/0")
    );

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let sa = d.spawned_as.iter().find(|s| s.mfa == "mymod:myfun/0");
    assert!(sa.is_some());
    let sa = sa.unwrap();
    assert_eq!(sa.before_count, 1);
    assert_eq!(sa.after_count, 2);
}

#[test]
fn spawned_as_no_delta_when_same() {
    let body = make_proc_section("<0.1.0>", "mymod:myfun/0");
    let bytes = build_dump(&body);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(d.spawned_as.is_empty(), "self-diff: no spawned_as deltas");
}

// ---------------------------------------------------------------------------
// ETS axis
// ---------------------------------------------------------------------------

/// Build an ETS section. `words` is the raw Words value; the parser
/// converts to bytes as `words * 8`.
fn make_ets_section(name: &str, size: u64, words: u64) -> String {
    format!(
        "=ets:<0.1.0>\n\
         Table: {name}\n\
         Name: {name}\n\
         Type: set\n\
         Protection: protected\n\
         Objects: {size}\n\
         Words: {words}\n\
         Fixed: false\n"
    )
}

fn make_dump_with_ets(sections: &str) -> Vec<u8> {
    build_dump(sections)
}

#[test]
fn ets_added() {
    let bytes_a = minimal_dump();
    let bytes_b = make_dump_with_ets(&make_ets_section("my_table", 10, 500));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let t = d.ets_tables.iter().find(|t| t.name.as_str() == "my_table");
    assert!(t.is_some(), "expected ETS delta for my_table");
    // Words(500) * 8 = memory_bytes(4000) per the ETS parser.
    assert!(
        matches!(
            t.unwrap().change,
            EtsChange::Added {
                size: 10,
                memory_bytes: 4000
            }
        ),
        "expected Added with size=10, memory_bytes=4000; got {:?}",
        t.unwrap().change
    );
}

#[test]
fn ets_removed() {
    let bytes_a = make_dump_with_ets(&make_ets_section("my_table", 10, 500));
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let t = d.ets_tables.iter().find(|t| t.name.as_str() == "my_table");
    assert!(t.is_some());
    assert!(matches!(
        t.unwrap().change,
        EtsChange::Removed { size: 10, .. }
    ));
}

#[test]
fn ets_grew() {
    let bytes_a = make_dump_with_ets(&make_ets_section("my_table", 10, 500));
    let bytes_b = make_dump_with_ets(&make_ets_section("my_table", 20, 1000));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let t = d.ets_tables.iter().find(|t| t.name.as_str() == "my_table");
    assert!(t.is_some());
    assert!(
        matches!(
            t.unwrap().change,
            EtsChange::Grew {
                old_size: 10,
                new_size: 20,
                ..
            }
        ),
        "expected Grew, got {:?}",
        t.unwrap().change
    );
}

#[test]
fn ets_shrunk() {
    let bytes_a = make_dump_with_ets(&make_ets_section("my_table", 20, 1000));
    let bytes_b = make_dump_with_ets(&make_ets_section("my_table", 10, 500));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let t = d.ets_tables.iter().find(|t| t.name.as_str() == "my_table");
    assert!(t.is_some());
    assert!(
        matches!(
            t.unwrap().change,
            EtsChange::Shrunk {
                old_size: 20,
                new_size: 10,
                ..
            }
        ),
        "expected Shrunk, got {:?}",
        t.unwrap().change
    );
}

#[test]
fn ets_grew_same_size_mem_only() {
    // size unchanged, memory_bytes grew -> classified as Grew per scope doc
    // tiebreaker: "same-size-but-different-memory entries surface under
    // whichever direction the memory delta points."
    let bytes_a = make_dump_with_ets(&make_ets_section("my_table", 10, 500));
    let bytes_b = make_dump_with_ets(&make_ets_section("my_table", 10, 1000));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let t = d.ets_tables.iter().find(|t| t.name.as_str() == "my_table");
    assert!(t.is_some(), "expected ETS delta for my_table");
    assert!(
        matches!(
            t.unwrap().change,
            EtsChange::Grew {
                old_size: 10,
                new_size: 10,
                ..
            }
        ),
        "expected Grew (size_delta==0, mem_delta>0), got {:?}",
        t.unwrap().change
    );
}

#[test]
fn ets_shrunk_same_size_mem_only() {
    // size unchanged, memory_bytes shrunk -> classified as Shrunk per scope doc
    // tiebreaker: "same-size-but-different-memory entries surface under
    // whichever direction the memory delta points."
    let bytes_a = make_dump_with_ets(&make_ets_section("my_table", 10, 1000));
    let bytes_b = make_dump_with_ets(&make_ets_section("my_table", 10, 500));

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let t = d.ets_tables.iter().find(|t| t.name.as_str() == "my_table");
    assert!(t.is_some(), "expected ETS delta for my_table");
    assert!(
        matches!(
            t.unwrap().change,
            EtsChange::Shrunk {
                old_size: 10,
                new_size: 10,
                ..
            }
        ),
        "expected Shrunk (size_delta==0, mem_delta<0), got {:?}",
        t.unwrap().change
    );
}

#[test]
fn ets_no_delta_when_identical() {
    let bytes = make_dump_with_ets(&make_ets_section("my_table", 10, 500));
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(d.ets_tables.is_empty(), "self-diff: no ETS deltas");
}

// ---------------------------------------------------------------------------
// Sort order invariants
// ---------------------------------------------------------------------------

#[test]
fn heap_deltas_sorted_by_abs_delta_desc() {
    // Dump A: both processes have the same heap size (100 words).
    // Dump B: <0.1.0> grows by 500 words; <0.2.0> grows by 10 words.
    // The larger abs delta (<0.1.0>) must sort first.
    let body_a = format!(
        "{}{}",
        make_proc_section_with_heap("<0.1.0>", "mod:fun/0", 100),
        make_proc_section_with_heap("<0.2.0>", "mod:fun/0", 100),
    );
    let body_b = format!(
        "{}{}",
        make_proc_section_with_heap("<0.1.0>", "mod:fun/0", 600),
        make_proc_section_with_heap("<0.2.0>", "mod:fun/0", 110),
    );
    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);
    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.heap_deltas.len(), 2, "expected two heap deltas");
    // Sort is abs(delta) descending. <0.1.0> delta=500, <0.2.0> delta=10.
    assert_eq!(
        d.heap_deltas[0].delta, 500,
        "larger abs delta must sort first"
    );
    assert_eq!(
        d.heap_deltas[1].delta, 10,
        "smaller abs delta must sort second"
    );
    // Confirm identity by pid string (pid carries the local node name).
    assert!(
        d.heap_deltas[0].pid.to_string().contains(".1.0>"),
        "expected pid <0.1.0>, got {}",
        d.heap_deltas[0].pid
    );
    assert!(
        d.heap_deltas[1].pid.to_string().contains(".2.0>"),
        "expected pid <0.2.0>, got {}",
        d.heap_deltas[1].pid
    );
}

#[test]
fn modules_sorted_ascending_by_name() {
    let sections = format!(
        "=loaded_modules\nModule information: 2 modules\n{}{}",
        make_module_section("zebra", 100, None),
        make_module_section("alpha", 200, None),
    );
    let bytes_a = build_dump(&sections);
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.modules.len(), 2);
    assert_eq!(d.modules[0].module.as_str(), "alpha");
    assert_eq!(d.modules[1].module.as_str(), "zebra");
}

#[test]
fn ets_tables_sorted_ascending_by_name() {
    let sections = format!(
        "{}{}",
        make_ets_section("zebra_tbl", 10, 100),
        make_ets_section("alpha_tbl", 5, 50),
    );
    let bytes_a = make_dump_with_ets(&sections);
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.ets_tables.len(), 2);
    assert_eq!(d.ets_tables[0].name.as_str(), "alpha_tbl");
    assert_eq!(d.ets_tables[1].name.as_str(), "zebra_tbl");
}

#[test]
fn spawned_as_sorted_ascending_by_mfa() {
    let body_a = format!(
        "{}{}",
        make_proc_section("<0.1.0>", "zebra:run/0"),
        make_proc_section("<0.2.0>", "alpha:start/0"),
    );
    let bytes_a = build_dump(&body_a);
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.spawned_as.len(), 2);
    assert_eq!(d.spawned_as[0].mfa, "alpha:start/0");
    assert_eq!(d.spawned_as[1].mfa, "zebra:run/0");
}

// ---------------------------------------------------------------------------
// Scheduler axis (Axis 1)
// ---------------------------------------------------------------------------

/// Build a scheduler section body with the given run-queue lengths.
///
/// Format verified against `=scheduler:N` from the committed fixtures and
/// `crates/rizer-crashdump/src/parse/scheduler.rs`.
fn make_scheduler_section(
    id: u32,
    normal: u32,
    max: u32,
    high: u32,
    low: u32,
    port: u32,
) -> String {
    format!(
        "=scheduler:{id}\n\
         Scheduler Sleep Info Flags: \n\
         Scheduler Sleep Info Aux Work: \n\
         Current Port: \n\
         Run Queue Max Length: {max}\n\
         Run Queue High Length: {high}\n\
         Run Queue Normal Length: {normal}\n\
         Run Queue Low Length: {low}\n\
         Run Queue Port Length: {port}\n\
         Run Queue Flags: \n\
         Current Process: \n"
    )
}

/// Build a dirty_cpu_run_queue or dirty_io_run_queue section.
fn make_dirty_run_queue_section(kind: &str, normal: u32, max: u32) -> String {
    format!(
        "={kind}\n\
         Run Queue Max Length: {max}\n\
         Run Queue High Length: 0\n\
         Run Queue Normal Length: {normal}\n\
         Run Queue Low Length: 0\n\
         Run Queue Port Length: 0\n\
         Run Queue Flags: OUT_OF_WORK\n"
    )
}

#[test]
fn scheduler_normal_length_changed() {
    // Scheduler 1: normal_length goes from 0 to 3.
    let body_a = make_scheduler_section(1, 0, 0, 0, 0, 0);
    let body_b = make_scheduler_section(1, 3, 0, 0, 0, 0);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.scheduler_deltas.len(), 1);
    let sd = &d.scheduler_deltas[0];
    assert_eq!(sd.scheduler_id, 1);
    assert_eq!(sd.normal_delta, 3, "normal_delta should be 3");
    assert_eq!(sd.max_delta, 0);
    assert_eq!(sd.high_delta, 0);
    assert_eq!(sd.low_delta, 0);
    assert_eq!(sd.port_delta, 0);
}

#[test]
fn scheduler_no_delta_when_identical() {
    let body = make_scheduler_section(1, 0, 0, 0, 0, 0);
    let bytes = build_dump(&body);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(
        d.scheduler_deltas.is_empty(),
        "self-diff: no scheduler deltas"
    );
}

#[test]
fn scheduler_sorted_ascending_by_id() {
    // Schedulers 5 and 2 both change; expect sorted output (2, 5).
    let body_a = format!(
        "{}{}",
        make_scheduler_section(5, 0, 0, 0, 0, 0),
        make_scheduler_section(2, 0, 0, 0, 0, 0),
    );
    let body_b = format!(
        "{}{}",
        make_scheduler_section(5, 2, 0, 0, 0, 0),
        make_scheduler_section(2, 1, 0, 0, 0, 0),
    );

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.scheduler_deltas.len(), 2);
    assert_eq!(
        d.scheduler_deltas[0].scheduler_id, 2,
        "should sort ascending by id"
    );
    assert_eq!(d.scheduler_deltas[1].scheduler_id, 5);
}

#[test]
fn dirty_cpu_run_queue_normal_length_changed() {
    let body_a = make_dirty_run_queue_section("dirty_cpu_run_queue", 0, 0);
    let body_b = make_dirty_run_queue_section("dirty_cpu_run_queue", 2, 0);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.dirty_run_queue_deltas.len(), 1);
    let drq = &d.dirty_run_queue_deltas[0];
    assert_eq!(drq.queue_type, DirtyRunQueueKind::Cpu);
    assert_eq!(drq.normal_delta, 2);
    assert_eq!(drq.max_delta, 0);
}

#[test]
fn dirty_io_run_queue_max_length_changed() {
    let body_a = make_dirty_run_queue_section("dirty_io_run_queue", 0, 0);
    let body_b = make_dirty_run_queue_section("dirty_io_run_queue", 0, 5);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.dirty_run_queue_deltas.len(), 1);
    let drq = &d.dirty_run_queue_deltas[0];
    assert_eq!(drq.queue_type, DirtyRunQueueKind::Io);
    assert_eq!(drq.max_delta, 5);
    assert_eq!(drq.normal_delta, 0);
}

#[test]
fn dirty_run_queue_no_delta_when_identical() {
    let body = make_dirty_run_queue_section("dirty_cpu_run_queue", 0, 0);
    let bytes = build_dump(&body);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(
        d.dirty_run_queue_deltas.is_empty(),
        "self-diff: no dirty run queue deltas"
    );
}

// ---------------------------------------------------------------------------
// Allocator axis (Axis 2)
// ---------------------------------------------------------------------------

/// Build an allocator section. `stats` is a slice of `(key, value)` pairs
/// to emit as stat lines (not option or versions lines).
///
/// Format verified against `=allocator:Name` from the committed fixtures and
/// `crates/rizer-crashdump/src/parse/allocator.rs`.
fn make_allocator_section(name: &str, stats: &[(&str, &str)]) -> String {
    let stat_lines: String = stats.iter().map(|(k, v)| format!("{k}: {v}\n")).collect();
    format!("=allocator:{name}\n{stat_lines}")
}

#[test]
fn allocator_numeric_stat_changed() {
    // temp_alloc[0]: one stat changes from 10 to 42 (both parse as i64).
    let body_a = make_allocator_section("temp_alloc[0]", &[("mbcs carriers", "10")]);
    let body_b = make_allocator_section("temp_alloc[0]", &[("mbcs carriers", "42")]);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.allocator_deltas.len(), 1, "expected one allocator delta");
    let ad = &d.allocator_deltas[0];
    assert_eq!(ad.name, "temp_alloc[0]");
    assert_eq!(ad.stat_changes.len(), 1);
    let sc = &ad.stat_changes[0];
    assert_eq!(sc.key, "mbcs carriers");
    assert!(
        matches!(sc.change, StatChange::Numeric { from: 10, to: 42 }),
        "expected Numeric(10->42), got {:?}",
        sc.change
    );
}

#[test]
fn allocator_text_stat_changed() {
    // A stat with a non-integer value changes text.
    let body_a = make_allocator_section("sys_alloc", &[("status", "online")]);
    let body_b = make_allocator_section("sys_alloc", &[("status", "degraded")]);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let ad = d.allocator_deltas.iter().find(|a| a.name == "sys_alloc");
    assert!(ad.is_some(), "expected allocator delta for sys_alloc");
    let sc = &ad.unwrap().stat_changes[0];
    assert!(
        matches!(
            &sc.change,
            StatChange::Text { from, to } if from == "online" && to == "degraded"
        ),
        "expected Text change, got {:?}",
        sc.change
    );
}

#[test]
fn allocator_added_in_b() {
    // Allocator present only in b.
    let body_b = make_allocator_section("new_alloc", &[("mbcs carriers", "5")]);

    let bytes_a = minimal_dump();
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert!(
        d.allocators_added.contains(&"new_alloc".to_string()),
        "expected new_alloc in allocators_added"
    );
    assert!(d.allocators_removed.is_empty());
}

#[test]
fn allocator_removed_in_b() {
    // Allocator present only in a.
    let body_a = make_allocator_section("old_alloc", &[("mbcs carriers", "5")]);

    let bytes_a = build_dump(&body_a);
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert!(
        d.allocators_removed.contains(&"old_alloc".to_string()),
        "expected old_alloc in allocators_removed"
    );
    assert!(d.allocators_added.is_empty());
}

#[test]
fn allocator_no_delta_when_identical() {
    let body = make_allocator_section("temp_alloc[0]", &[("mbcs carriers", "10")]);
    let bytes = build_dump(&body);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(
        d.allocator_deltas.is_empty(),
        "self-diff: no allocator deltas"
    );
    assert!(d.allocators_added.is_empty());
    assert!(d.allocators_removed.is_empty());
}

// ---------------------------------------------------------------------------
// Atom-table axis (Axis 3)
// ---------------------------------------------------------------------------

/// Build an atoms section with extra atoms beyond the two in dump_prefix().
///
/// The dump_prefix already includes `=atoms\nnonode@nohost\nok\n` with
/// `Atoms: 2` in the header. For unit tests we want to change the atom set;
/// we override the full dump rather than using build_dump() here, because
/// the header's `Atoms:` count and the `=atoms` body must agree.
fn build_dump_with_atoms(atom_names: &[&str]) -> Vec<u8> {
    let count = atom_names.len();
    let atom_lines: String = atom_names.iter().map(|a| format!("{a}\n")).collect();
    let dump = format!(
        "=erl_crash_dump:0.5\n\
         Mon Jan  1 00:00:00 2025\n\
         Slogan: test crash\n\
         System version: Erlang/OTP 28 [erts-16.2]\n\
         Taints: \n\
         Atoms: {count}\n\
         Calling Thread: scheduler:1\n\
         =no_distribution\n\
         =memory\n\
         total: 1000\n\
         processes: 100\n\
         =atoms\n\
         {atom_lines}\
         =end\n"
    );
    dump.into_bytes()
}

#[test]
fn atom_table_atom_added_in_b() {
    // a has {nonode@nohost, ok}; b adds "my_app".
    let bytes_a = build_dump_with_atoms(&["nonode@nohost", "ok"]);
    let bytes_b = build_dump_with_atoms(&["nonode@nohost", "ok", "my_app"]);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(d.atom_table_delta.added.len(), 1, "expected 1 added atom");
    assert_eq!(d.atom_table_delta.added[0].as_str(), "my_app");
    assert!(d.atom_table_delta.removed.is_empty());
}

#[test]
fn atom_table_atom_removed_in_b() {
    // a has {nonode@nohost, ok, old_atom}; b drops old_atom.
    let bytes_a = build_dump_with_atoms(&["nonode@nohost", "ok", "old_atom"]);
    let bytes_b = build_dump_with_atoms(&["nonode@nohost", "ok"]);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert_eq!(
        d.atom_table_delta.removed.len(),
        1,
        "expected 1 removed atom"
    );
    assert_eq!(d.atom_table_delta.removed[0].as_str(), "old_atom");
    assert!(d.atom_table_delta.added.is_empty());
}

#[test]
fn atom_table_no_delta_when_identical() {
    let bytes = build_dump_with_atoms(&["nonode@nohost", "ok"]);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(
        d.atom_table_delta.added.is_empty(),
        "self-diff: no atoms added"
    );
    assert!(
        d.atom_table_delta.removed.is_empty(),
        "self-diff: no atoms removed"
    );
}

#[test]
fn atom_table_added_and_removed_are_disjoint() {
    // Structural invariant: the two sets should always be disjoint.
    let bytes_a = build_dump_with_atoms(&["nonode@nohost", "ok", "alpha"]);
    let bytes_b = build_dump_with_atoms(&["nonode@nohost", "ok", "beta"]);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let added_set: std::collections::HashSet<_> = d
        .atom_table_delta
        .added
        .iter()
        .map(|a| a.as_str())
        .collect();
    let removed_set: std::collections::HashSet<_> = d
        .atom_table_delta
        .removed
        .iter()
        .map(|a| a.as_str())
        .collect();

    let intersection: Vec<_> = added_set.intersection(&removed_set).collect();
    assert!(
        intersection.is_empty(),
        "added and removed sets must be disjoint; intersection: {intersection:?}"
    );
}

// ---------------------------------------------------------------------------
// Stack-trace axis (Axis 4)
// ---------------------------------------------------------------------------

/// Build a proc_stack section for a given pid with given MFA frames.
///
/// Format verified against `=proc_stack:Pid` in the committed fixtures and
/// `crates/rizer-crashdump/src/parse/proc_stack.rs`. Each MFA frame is
/// emitted as `<hex_addr>:SReturn addr 0x0 (<mfa>)`. A sentinel
/// `<terminate process normally>` line is appended to match real dumps.
fn make_proc_stack_section(pid: &str, mfas: &[&str]) -> String {
    let mut lines = format!("=proc_stack:{pid}\n");
    for (i, mfa) in mfas.iter().enumerate() {
        // Use a synthetic address; the parser only requires "0x...:" prefix.
        lines.push_str(&format!("0x{i:016x}:SReturn addr 0x0 ({mfa})\n"));
    }
    // Append sentinel line (non-MFA, so it is dropped during normalisation).
    lines.push_str(&format!(
        "0x{:016x}:SReturn addr 0x0 (<terminate process normally>)\n",
        mfas.len()
    ));
    lines
}

#[test]
fn stack_trace_diverged_when_frames_differ() {
    // Process <0.1.0> has different frames in each dump.
    let body_a = make_proc_stack_section("<0.1.0>", &["lists:foldl/3 + 24", "mymod:run/0 + 8"]);
    let body_b = make_proc_stack_section("<0.1.0>", &["lists:map/2 + 4"]);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let stk = d
        .stack_trace_deltas
        .iter()
        .find(|s| s.pid.to_string().contains(".1.0>"));
    assert!(stk.is_some(), "expected stack trace delta for <0.1.0>");
    let stk = stk.unwrap();
    // Offsets must be stripped: "lists:foldl/3 + 24" -> "lists:foldl/3"
    if let StackChange::Diverged { from, to } = &stk.change {
        assert_eq!(from, &["lists:foldl/3", "mymod:run/0"]);
        assert_eq!(to, &["lists:map/2"]);
    } else {
        panic!("expected Diverged, got {:?}", stk.change);
    }
}

#[test]
fn stack_trace_process_added() {
    // Process present only in b.
    let body_b = make_proc_stack_section("<0.2.0>", &["init:loop/0"]);

    let bytes_a = minimal_dump();
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let stk = d
        .stack_trace_deltas
        .iter()
        .find(|s| s.pid.to_string().contains(".2.0>"));
    assert!(stk.is_some(), "expected stack trace delta for <0.2.0>");
    assert!(
        matches!(&stk.unwrap().change, StackChange::ProcessAdded { frames } if frames == &["init:loop/0"]),
        "expected ProcessAdded with frames=[\"init:loop/0\"], got {:?}",
        stk.unwrap().change
    );
}

#[test]
fn stack_trace_process_removed() {
    // Process present only in a.
    let body_a = make_proc_stack_section("<0.3.0>", &["gen_server:loop/7"]);

    let bytes_a = build_dump(&body_a);
    let bytes_b = minimal_dump();

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    let stk = d
        .stack_trace_deltas
        .iter()
        .find(|s| s.pid.to_string().contains(".3.0>"));
    assert!(stk.is_some(), "expected stack trace delta for <0.3.0>");
    assert!(
        matches!(&stk.unwrap().change, StackChange::ProcessRemoved { frames } if frames == &["gen_server:loop/7"]),
        "expected ProcessRemoved, got {:?}",
        stk.unwrap().change
    );
}

#[test]
fn stack_trace_no_delta_when_identical() {
    let body = make_proc_stack_section("<0.1.0>", &["lists:foldl/3 + 24"]);
    let bytes = build_dump(&body);
    let cd = from_bytes(&bytes).expect("parse");
    let d = diff(&cd, &cd);
    assert!(
        d.stack_trace_deltas.is_empty(),
        "self-diff: no stack trace deltas"
    );
}

#[test]
fn stack_trace_offset_stripped_from_mfa() {
    // "lists:foldl/3 + 24" normalises to "lists:foldl/3" in both sides;
    // different offsets alone must NOT produce a Diverged entry.
    let body_a = make_proc_stack_section("<0.1.0>", &["lists:foldl/3 + 24"]);
    let body_b = make_proc_stack_section("<0.1.0>", &["lists:foldl/3 + 48"]);

    let bytes_a = build_dump(&body_a);
    let bytes_b = build_dump(&body_b);

    let cd_a = from_bytes(&bytes_a).expect("parse a");
    let cd_b = from_bytes(&bytes_b).expect("parse b");
    let d = diff(&cd_a, &cd_b);

    assert!(
        d.stack_trace_deltas.is_empty(),
        "different offsets only -> no stack delta; got {:?}",
        d.stack_trace_deltas
    );
}
