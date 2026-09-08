//! Structural guard for selected map-update admission and ordering.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate directory has a crates parent")
        .parent()
        .expect("crates directory has a workspace parent")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body opens");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body closes: {declaration}")
}

#[test]
fn holder_retains_only_qualified_loci_and_process_roots() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let holder = declaration_body(&interp, "struct ResidentMapUpdateHolder");
    for required in [
        "generation: core::num::NonZeroU64",
        "resume_ip: usize",
        "next_ip: usize",
        "owner: ExecutionModuleDispatchBorrow",
        "operation: ResidentMapUpdateOperation",
        "fail_ip: Option<usize>",
        "live: usize",
        "y_extent: usize",
        "source: ResidentMapUpdateOperandLocus",
        "resolved_source_role: Option<usize>",
        "resident_coordinates: Box<[Register]>",
        "activated_values: Box<[ModuleValue]>",
        "destination_root_ordinal: usize",
        "roots: Box<[ProcessWord]>",
        "semantic_roots: Vec<ProcessWord>",
        "semantic_root_admission: Option<usize>",
        "result: ProcessWord",
        "flat_promotion_hashes: Vec<u64>",
        "flat_promotion_roles: Vec<usize>",
        "flat_promotion_order: Vec<usize>",
        "pair_order: Box<[usize]>",
        "pair_scratch: Box<[usize]>",
        "selections: Vec<ResidentMapUpdateSelection>",
    ] {
        assert!(holder.contains(required), "holder lost {required}");
    }
    for forbidden in [
        "Term",
        "OffHeapTerm",
        "PersistentRoot",
        "PersistentMapStore",
        "flat_semantics",
    ] {
        assert!(
            !holder.contains(forbidden),
            "holder must not retain {forbidden}"
        );
    }

    let request = declaration_body(&interp, "pub struct MapUpdateSettlementRequest");
    assert!(request.contains("generation: core::num::NonZeroU64"));
    assert!(request.contains("resume_ip: usize"));
    assert!(request.contains("live: usize"));
    assert!(request.contains("y_extent: usize"));
    assert!(request.contains("owner: ExecutionModuleDispatchBorrow"));
    assert!(!request.contains("ProcessWord"));
}

#[test]
fn admission_deduplicates_aliases_and_revalidates_the_exact_instruction() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let admit = declaration_body(&interp, "fn admit_selected_map_update(");
    for required in [
        "pairs.is_empty()",
        "operation == ResidentMapUpdateOperation::Assoc && fail != Label::NO_FAIL",
        "pairs.len() > 1",
        "!matches!(key, Operand::Literal(_))",
        "resident_coordinates.contains(register)",
        "activated_values.contains(value.as_ref())",
        "admit_operand(source)?",
        "admit_operand(&Operand::Register(destination))?",
        "position(|coordinate| *coordinate == destination)",
        "roots.push(self.process.resident_process_word(*coordinate)?)",
        "result: self.process.nil_word",
        "validate_selected_map_update(",
    ] {
        assert!(admit.contains(required), "admission lost {required}");
    }

    let validate = declaration_body(&interp, "fn validate_selected_map_update(");
    assert!(validate.contains("let prepoint_semantic_stage = matches!("));
    assert!(validate.contains("ResidentMapUpdateStage::Ordering(_)"));
    assert!(validate.contains("ResidentMapUpdateStage::Grouping { .. }"));
    assert!(validate.contains("ResidentMapUpdateStage::Hash { .. }"));
    assert!(validate.contains("ResidentMapUpdateStage::Query { .. }"));
    assert!(validate.contains("let invalid_result_state = match ("));
    assert!(validate.contains("holder.current_result_semantic_ordinal"));
    assert!(validate.contains("(false, false, false, None)"));
    assert!(validate.contains("(true, true, false, Some(ordinal))"));
    assert!(validate.contains("(true, false, true, None)"));
    assert!(validate.contains("ordinal != holder.semantic_root_prefix"));
    assert!(validate.contains("holder.result == self.process.nil_word"));
    assert!(validate.contains("holder.result != self.process.nil_word"));
    assert!(validate.contains("!holder.candidate_semantics.is_clear()"));
    for required in [
        "self.process.ip != holder.resume_ip",
        "holder.operation != operation",
        "holder.fail != fail",
        "holder.fail_ip != fail_ip",
        "holder.next_ip != next_ip",
        "holder.live != live",
        "holder.y_extent != self.process.y_top",
        "holder.destination != destination",
        "prepared_operand_destination_matches(destination, holder.dst)",
        "holder.roots.len() != holder.resident_coordinates.len()",
        "holder.pairs.len() != pairs.len()",
        "selected_map_update_locus_matches(holder, source, holder.source)",
        "selected_map_update_locus_matches(holder, expected_key, *key)",
        "selected_map_update_locus_matches(holder, expected_value, *value)",
        "owner.activated_module().operand(value).is_err()",
        "holder.pair_order.iter().any(|index| *index >= pairs.len())",
        "holder.destination_root_ordinal >= holder.roots.len()",
        "holder.owner.same_dispatch_owner(owner)",
    ] {
        assert!(
            validate.contains(required),
            "retry validation lost {required}"
        );
    }
}

