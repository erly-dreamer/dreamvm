//! Source and real-fixture guards for the first selected process BIF.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate directory has a workspace parent")
        .parent()
        .expect("crates directory has a workspace parent")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let start = source.find(start).expect("guard start marker exists");
    let end = source[start..]
        .find(end)
        .map(|offset| start + offset)
        .expect("guard end marker exists");
    &source[start..end]
}

#[test]
fn node_selected_body_is_lexical_and_has_no_legacy_shadow() {
    let process = read("crates/dreamvm-bif-erlang/src/process.rs");
    let body = between(
        &process,
        "fn bif_node_0_selected",
        "// ---------------------------------------------------------------------------\n// erlang:ref_to_list",
    );
    assert!(body.contains("NativeCall<'call>"));
    assert!(body.contains("BifArgs<'call>"));
    assert!(body.contains("ProcessBifContext<'_>"));
    assert!(body.contains("return_atom(args, node)"));
    assert!(!body.contains("return_built"));
    assert!(!body.contains("&[Term]"));
    assert!(!body.contains("OffHeapTerm"));

    let default_start = process
        .find("fn bif_node_0(")
        .expect("default node body exists");
    let default_prefix = &process[default_start.saturating_sub(240)..default_start];
    assert!(default_prefix.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));

    let registration = read("crates/dreamvm-process/src/process_bif.rs");
    assert!(registration.contains("pub type SelectedProcessBifFn = for<'call, 'resident> fn("));
    assert!(registration.contains("pub struct SelectedProcessBifRegistration"));
    assert!(registration.contains("pub struct ProcessBifContext<'resident>"));
    let context = between(
        &registration,
        "pub struct ProcessBifContext<'resident>",
        "/// The process-aware BIF function pointer type.",
    );
    assert!(!context.contains("Term"));
    assert!(!context.contains("Heap"));
}

#[test]
fn one_shared_request_covers_bif_call_tail_apply_and_nif_routes() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    assert!(interp.contains("pub enum ResidentBifTarget"));
    assert!(interp.contains("Process(dreamvm_process::ProcessBifIndex)"));

    let bif0 = between(
        &interp,
        "fn op_bif0(\n        &mut self,\n        dest: &ExtFunc",
        "/// gc_bif2",
    );
    assert!(bif0.contains("selected_index(idx)"));
    assert!(bif0.contains("ResidentStatelessBifSite::Bif"));
    assert!(bif0.contains("prepare_resident_process_bif_x_prefix"));

    let call_chain = between(
        &interp,
        "let process_bif_idx = process_bif_hint",
        "let requires_committed_activation",
    );
    assert!(call_chain.contains("process_bif_table.lookup"));
    assert!(call_chain.contains("if is_tail"));
    assert!(call_chain.contains("ResidentStatelessBifSite::CallExtOnly"));
    assert!(call_chain.contains("ResidentStatelessBifSite::CallExt"));
    assert!(call_chain.contains("prepare_resident_process_bif_x_prefix"));

    let nif = between(&interp, "fn op_nif_start_bif_intercept", "/// func_info");
    assert!(nif.contains("process_bif_table.selected_index(idx)"));
    assert!(nif.contains("ResidentStatelessBifSite::NifStartBifIntercept"));
    assert!(nif.contains("prepare_resident_process_bif_x_prefix"));

    let scheduler = read("crates/dreamvm-sched/src/process_kernel.rs");
    assert!(scheduler.contains("ResidentBifTarget::Process(_)"));
    assert!(scheduler.contains("invoke_resident_process_bif"));
    assert!(scheduler.contains("ProcessBifContext::from_resident_ops"));
    assert!(scheduler.contains("entry_view(index.slot())"));
}

#[test]
fn committed_named_node_fixture_exercises_a_real_node_zero_call() {
    let root = workspace();
    let source =
        fs::read_to_string(root.join("crates/dreamvm-test-fixtures/sources/named_boot_probe.erl"))
            .expect("read named node fixture source");
    assert!(source.contains("{node(), is_alive()"));

    let beam = fs::read(root.join("crates/dreamvm-test-fixtures/fixtures/named_boot_probe.beam"))
        .expect("read committed named node fixture");
    assert!(beam.starts_with(b"FOR1"));
    assert!(beam.windows(b"node".len()).any(|window| window == b"node"));
}
