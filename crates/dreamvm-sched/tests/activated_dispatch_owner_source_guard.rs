//! Source guards for exact activated scheduler dispatch ownership.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched must remain under <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn dispatch_snapshot_contains_only_exact_activated_owners() {
    let root = workspace_root();
    let registry = read(root.join("crates/dreamvm-sched/src/module_registry.rs"));
    assert!(
        registry.contains("type DispatchTable = HashMap<AtomIndex, Arc<ActivatedExecutionModule>>")
    );
    assert!(!registry.contains("HashMap<AtomIndex, Arc<DreamModule>>"));

    let acquire = rust_item(&registry, "fn acquire_current_dispatch_snapshot(");
    assert!(acquire.contains("dispatch: Arc::clone(&current.dispatch)"));
}

#[test]
fn one_slot_uses_one_composite_snapshot_and_no_loaded_module_mirror() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let run_slot = rust_item(&run_loop, "fn run_one_slot(");

    assert_eq!(
        run_slot
            .matches("acquire_current_dispatch_snapshot()")
            .count(),
        1,
        "one slot must acquire one coherent dispatch generation"
    );
    assert!(run_slot.contains("module_table: Some(module_table)"));
    assert!(run_slot.contains("native_entry_lookup: Some(slot.env.as_ref())"));
    assert!(!run_slot.contains("loaded_modules_scratch"));
    assert!(!run_slot.contains("finish_autoload_hook"));
    assert!(!run_slot.contains("finish_code_operation_hook"));
    assert!(!run_loop.contains("register_module_mirror"));

    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    assert!(!beam.contains("try_register_dispatch_only_module"));
    assert!(!beam.contains("try_register_module_inner"));
}

#[test]
fn dispatch_observation_uses_the_exact_instruction_owner() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let run_slot = rust_item(&run_loop, "fn run_one_slot(");
    assert!(run_slot.contains("current_dispatch_activated_module()"));
    assert!(!run_slot.contains("current_dispatch_module()"));

    let reserve = rust_item(&run_loop, "fn reserve_direct_beam_process<");
    assert!(reserve.contains("module.belongs_to_vm(kernel.state().identity_domain())"));
    let resolve = reserve
        .find(".resolve_function(function.atom(), arity)")
        .expect("direct entry resolves the canonical function through its exact portable owner");
    assert!(reserve[..resolve].contains("let portable = module.module();"));
    assert!(!reserve.contains("Arc<DreamModule>"));
}