#[test]
fn ordering_is_stable_resumable_and_reads_rewritten_holder_roots() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let admit = declaration_body(&interp, "fn admit_selected_map_update(");
    assert!(admit.contains("stage: ResidentMapUpdateStage::ClassifySource"));
    assert!(admit.contains("self.validate_selected_map_update("));
    assert!(admit.contains("InterpError::MapUpdateSettlementRequested"));
    assert!(!admit.contains("selected_semantic_pair_with_resident_operands"));

    let initial_pair = declaration_body(&interp, "fn start_or_resume_map_update_initial_pair(");
    assert!(initial_pair.contains("start_or_resume_map_update_semantic_pair("));
    assert!(initial_pair.contains("PreparedLexicalSemanticPurpose::LoaderMapKeyOrder"));
    assert!(initial_pair.contains("PreparedLexicalSemanticPurpose::ExactEquality"));
    assert!(initial_pair.contains("PreparedLexicalSemanticOperandRef::Resident"));
    assert!(initial_pair.contains("PreparedLexicalSemanticOperandRef::Activated"));
    for progress in [
        "NeedPairCapacity",
        "NeedBindingCapacity",
        "NeedResidentSemanticRoot",
        "NeedResidentIdentityCapacity",
        "NeedHybridScheduleCapacity",
        "RetireDuplicateResidentRoot",
    ] {
        assert!(
            initial_pair.contains(progress),
            "initial semantic pair lost {progress}"
        );
    }
    let ready_equal = initial_pair
        .find("if purpose == PreparedLexicalSemanticPurpose::ExactEquality")
        .expect("grouping equality terminal remains purpose-bound");
    let grouping = initial_pair[ready_equal..]
        .find("holder.advance_grouping(equal)?")
        .map(|offset| ready_equal + offset)
        .expect("grouping terminal advances the holder");
    assert!(initial_pair[ready_equal..grouping].contains("holder.candidate_semantics.clear()"));
    let ready_order = initial_pair
        .find("if purpose == PreparedLexicalSemanticPurpose::LoaderMapKeyOrder")
        .expect("ordering terminal remains purpose-bound");
    let ordering = initial_pair[ready_order..]
        .find("holder.advance_ordering(order != core::cmp::Ordering::Greater)?")
        .map(|offset| ready_order + offset)
        .expect("ordering terminal advances the holder");
    assert!(initial_pair[ready_order..ordering].contains("holder.candidate_semantics.clear()"));

    let settlement = declaration_body(&interp, "pub fn start_or_resume_map_update_settlement(");
    assert!(settlement.contains("ResidentMapUpdateStage::Ordering(_)"));
    assert!(settlement.contains("ResidentMapUpdateOrderingAction::Copy { from_left }"));
    assert!(settlement.contains("ResidentMapUpdateOrderingAction::Compare { left, right }"));
    assert!(settlement.contains("holder.advance_ordering(from_left)?"));
    assert!(settlement.contains("ResidentMapUpdateStage::Grouping { group_start, probe }"));
    assert!(settlement.contains("PreparedLexicalSemanticPurpose::LoaderMapKeyOrder"));
    assert!(settlement.contains("PreparedLexicalSemanticPurpose::ExactEquality"));

    let advance = declaration_body(&interp, "fn advance_ordering(");
    assert!(advance.contains(".pair_order"));
    assert!(advance.contains(".get(source)"));
    assert!(advance.contains(".pair_scratch"));
    assert!(advance.contains(".get_mut(state.output)"));
    assert!(advance.contains("self.normalize_ordering()"));

    let group = declaration_body(&interp, "fn advance_grouping(");
    assert!(group.contains("pair_position: probe"));
    assert!(group.contains(".checked_sub(1)"));
    assert!(group.contains("next_position: probe"));

    let selected = declaration_body(&interp, "fn advance_selected_map_update_group(");
    assert!(selected.contains("ResidentMapUpdateOperation::Exact && candidate.is_none()"));
    assert!(selected.contains(
        "holder.enter_failure(ResidentMapUpdateExceptionKind::BadKey { pair_position })?"
    ));
    assert!(selected.contains("holder.selections.push"));
    assert!(selected.contains("ResidentMapUpdateSelectedRoute::FlatMembership"));
    assert!(selected.contains("ResidentMapUpdateSelectedRoute::ActivatedMembership"));
    assert!(selected.contains("ResidentMapUpdateSelectedRoute::HamtCandidate(candidate)"));
    assert!(selected.contains("group_start: next_position"));
    assert!(selected.contains("holder.stage = ResidentMapUpdateStage::Validated"));

    let raw = read("crates/dreamvm-interp/src/dispatch/maps.rs");
    for function in ["put_map_assoc", "put_map_exact"] {
        let declaration = format!("pub(crate) fn {function}");
        let at = raw.find(&declaration).expect("default map updater remains");
        let prefix = &raw[at.saturating_sub(80)..at];
        assert!(
            prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected build must not compile the raw {function} authority"
        );
    }
    assert!(
        raw.contains("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]\nmod tests")
    );
}

