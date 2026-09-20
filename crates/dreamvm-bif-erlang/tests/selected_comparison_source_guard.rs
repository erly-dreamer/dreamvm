//! Source laws for selected comparison BIF continuation ownership.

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
        .expect("dreamvm-bif-erlang remains below <workspace>/crates")
        .to_path_buf()
}

fn item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0_usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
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
fn all_selected_comparison_exports_start_one_yielding_continuation() {
    let cmp = read(workspace_root().join("crates/dreamvm-bif-erlang/src/cmp.rs"));
    for (name, operator) in [
        ("bif_eq_selected", "EquivalentEq"),
        ("bif_exact_eq_selected", "ExactEq"),
        ("bif_ne_selected", "EquivalentNe"),
        ("bif_exact_ne_selected", "ExactNe"),
        ("bif_lt_selected", "Less"),
        ("bif_gt_selected", "Greater"),
        ("bif_lte_selected", "LessOrEqual"),
        ("bif_gte_selected", "GreaterOrEqual"),
    ] {
        let route = item(&cmp, &format!("pub fn {name}"));
        assert!(route.contains("NativeCall<'call>"));
        assert!(route.contains("BifArgs<'call>"));
        assert!(route.contains("NativeOutcome::YieldingBifStart"));
        assert!(route.contains(operator));
        assert!(!route.contains("Term"));
    }
    let continuation = item(
        &cmp,
        "impl YieldingBifContinuation for ComparisonContinuation",
    );
    assert!(continuation.contains("context.advance_semantic_pair("));
    assert!(continuation.contains("YieldingSemanticStep::Pending"));
    assert!(continuation.contains("YieldingSemanticStep::Ready"));
    assert!(continuation.contains("context.return_term(&[]"));
}

#[test]
fn comparison_purposes_preserve_exact_equivalent_and_arithmetic_laws() {
    let cmp = read(workspace_root().join("crates/dreamvm-bif-erlang/src/cmp.rs"));
    let purpose = item(&cmp, "const fn purpose(self)");
    assert!(purpose.contains("EquivalentEq | Self::EquivalentNe"));
    assert!(purpose.contains("YieldingSemanticPurpose::EquivalentEquality"));
    assert!(purpose.contains("ExactEq | Self::ExactNe"));
    assert!(purpose.contains("YieldingSemanticPurpose::ExactEquality"));
    assert!(purpose.contains("YieldingSemanticPurpose::ArithmeticOrder"));
    let result = item(&cmp, "fn terminal(");
    assert!(result.contains("order == Ordering::Less"));
    assert!(result.contains("order == Ordering::Greater"));
    assert!(result.contains("order != Ordering::Greater"));
    assert!(result.contains("order != Ordering::Less"));
    assert!(result.contains("ComparisonTerminal::Root(right)"));
    assert!(result.contains("ComparisonTerminal::Root(left)"));
}

#[test]
fn max_and_min_reuse_arithmetic_order_and_return_the_selected_root() {
    let root = workspace_root();
    let stdlib = read(root.join("crates/dreamvm-bif-erlang/src/stdlib.rs"));
    for (name, start) in [
        ("bif_max_selected", "crate::cmp::start_maximum()"),
        ("bif_min_selected", "crate::cmp::start_minimum()"),
    ] {
        let route = item(&stdlib, &format!("pub fn {name}"));
        assert!(route.contains("NativeOutcome::YieldingBifStart"));
        assert!(route.contains(start));
        assert!(!route.contains("Term"));
    }
    let cmp = read(root.join("crates/dreamvm-bif-erlang/src/cmp.rs"));
    let purpose = item(&cmp, "const fn purpose(self)");
    assert!(purpose.contains("Self::Maximum"));
    assert!(purpose.contains("Self::Minimum"));
    assert!(purpose.contains("YieldingSemanticPurpose::ArithmeticOrder"));
    let resume = item(
        &cmp,
        "impl YieldingBifContinuation for ComparisonContinuation",
    );
    assert!(resume.contains("ComparisonTerminal::Root(root)"));
    assert!(resume.contains("context.return_root(root)?"));
}

