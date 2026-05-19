//! Unit tests for rizer-crashdump-diff per-axis computation.
//!
//! Each axis is exercised via hand-constructed minimal crash dump byte slices
//! parsed with `rizer_crashdump::from_bytes`. The tests verify:
//!   - Same input -> empty diff (axis-level identity).
//!   - One-side-only addition / removal.
//!   - Both-changed variant.
//!   - Each `ModuleChange` and `EtsChange` variant is reachable.

use rizer_crashdump::from_bytes;
use rizer_crashdump_diff::{EtsChange, ModuleChange, diff};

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
            old_code_size: 1000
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