#[test]
fn root_enumeration_keeps_inputs_and_result_in_one_category() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    assert!(interp.contains("Self::ResidentMapUpdate,"));
    assert!(interp.contains("pub const ALL: [Self; 21]"));
    assert!(interp.contains("for root in roots"));
    assert!(interp.contains("for root in semantic_roots"));
    assert!(interp.contains(
        "InterpreterExecutionRootRole::ResidentMapUpdate,\n                        result"
    ));
    assert!(interp.contains("retain_map_update(\n                        generation.get()"));
    assert!(interp.contains(".checked_add(holder.semantic_roots.len())"));
    assert!(interp.contains(".and_then(|count| count.checked_add(1))"));

    let prepare = declaration_body(
        &interp,
        "pub fn prepare_map_update_semantic_root_admission(",
    );
    assert!(prepare.contains("holder.semantic_root_admission.is_some()"));
    assert!(prepare.contains("holder.semantic_root_admission = Some(semantic_ordinal)"));
    let finish = declaration_body(&interp, "pub fn finish_map_update_semantic_root_admission(");
    assert!(finish.contains(
        "admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())"
    ));
    assert!(finish.contains("holder.semantic_root_admission != Some(admission.semantic_ordinal)"));
    assert!(
        finish
            .contains("admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Fulfilled")
    );
    let cancel = declaration_body(&interp, "pub fn cancel_map_update_semantic_root_admission(");
    assert!(cancel.contains("holder.semantic_root_admission != Some(admission.semantic_ordinal)"));
    assert!(
        cancel.contains("admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending")
    );
    assert!(cancel.contains("holder.semantic_roots.pop()"));

    let abort = declaration_body(&interp, "pub fn abort_map_update_settlement(");
    assert!(abort.contains(".get(holder.destination_root_ordinal)"));
    assert!(abort.contains("prepared_operand_destination_slot(destination)"));
    assert!(abort.contains("self.resident_map_update = None"));

    let inventory = read("crates/dreamvm-sched/src/root_inventory.rs");
    assert!(inventory.contains("ResidentMapUpdate => (MutableSlots, \"resident_map_update\")"));
    assert!(inventory.contains(
        "InterpreterExecutionRootRole::ResidentMapUpdate,\n                RootCategory::ResidentMapUpdate,"
    ));
    assert!(inventory.contains(
        "InterpreterExecutionRootRole::ResidentMapUpdate => RootCategory::ResidentMapUpdate"
    ));
}