#[test]
fn yielding_pair_is_inventoried_and_refreshed_after_collection() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let yielding = &interp[interp
        .find("impl ResidentYieldingBif")
        .expect("selected yielding holder implementation remains present")..];
    let visitor = item(yielding, "fn visit_roots_mut<'roots>(");
    assert!(visitor.contains("postcollection_left_category_ordinal"));
    assert!(visitor.contains("postcollection_right_category_ordinal"));
    assert!(visitor.contains("for root in &mut self.semantic_pair.semantic_roots"));
    assert!(visitor.contains("retain_semantic_pair("));
    let driver = item(
        &interp,
        "pub fn start_or_resume_resident_yielding_semantic_pair(",
    );
    assert!(driver.contains("PreparedMapUpdateResidentRootSet::new("));
    assert!(driver.contains("start_or_resume_map_update_semantic_pair("));
    assert!(driver.contains("Some(0)"));
    assert!(driver.contains("Some(1)"));

    let gc = read(root.join("crates/dreamvm-gc/src/heap.rs"));
    let post = item(
        &gc,
        "pub struct ProcessRegionYieldingSemanticPairPostCollection",
    );
    assert!(post.contains("left_category_ordinal"));
    assert!(post.contains("right_category_ordinal"));
    let post_collection = &gc[gc
        .find("impl<'roots> ProcessRegionPostCollection<'roots>")
        .expect("process-region postcollection implementation remains present")..];
    let run = item(post_collection, "fn run(");
    let capability_selection = run
        .find("if self.yielding_map_snapshots.is_empty()")
        .expect("lexical capability is selected only for yielding map snapshots");
    let snapshot_refresh = run
        .find("refresh_lexical_map_update_candidate_semantics_after_collection(")
        .expect("yielding map snapshots retain their lexical refresh");
    let pair_start = run
        .find("if let Some(pair) = self.yielding_semantic_pair")
        .expect("yielding semantic-pair refresh remains separate");
    assert!(capability_selection < snapshot_refresh);
    assert!(snapshot_refresh < pair_start);
    let pair = &run[pair_start..];
    assert!(pair.contains("refresh_map_update_candidate_semantics_after_collection("));
    assert!(pair.contains("&[left, right]"));
    assert!(!pair.contains("yielding_map_capability"));
}

#[test]
fn scheduler_services_every_need_without_semantic_replay() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let driver = item(&kernel, "fn advance_semantic_pair(");
    for required in [
        "NeedPairCapacity",
        "NeedBindingCapacity",
        "NeedResidentIdentityCapacity",
        "NeedHybridScheduleCapacity",
        "NeedResidentSemanticRoot",
        "RetireDuplicateResidentRoot",
        "ReadyOrder",
        "finish_resident_yielding_semantic_pair()",
    ] {
        assert!(
            driver.contains(required),
            "missing scheduler step: {required}"
        );
    }
    assert!(driver.contains("with_running_root_inventory("));
    assert!(driver.contains("fulfill_yielding_semantic_pair_root("));
    assert!(driver.contains("cancel_resident_yielding_semantic_pair_root("));

    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let fulfill = item(&inventory, "fn fulfill_yielding_semantic_pair_root(");
    assert!(fulfill.contains("RootCategory::YieldingBif"));
    assert!(fulfill.contains("source_category_ordinal()"));
    assert!(fulfill.contains("target_category_ordinal()"));
}

#[test]
fn every_opcode_site_preserves_destination_fail_and_tail_state() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));

    let opcode = item(&interp, "fn dispatch_resident_stateless_opcode(");
    assert!(opcode.contains("ResidentStatelessBifSite::GcBif"));
    assert!(opcode.contains("ResidentStatelessBifSite::Bif"));
    assert!(opcode.contains("destination,"));
    assert!(opcode.contains("fail,"));
    assert!(opcode.contains("false,"));
    assert!(opcode.contains("finish_resident_stateless_bif_replay()"));

    let direct = item(&interp, "pub fn finish_direct_process_bif_yielding(");
    assert!(direct.contains("install_yielding_bif_from_x_prefix("));
    assert!(direct.contains("self.yielding_bif_dst = call.destination"));
    assert!(direct.contains("self.yielding_bif_fail = call.fail"));
    assert!(direct.contains("if call.tail"));
    assert!(direct.contains("self.direct_tail_return_after_yielding = true"));
    assert!(direct.contains("self.advance_direct_process_bif_call(&call)"));

    let advance = item(&interp, "fn advance_direct_process_bif_call(");
    assert!(advance.contains("ResidentStatelessBifSite::CallExt"));
    assert!(advance.contains("ResidentStatelessBifSite::Bif"));
    assert!(advance.contains("ResidentStatelessBifSite::GcBif"));
    assert!(advance.contains("ResidentStatelessBifSite::CallExtOnly"));
    assert!(advance.contains("call.continuation_ip"));
    assert!(advance.contains("self.direct_tail_return_pending = true"));

    let replay = item(&interp, "fn finish_resident_stateless_bif_replay(");
    assert!(replay.contains("install_yielding_bif_from_arguments("));
    assert!(replay.contains("self.process.yielding_bif_dst = holder.destination"));
    assert!(replay.contains("self.process.yielding_bif_fail = holder.fail"));
    assert!(replay.contains("if !holder.tail"));

    let apply = item(&interp, "fn op_apply(");
    assert!(apply.contains("DispatchSite::Apply"));
    let apply_last = item(&interp, "fn op_apply_last(");
    assert!(apply_last.contains("DispatchSite::ApplyLast"));
}