#[test]
fn collection_refreshes_the_exact_map_update_workspace_after_root_rewrite() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let visit = declaration_body(&interp, "pub fn visit_execution_roots_mut<'roots>(");
    let roots = visit
        .find("for root in roots")
        .expect("operand roots are visited");
    let semantics = visit
        .find("for root in semantic_roots")
        .expect("semantic roots are visited");
    let result = visit
        .find("InterpreterExecutionRootRole::ResidentMapUpdate,\n                        result")
        .expect("the separate result is visited");
    let retain = visit
        .find("retain_map_update(\n                        generation.get()")
        .expect("the exact workspace authority is retained");
    assert!(roots < semantics && semantics < result && result < retain);

    let inventory = read("crates/dreamvm-sched/src/root_inventory.rs");
    let parts = declaration_body(
        &inventory,
        "pub(crate) fn into_process_region_collection_parts(",
    );
    for required in [
        "ranges.ranges[RootCategory::ResidentMapUpdate.index()]",
        "authority.update_generation",
        "authority.roots_len",
        "authority.semantic_roots_len",
        "authority.workspace",
        "assert_eq!(\n                    range.len, 0",
    ] {
        assert!(parts.contains(required), "collection parts lost {required}");
    }

    let gc = read("crates/dreamvm-gc/src/heap.rs");
    let post = declaration_body(&gc, "impl<'roots> ProcessRegionPostCollection<'roots>");
    for required in [
        "roots_len\n            .checked_add(semantic_roots_len)",
        ".and_then(|count| count.checked_add(1))",
        "category.split_at(map_update.roots_len)",
        "tail.split_at(map_update.semantic_roots_len)",
        "result.len(),\n            1",
        "refresh_map_update_candidate_semantics_after_collection(",
    ] {
        assert!(
            post.contains(required),
            "postcollection hook lost {required}"
        );
    }
    let collect = declaration_body(&gc, "fn collect_region_set_roots(");
    let rewrite = collect
        .find("for (slot, word) in roots.slots_mut().zip(words.iter().copied())")
        .expect("collector rewrites admitted slots");
    let refresh = collect
        .find("post_collection.run(&self.region_set, lease, &words)")
        .expect("collector refreshes retained semantic identity");
    let accounting = collect
        .find("let report = commit.report")
        .expect("collector finalizes accounting");
    assert!(rewrite < refresh && refresh < accounting);

    let run_loop = read("crates/dreamvm-sched/src/run_loop/mod.rs");
    let kernel = read("crates/dreamvm-sched/src/process_kernel.rs");
    assert_eq!(
        run_loop
            .matches("inventory.into_process_region_collection_parts()")
            .count(),
        2
    );
    assert_eq!(
        kernel
            .matches("inventory.into_process_region_collection_parts()")
            .count(),
        2
    );
}

#[test]
fn query_actions_preserve_retry_and_fail_closed_root_admission() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let action = declaration_body(&interp, "pub enum MapUpdateSettlementAction");
    for variant in [
        "Service { allocation_retry: bool }",
        "NeedResidentSemanticRoot",
        "NeedActivatedOperand",
        "NeedPointInstall",
        "QueryReady",
        "BadKey",
        "BadMap",
    ] {
        assert!(action.contains(variant), "action lost {variant}");
    }
    assert!(
        interp.contains("#[must_use = \"a selected map-update action must settle or retire\"]")
    );
    assert!(interp.contains("pub struct MapUpdateActivatedOperandAdmission"));

    let scheduler = read("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = declaration_body(&scheduler, "pub(crate) fn settle_running_map_update(");
    assert!(settle.contains("Err(Failure::Allocation)"));
    assert!(!settle.contains("Failure::Allocation | Failure::RootInventory"));
    assert!(settle.contains("Action::Service { allocation_retry }"));
    assert!(settle.contains("RunningMapUpdateSettlement::Retry { allocation_retry }"));
    assert!(settle.contains("PreparedMapUpdateSemanticPlanRejection::Allocation"));
    assert!(settle.contains("cancel_map_update_semantic_root_admission(admission)"));
    assert!(settle.contains("Action::NeedActivatedOperand"));
    assert!(settle.contains("Action::NeedPointInstall"));
    assert!(settle.contains("inventory.install_map_update_point("));
    assert!(settle.contains("PointFailure::RootScratchAllocationFailure"));
    assert!(settle.contains("PointRejection::Allocation"));
    assert!(settle.contains("finish_map_update_point_install(&request, selection)"));
    assert!(settle.contains("admission.restore_unfulfilled()"));
    assert!(settle.contains("cancel_map_update_activated_operand_admission(admission)"));
    assert!(settle.contains("RegionSetFragmentInstallRejection::AllocationFailure"));
    assert!(settle.contains("!failure.retirement_incident"));
    assert!(settle.contains("abort_map_update_settlement(request)"));

    let drive = declaration_body(&interp, "pub fn start_or_resume_map_update_settlement(");
    let classify = drive
        .find("ResidentMapUpdateStage::ClassifySource")
        .expect("source classification remains the first selected stage");
    let validated = drive
        .find("ResidentMapUpdateStage::Validated")
        .expect("postquery validation remains explicit");
    assert!(classify < validated);
    assert!(drive[classify..].contains("holder.begin_key_processing()?"));
    assert!(
        drive[classify..].contains("holder.enter_failure(ResidentMapUpdateExceptionKind::BadMap)?")
    );
    assert!(drive.contains("PreparedMapUpdateSourceKind::NonMap"));
    assert!(drive.contains("PreparedMapUpdateSourceKind::Flat"));
    assert!(interp.contains("Some(PreparedMapUpdateSourceKind::Hamt)"));
    assert!(drive.contains("start_or_resume_activated_map_update_query"));
    assert!(drive.contains("ResidentMapUpdateStage::Validated"));
    assert!(drive.contains("prepare_map_update_activated_operand_admission("));
    assert!(drive.contains("next_unresolved_effective_activated_ordinal"));
    assert!(drive.contains("holder.semantic_roots.push(source)"));
    assert!(drive.contains("holder.current_result_semantic_ordinal = Some(ordinal)"));
    assert!(drive.contains("holder.result != self.nil_word"));
    assert!(drive.contains("holder.result_initialized = true"));
    assert!(drive.contains("prepare_resident_module_literal_batch"));
    assert!(drive.contains("ModuleLiteralValueBatchPreparationRejection::Storage"));
    assert!(drive.contains("allocation_retry: true"));
    assert!(drive.contains("start_or_resume_hamt_map_update_point"));
    assert!(drive.contains("ResidentMapUpdateStage::PointsComplete"));

    let finish_point = declaration_body(&interp, "pub fn finish_map_update_point_install(");
    assert!(finish_point.contains("holder.result = holder"));
    assert!(finish_point.contains(".semantic_roots\n                .get(current_ordinal)"));
    assert!(finish_point.contains("holder.semantic_roots.truncate(holder.semantic_root_prefix)"));
    assert!(finish_point.contains("holder.current_result_semantic_ordinal = None"));

    let point = declaration_body(&interp, "fn start_or_resume_hamt_map_update_point(");
    for required in [
        "map_update_candidate_route_report(",
        "ResidentMapUpdateStage::PointQuery",
        "ResidentMapUpdateStage::PointInsertion",
        "PreparedLexicalSemanticPurpose::TotalOrder",
        "MapUpdateSettlementAction::NeedPointInstall",
        "holder.operation == ResidentMapUpdateOperation::Exact",
    ] {
        assert!(point.contains(required), "point driver lost {required}");
    }
    assert!(point.contains("PreparedMapUpdatePointRoute::Overlay"));
    assert!(point.contains("PreparedMapUpdatePointRoute::Base"));
    assert!(point.contains("PreparedMapUpdatePointRoute::Missing"));

    let flat = declaration_body(&interp, "fn start_or_resume_flat_map_update_query(");
    let activated = declaration_body(&interp, "fn start_or_resume_activated_map_update_query(");
    for required in [
        "start_or_resume_map_update_semantic_pair(",
        "PreparedLexicalSemanticPurpose::MapMembership",
        "PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity",
        "PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity",
        "PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot",
        "PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity",
        "PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity",
        "try_reserve_pending_hybrid_schedule_capacity()",
        "MapUpdateSettlementFailure::InvalidInstruction",
        "allocation_retry: true",
    ] {
        assert!(flat.contains(required), "rooted Flat query lost {required}");
    }
    assert!(!flat.contains("PreparedLexicalSemanticWorkspaceRejection::PublicationChanged"));
    assert!(!flat.contains("PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged"));

    for required in [
        "start_or_resume_map_update_semantic_pair(",
        "PreparedLexicalSemanticPurpose::MapMembership",
        "Some(source_ordinal)",
        "PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity",
        "PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot",
        "PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity",
        "candidate_semantics.clear()",
        "allocation_retry: true",
    ] {
        assert!(
            activated.contains(required),
            "activated rooted query lost {required}"
        );
    }
    assert!(!activated.contains("PreparedLexicalSemanticWorkspaceRejection::PublicationChanged"));
    assert!(
        !activated.contains("PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged")
    );
    assert!(!activated.contains("prepare_resident_module_literal_batch"));
    assert!(!activated.contains("prepare_map_update_activated_operand_admission"));

    let finish = declaration_body(
        &interp,
        "pub fn finish_map_update_activated_operand_admission(",
    );
    assert!(finish.contains("resolved_activated_roles"));
    assert!(finish.contains("admission.activated_ordinal"));
    assert!(finish.contains("*target != self.nil_word"));
    assert!(finish.contains("holder.resolved_activated_roles[admission.activated_ordinal]"));
    assert!(
        finish.contains("holder.resolved_source_role = Some(admission.target_category_ordinal)")
    );
    assert!(!finish.contains("holder.source = ResidentMapUpdateOperandLocus"));

    let cancel = declaration_body(
        &interp,
        "pub fn cancel_map_update_activated_operand_admission(",
    );
    assert!(cancel.contains("holder.semantic_roots.pop()"));
    assert!(cancel.contains("holder.semantic_root_admission = None"));
}

#[test]
fn flat_point_promotion_retains_exact_witness_across_stopped_retries() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let point = declaration_body(&interp, "fn start_or_resume_flat_map_update_point(");
    for required in [
        "ResidentMapUpdateStage::PointFlatQuery",
        "ResidentMapUpdateStage::PointFlatInsertion",
        "ResidentMapUpdateStage::PointFlatPromotionHash",
        "ResidentMapUpdateStage::PointFlatPromotionOrder",
        "prepare_map_update_flat_key_root_need(",
        "start_or_resume_map_update_rooted_hash(",
        "PreparedLexicalSemanticPurpose::FlatMapKeyOrder",
        "PreparedLexicalSemanticPurpose::TotalOrder",
        "try_reserve_pending_hybrid_schedule_capacity()",
        "PreparedMapUpdatePointRoute::FlatReplace",
        "PreparedMapUpdatePointRoute::FlatInsert",
        "PreparedMapUpdatePointRoute::FlatPromote",
    ] {
        assert!(
            point.contains(required),
            "Flat point driver lost {required}"
        );
    }
    let install = declaration_body(&interp, "fn start_or_resume_hamt_map_update_point(");
    assert!(install.contains("PreparedMapUpdateFlatPromotion::new("));
    assert!(install.contains("hashes, order, pair_count"));
    assert!(install.contains("MapUpdateSettlementAction::NeedPointInstall {"));
    let insertion = point
        .find("let ResidentMapUpdateStage::PointFlatInsertion")
        .expect("Flat insertion state remains explicit");
    let reserve = point[insertion..]
        .find("holder.reserve_flat_promotion(pair_count)")
        .map(|offset| insertion + offset)
        .expect("full Flat promotion reserves before ordering");
    let compare = point[insertion..]
        .find("PreparedLexicalSemanticPurpose::FlatMapKeyOrder")
        .map(|offset| insertion + offset)
        .expect("Flat insertion uses OTP key ordering");
    assert!(
        reserve < compare,
        "promotion capacity must precede charged ordering"
    );
    assert!(
        point
            .matches("try_reserve_pending_hybrid_schedule_capacity()")
            .count()
            >= 3
    );
    assert!(point.contains("holder.flat_promotion_hashes.push(hash)"));
    assert!(point.contains("holder.flat_promotion_order.swap(cursor, cursor - 1)"));
    assert!(point.contains("holder.flat_promotion_roles.clear()"));
    assert!(point.contains("holder.clear_point_semantic_suffix()?"));

    let restore = declaration_body(&interp, "pub fn restore_map_update_flat_promotion(");
    for required in [
        "PreparedMapUpdatePointRoute::FlatPromote",
        "promotion.into_parts()",
        "hashes.len() != pair_count",
        "order.len() != pair_count.saturating_add(1)",
        "holder.flat_promotion_hashes = hashes",
        "holder.flat_promotion_order = order",
    ] {
        assert!(
            restore.contains(required),
            "promotion restore lost {required}"
        );
    }

    let kernel = read("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = declaration_body(&kernel, "pub(crate) fn settle_running_map_update(");
    for required in [
        "let mut promotion_slot = Some(promotion)",
        "promotion_slot\n                            .take()",
        "PointFailure::RootScratchAllocationFailure { promotion }",
        "PointRejection::Allocation",
        "failure.receipt.take_flat_promotion()",
        "restore_map_update_flat_promotion(",
        "a refused outer inventory did not consume promotion",
    ] {
        assert!(
            settle.contains(required),
            "promotion transport lost {required}"
        );
    }
}

#[test]
fn success_and_failure_terminals_preserve_the_atomic_holder_contract() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let finish = declaration_body(&interp, "pub fn finish_map_update_settlement(");
    for required in [
        "holder.stage != ResidentMapUpdateStage::PointsComplete",
        "holder.semantic_roots.len() != holder.semantic_root_prefix",
        "holder.semantic_root_admission.is_some()",
        "!holder.candidate_semantics.is_clear()",
        "prepared_operand_destination_matches(holder.destination, holder.dst)",
        "*self.prepared_operand_destination_slot(destination) = result",
        "self.ip = next_ip",
        "self.resident_map_update = None",
    ] {
        assert!(
            finish.contains(required),
            "success terminal lost {required}"
        );
    }

    let enter_failure = declaration_body(&interp, "fn enter_failure(");
    for required in [
        "self.candidate_semantics.clear()",
        "self.semantic_roots.truncate(self.semantic_root_prefix)",
        "self.resident_candidate_root = None",
        "self.semantic_plan = None",
    ] {
        assert!(
            enter_failure.contains(required),
            "failure transition lost {required}"
        );
    }

    let settle_failure = declaration_body(&interp, "pub fn settle_map_update_failure(");
    for required in [
        "holder.failure_is_clean()",
        "holder.failure_locus(failure)?",
        "holder.fail_ip",
        "*self.prepared_operand_destination_slot(destination) = restored",
        "self.ip = fail_ip",
        "self.resident_map_update = None",
        "ResidentExceptionRootSelection::map_update_root(",
        "ResidentExceptionRootSelection::map_update_activated(",
        "ResidentMapUpdateExceptionKind::BadKey { .. } => \"badkey\"",
        "ResidentMapUpdateExceptionKind::BadMap => \"badmap\"",
        "Err(RegionSetTermBuildRejection::Allocation)",
        "MapUpdateFailureSettlement::RetryAllocation",
        "ResidentExceptionInstallMetadata::map_badkey()",
        "ResidentExceptionInstallMetadata::map_badmap()",
    ] {
        assert!(
            settle_failure.contains(required),
            "failure terminal lost {required}"
        );
    }
    assert!(settle_failure.contains("holder.activated_values.get(activated_ordinal)"));

    let request_exception =
        declaration_body(&interp, "fn request_resident_exception_materialization(");
    for required in [
        "let retire_map_update = roots.map_update_generation()",
        "let map_update_failure = roots.map_update_failure()",
        ".failure_locus(failure)",
        "holder.fail != Label::NO_FAIL",
        "holder.failure_is_clean()",
        "retire_map_update",
        "map_update_failure",
    ] {
        assert!(
            request_exception.contains(required),
            "exception request lost {required}"
        );
    }

    let retry = declaration_body(
        &interp,
        "pub fn retry_map_update_exception_materialization(",
    );
    assert!(retry.contains("pending_resident_exception_materialization\n            .take()"));
    assert!(retry.contains("self.validate_map_update_exception_holder(generation, failure)"));
    assert!(!retry.contains("self.resident_map_update = None"));

    for declaration in [
        "pub fn abort_resident_exception_materialization(",
        "pub fn finish_resident_exception_materialization(",
    ] {
        let body = declaration_body(&interp, declaration);
        assert!(body.contains("pending.retire_map_update"));
        assert!(body.contains("self.retire_map_update_exception_holder(generation, failure)?"));
    }

    let inventory = read("crates/dreamvm-sched/src/root_inventory.rs");
    let root_map = declaration_body(
        &inventory,
        "pub(crate) fn resident_exception_term_build_root_map(",
    );
    assert!(root_map.contains("selection.map_update_generation().is_some()"));
    assert!(root_map.contains("RootCategory::ResidentMapUpdate"));
    assert!(root_map.contains("selection.map_update_root_ordinal()"));

    let kernel = read("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = declaration_body(&kernel, "pub(crate) fn settle_running_map_update(");
    assert!(settle.contains("Action::BadKey | Action::BadMap"));
    assert!(settle.contains("settle_map_update_failure(&request)"));
    assert!(settle.contains("install_running_resident_exception_materialization("));
    assert!(settle.contains("MapUpdateFailureSettlement::Branched"));
    assert!(settle.contains("MapUpdateFailureSettlement::RetryAllocation"));
    assert!(!settle.contains("RunningMapUpdateSettlement::BadKey"));
    assert!(!settle.contains("RunningMapUpdateSettlement::BadMap"));
    let install_exception = declaration_body(
        &kernel,
        "pub(crate) fn install_running_resident_exception_materialization(",
    );
    assert!(install_exception.contains("let retains_map_update = request.retains_map_update()"));
    assert!(install_exception.contains("retry_map_update_exception_materialization(request)"));

    let run_loop = read("crates/dreamvm-sched/src/run_loop/mod.rs");
    let map_arm_start = run_loop
        .find("Err(InterpError::MapUpdateSettlementRequested { request })")
        .expect("run loop consumes map-update settlement");
    let map_arm_end = run_loop[map_arm_start..]
        .find("Err(InterpError::WritableConstructionSettlementRequested { request })")
        .map(|offset| map_arm_start + offset)
        .expect("map arm ends before writable settlement");
    let map_arm = &run_loop[map_arm_start..map_arm_end];
    assert!(map_arm.contains("RunningMapUpdateSettlement::Continue"));
    assert!(map_arm.contains("RunningMapUpdateSettlement::Completed"));
    assert!(map_arm.contains("RunningMapUpdateSettlement::ExceptionFatal"));
    assert!(map_arm.contains("RunningMapUpdateSettlement::Fatal"));
    assert!(map_arm.contains("active_kernel.complete_lexical_semantic_service()"));
    assert!(map_arm.contains("lexical_semantic_service_attempt()"));
    assert!(map_arm.contains("finish_slot!(RunResult::Waiting(erl_pid))"));
    assert!(map_arm.contains("install_running_resident_transaction_failure("));
    let lexical_failure_start = run_loop
        .find("Err(InterpError::LexicalSemanticFailure(_))")
        .expect("run loop consumes semantic failure");
    let lexical_failure_end = run_loop[lexical_failure_start..]
        .find("Err(InterpError::ResidentReceiveService")
        .map(|offset| lexical_failure_start + offset)
        .expect("semantic failure arm ends before receive service");
    assert!(
        run_loop[lexical_failure_start..lexical_failure_end]
            .contains("abort_active_map_update_semantic_failure()")
    );

    let error = read("crates/dreamvm-error/src/exception.rs");
    let badmap = declaration_body(&error, "pub fn map_badmap()");
    let badkey = declaration_body(&error, "pub fn map_badkey()");
    assert!(badmap.contains("Self::map_error(18)"));
    assert!(badkey.contains("Self::map_error(19)"));
}

#[test]
fn inline_cleanup_retires_only_the_exact_callee_holder() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let ready = declaration_body(&interp, "fn retire_inline_map_update_request(");
    for required in [
        "holder.generation != request.generation",
        "holder.resume_ip != request.resume_ip",
        "holder.resume_ip != inline_resume_ip",
        "holder.owner.same_dispatch_owner(&request.owner)",
        "holder.owner.same_dispatch_owner(inline_owner)",
        "self.resident_map_update = None",
    ] {
        assert!(ready.contains(required), "ready cleanup lost {required}");
    }
    for stage in [
        "ResidentMapUpdateStage::ClassifySource",
        "ResidentMapUpdateStage::Ordering(_)",
        "ResidentMapUpdateStage::Grouping { .. }",
        "ResidentMapUpdateStage::Query { .. }",
        "ResidentMapUpdateStage::Selected { .. }",
        "ResidentMapUpdateStage::BadKey { .. }",
        "ResidentMapUpdateStage::Validated",
        "ResidentMapUpdateStage::PointStart { .. }",
        "ResidentMapUpdateStage::PointQuery { .. }",
        "ResidentMapUpdateStage::PointInsertion { .. }",
        "ResidentMapUpdateStage::PointFlatQuery { .. }",
        "ResidentMapUpdateStage::PointFlatInsertion { .. }",
        "ResidentMapUpdateStage::PointFlatPromotionHash { .. }",
        "ResidentMapUpdateStage::PointFlatPromotionOrder { .. }",
        "ResidentMapUpdateStage::PointReady { .. }",
        "ResidentMapUpdateStage::PointsComplete",
        "ResidentMapUpdateStage::BadMap",
    ] {
        assert!(ready.contains(stage), "ready cleanup lost {stage}");
    }
    assert!(!ready.contains("prepared_operand_destination_slot"));

    let unpublished = declaration_body(&interp, "fn retire_inline_map_update_unpublished(");
    assert!(unpublished.contains("holder.resume_ip != inline_resume_ip"));
    assert!(unpublished.contains("holder.owner.same_dispatch_owner(inline_owner)"));
    assert!(unpublished.contains("ResidentMapUpdateStage::ClassifySource"));
    assert!(unpublished.contains("ResidentMapUpdateStage::Ordering(_)"));
    assert!(unpublished.contains("ResidentMapUpdateStage::Grouping { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::Hash { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::Query { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::Selected { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::BadKey { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::Validated"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointStart { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointQuery { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointInsertion { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointFlatQuery { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointFlatInsertion { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointFlatPromotionHash { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointFlatPromotionOrder { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointReady { .. }"));
    assert!(unpublished.contains("ResidentMapUpdateStage::PointsComplete"));
    assert!(unpublished.contains("ResidentMapUpdateStage::BadMap"));
    assert!(unpublished.contains("self.resident_map_update = None"));
    assert!(!unpublished.contains("prepared_operand_destination_slot"));

    let contain = declaration_body(&interp, "fn contain_inline_apply_control<");
    assert!(contain.contains("InterpError::LexicalSemanticService { resume_ip, .. }"));
    assert!(contain.contains("if resume_ip == inline_resume_ip"));
    assert!(
        contain.contains("retire_inline_map_update_unpublished(inline_owner, inline_resume_ip)")
    );
    assert!(contain.contains("retire_inline_map_update_request("));
    assert!(!contain.contains("abort_map_update_settlement(request)"));
    assert_eq!(
        interp.matches("let inline_resume_ip = self.ip;").count(),
        3,
        "each recursive inline route snapshots the callee IP before caller restore"
    );

    let settlement = declaration_body(&interp, "pub fn start_or_resume_map_update_settlement(");
    let copy = settlement
        .find("ResidentMapUpdateOrderingAction::Copy { from_left }")
        .expect("merge copy action remains explicit");
    let copy_tail = &settlement[copy..];
    assert!(copy_tail.contains(".advance_ordering(from_left)?"));
    assert!(copy_tail.contains("charge_lexical_semantic_work(&mut self.fcalls, 1)"));
    assert!(copy_tail.contains("MapUpdateSettlementAction::Service"));
}
