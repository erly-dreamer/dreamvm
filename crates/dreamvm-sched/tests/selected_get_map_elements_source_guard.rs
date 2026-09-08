//! Source laws for selected sequential `get_map_elements` settlement.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, Operand, Register, lower};

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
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
    panic!("declaration body must close: {declaration}")
}

#[test]
fn yielding_workspace_keeps_only_revalidated_map_coordinates() {
    let term = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");
    let state = declaration_body(term, "struct PreparedGetMapElementsSelectionState");
    assert!(state.contains("matches: Vec<PreparedGetMapElementsMatchedValue>"));
    assert!(state.contains("values: Vec<PreparedGetMapElementsValueSelection>"));
    let matched = declaration_body(term, "struct PreparedGetMapElementsMatchedValue");
    assert!(matched.contains("PreparedLexicalSemanticObjectLocus"));
    for forbidden in [
        "RegionSetPinnedTerm",
        "PersistentMapPairRoot",
        "ExecutionWord",
    ] {
        assert!(!matched.contains(forbidden));
    }

    let finish = declaration_body(term, "pub fn finish_map_update_get_map_elements_selection(");
    let revalidate = finish
        .find("revalidate_get_map_elements_selection")
        .expect("final read revalidates publication and activation");
    let project = finish
        .find("prepare_get_map_elements_value_selection")
        .expect("final read projects every retained value");
    let take = finish
        .find("take_get_map_elements_selection")
        .expect("projection transfers one opaque batch");
    assert!(revalidate < project && project < take);
}

#[test]
fn interpreter_retains_the_source_and_publishes_only_the_current_pair() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let holder = declaration_body(interp, "struct ResidentGetMapElementsHolder");
    assert!(holder.contains("kind: ResidentMapQueryKind"));
    assert!(holder.contains("source: ResidentMapUpdateOperandLocus"));
    assert!(holder.contains("keys: Box<[ResidentMapUpdateOperandLocus]>"));
    assert!(holder.contains("roots: Box<[ProcessWord]>"));
    assert!(holder.contains("semantic_roots: Vec<ProcessWord>"));
    assert!(holder.contains("candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace"));
    assert!(holder.contains("next_pair: usize"));
    assert!(holder.contains("selection: Option<PreparedGetMapElementsSelectionBatch>"));
    assert!(holder.contains("missing: bool"));
    let visit = declaration_body(interp, "pub fn visit_execution_roots_mut");
    assert!(visit.contains("ResidentGetMapElementsSource"));
    assert!(visit.contains("for root in &mut holder.roots"));
    assert!(visit.contains("for root in &mut holder.semantic_roots"));
    assert!(visit.contains("retain_map_query("));

    let opcode = declaration_body(interp, "fn selected_get_map_elements(");
    let reserve = opcode
        .find("try_reserve_exact(pairs.len())")
        .expect("destination metadata is reserved before lookup");
    let destinations = opcode
        .find("reserve_operand_destination")
        .expect("every X or Y destination is preflighted");
    let holder_install = opcode
        .find("ResidentGetMapElementsHolder")
        .expect("lookup authority begins only after destination preflight");
    let request = opcode
        .find("InterpError::GetMapElementsSettlementRequested")
        .expect("the opcode emits only a source-free scheduler request");
    assert!(reserve < destinations && destinations < holder_install && holder_install < request);
    assert!(opcode.contains(".next_pair"));
    for forbidden in [
        "selected_semantic_pair(",
        "store_register",
        "write_process_word",
        "Term::",
        "OffHeapTerm",
    ] {
        assert!(!opcode.contains(forbidden));
    }

    let semantic = declaration_body(
        interp,
        "pub fn start_or_resume_get_map_elements_settlement(",
    );
    assert!(semantic.contains("start_or_resume_map_update_semantic_pair"));
    assert!(semantic.contains("PreparedLexicalSemanticPurpose::GetMapElements"));
    assert!(semantic.contains("PreparedLexicalSemanticPurpose::MapMembership"));
    assert!(semantic.contains("NeedResidentSemanticRoot"));
    assert!(semantic.contains("NeedHybridScheduleCapacity"));
    assert!(semantic.contains("RetireDuplicateResidentRoot"));
    assert!(semantic.contains("holder.missing = true"));
    assert!(semantic.contains("GetMapElementsSettlementAction::Completed"));
    assert!(semantic.contains("finish_map_update_get_map_elements_selection"));

    let commit = declaration_body(interp, "pub fn finish_get_map_elements_settlement(");
    let cardinality = commit
        .find("results.len() != 1")
        .expect("the opaque cohort covers exactly the current pair");
    let opcode_tail = commit
        .find("let destination = holder.destinations[holder.next_pair]")
        .expect("opcode publication begins after the selected-BIF result branch");
    let opcode_commit = &commit[opcode_tail..];
    let current = opcode_commit
        .find("holder.destinations[holder.next_pair]")
        .expect("publication selects only the current destination");
    let publish = opcode_commit
        .find("result.publish_into")
        .expect("the current value has one allocation-free publication tail");
    let pair_advance = opcode_commit
        .find("holder.next_pair = next_pair")
        .expect("the pair cursor advances only after publication");
    let advance = opcode_commit
        .find("self.ip = next_ip")
        .expect("the opcode advances only after the final pair");
    assert!(cardinality < opcode_tail);
    assert!(current < publish && publish < pair_advance);
    assert!(pair_advance < advance);

    let retry = declaration_body(interp, "pub fn retry_get_map_elements_settlement(");
    assert!(!retry.contains("self.resident_get_map_elements = None"));
    assert!(retry.contains("holder.selection.is_some()"));
    assert!(retry.contains("self.ip != request.resume_ip"));
    let has = declaration_body(interp, "fn selected_has_map_fields(");
    assert!(has.contains("ResidentMapQueryKind::HasMapFields"));
    assert!(has.contains("InterpError::GetMapElementsSettlementRequested"));
    assert!(!has.contains("selected_semantic_pair("));
    let has_finish = declaration_body(interp, "pub fn finish_has_map_fields_settlement(");
    assert!(has_finish.contains("holder.next_pair != holder.keys.len()"));
    assert!(has_finish.contains("self.ip = next_ip"));
    assert!(has_finish.contains("self.resident_get_map_elements = None"));

    let missing = declaration_body(interp, "pub fn settle_get_map_elements_failure(");
    let branch_ip = missing
        .find("self.ip = fail_ip")
        .expect("missing query branches to the pre-resolved label");
    let retire = missing[branch_ip..]
        .find("self.resident_get_map_elements = None")
        .expect("branch retires only after the destination prefix is preserved");
    assert!(retire > 0);
    assert!(missing.contains("prepare_get_map_elements_badmatch_plan"));
    assert!(missing.contains("RegionSetTermBuildRejection::Allocation"));
    assert!(missing.contains("request_get_map_elements_badmatch_materialization"));
    assert!(missing.contains("request_get_map_elements_activated_badmatch_materialization"));

    let abort = declaration_body(interp, "pub fn abort_get_map_elements_settlement(");
    assert!(abort.contains("self.resident_get_map_elements = None"));

    let exception_validate =
        declaration_body(interp, "fn validate_get_map_elements_exception_holder(");
    assert!(exception_validate.contains("holder.missing"));
    assert!(exception_validate.contains("holder.fail != Label::NO_FAIL"));
    assert!(exception_validate.contains("holder.candidate_semantics.is_clear()"));
    let exception_retry = declaration_body(
        interp,
        "pub fn retry_get_map_elements_exception_materialization(",
    );
    assert!(exception_retry.contains("validate_get_map_elements_exception_holder"));
    assert!(!exception_retry.contains("self.resident_get_map_elements = None"));

    let exception_finish =
        declaration_body(interp, "pub fn finish_resident_exception_materialization(");
    assert!(exception_finish.contains("pending.retire_get_map_elements"));
    assert!(exception_finish.contains("validate_get_map_elements_exception_holder"));
    assert!(exception_finish.contains("resident_get_map_elements"));
    let exception_abort =
        declaration_body(interp, "pub fn abort_resident_exception_materialization(");
    assert!(exception_abort.contains("pending.retire_get_map_elements"));
    assert!(exception_abort.contains("validate_get_map_elements_exception_holder"));
    let destination = declaration_body(interp, "fn prepared_operand_destination_slot(");
    assert!(destination.contains("ResidentOperandDestination::X"));
    assert!(destination.contains("ResidentOperandDestination::Y"));

    let inline = declaration_body(interp, "fn contain_inline_apply_control<");
    let request = inline
        .find("InterpError::GetMapElementsSettlementRequested { request }")
        .expect("inline containment recognizes the map-query request");
    let abort = inline[request..]
        .find("abort_get_map_elements_settlement(request)")
        .expect("inline containment retires the exact unpublished holder");
    let translate = inline[request + abort..]
        .find("suspended()")
        .expect("inline containment translates only after retirement");
    assert!(translate > 0);

    let roots = declaration_body(interp, "pub fn execution_root_counts(");
    assert!(roots.contains("ResidentGetMapElementsSource"));
    assert!(roots.contains("holder.roots.len()"));
    assert!(roots.contains("holder.semantic_roots.len()"));
    assert!(roots.contains("self.resident_get_map_elements.is_none()"));
}

#[test]
fn scheduler_installs_one_pair_or_retries_the_same_unpublished_pair() {
    let kernel = include_str!("../src/process_kernel.rs");
    let settlement = declaration_body(kernel, "install_running_get_map_elements_settlement(");
    let semantic = settlement
        .find("start_or_resume_get_map_elements_settlement")
        .expect("scheduler first drives the rooted semantic holder");
    let rooted = settlement
        .find("fulfill_get_map_elements_semantic_root")
        .expect("descendant admission joins the running inventory");
    let ready = settlement
        .find("Action::Ready => {}")
        .expect("only a completed value selection enters the install tail");
    let install_tail = &settlement[ready..];
    let take = install_tail
        .find("take_get_map_elements_selection")
        .expect("scheduler claims the exact retained batch");
    let inventory = install_tail
        .find("RootCountPlan::running")
        .expect("all current roots are inventoried before mutation");
    let install = install_tail
        .find("install_get_map_elements_selection")
        .expect("one fused heap transaction installs the current result");
    let retry = install_tail
        .find("retry_get_map_elements_settlement")
        .expect("precommit capacity failure retires the batch for replay");
    assert!(semantic < rooted && rooted < ready);
    assert!(take < inventory && inventory < install && install < retry);
    assert!(settlement.contains("Action::Completed"));
    assert!(settlement.contains("finish_has_map_fields_settlement"));
    assert!(settlement.contains("settle_get_map_elements_failure"));

    let exception = declaration_body(
        kernel,
        "pub(crate) fn install_running_resident_exception_materialization(",
    );
    assert!(exception.contains("request.retains_get_map_elements()"));
    assert!(exception.contains("retry_get_map_elements_exception_materialization"));

    let inventory = include_str!("../src/root_inventory.rs");
    let collection = declaration_body(
        inventory,
        "pub(crate) fn into_process_region_collection_parts(",
    );
    assert!(collection.contains("RootCategory::ResidentGetMapElementsSource"));
    assert!(collection.contains("with_map_query"));

    let run_loop = include_str!("../src/run_loop/mod.rs");
    let request = run_loop
        .find("InterpError::GetMapElementsSettlementRequested")
        .expect("the rootless request has one scheduler consumer");
    let selected = &run_loop[request..];
    let retry = selected
        .find("RunningGetMapElementsSettlement::Retry")
        .expect("the run loop recognizes the retry terminal");
    let unchanged = selected[retry..]
        .find("resume_ip: task.interp.ip")
        .expect("retry yields at the unchanged opcode IP");
    assert!(unchanged > 0);
}

#[test]
fn selected_map_access_bifs_share_one_rooted_query_and_typed_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let holder = declaration_body(interp, "struct ResidentGetMapElementsHolder");
    assert!(holder.contains("default: Option<ResidentMapUpdateOperandLocus>"));
    assert!(holder.contains("result: ProcessWord"));
    assert!(holder.contains("result_initialized: bool"));
    assert!(holder.contains("result_complete: bool"));

    let operations = declaration_body(interp, "enum ResidentMapQueryBifOperation");
    for operation in [
        "ErlangMapGet",
        "ErlangIsMapKey",
        "MapsGet",
        "MapsGetDefault",
        "MapsFind",
        "MapsIsKey",
    ] {
        assert!(operations.contains(operation));
    }
    let routes = declaration_body(interp, "fn selected_map_query_bif_operation(");
    for route in [
        "(\"erlang\", \"map_get\", 2)",
        "(\"erlang\", \"is_map_key\", 2)",
        "(\"maps\", \"get\", 2)",
        "(\"maps\", \"get\", 3)",
        "(\"maps\", \"find\", 2)",
        "(\"maps\", \"is_key\", 2)",
    ] {
        assert!(routes.contains(route), "missing selected route {route}");
    }

    let dispatch = declaration_body(interp, "fn try_dispatch_selected_map_query_bif(");
    assert!(dispatch.contains("holder.result_complete"));
    assert!(dispatch.contains("finish_selected_map_query_bif_replay"));
    assert!(dispatch.contains("selected_operand_class(&operands[1])"));
    assert!(dispatch.contains("return Ok(None)"));
    let prepare = declaration_body(interp, "fn prepare_selected_map_query_bif(");
    assert!(prepare.contains("try_reserve_exact(operands.len())"));
    assert!(prepare.contains("pending_find_wrap"));
    assert!(prepare.contains("InterpError::GetMapElementsSettlementRequested"));

    let semantic = declaration_body(
        interp,
        "pub fn start_or_resume_get_map_elements_settlement(",
    );
    assert!(semantic.contains("GetMapElementsSettlementAction::BifFindWrap"));
    assert!(semantic.contains("GetMapElementsSettlementAction::BifAtom(\"error\")"));
    assert!(semantic.contains("GetMapElementsSettlementAction::BifResidentDefault"));
    assert!(semantic.contains("GetMapElementsSettlementAction::BifActivatedDefault"));
    assert!(semantic.contains("prepare_resident_module_literal_batch"));

    let selected = declaration_body(interp, "pub fn finish_get_map_elements_settlement(");
    let retain = selected
        .find("result.publish_into(&mut holder.result)")
        .expect("a selected BIF value stays separately rooted");
    let complete = selected[retain..]
        .find("holder.result_complete = !matches!")
        .expect("find keeps its raw value private until tuple wrapping");
    let opcode = selected
        .find("let destination = holder.destinations[holder.next_pair]")
        .expect("opcode results still publish pairwise");
    assert!(retain < opcode && retain + complete < opcode);

    let resident_default = declaration_body(
        interp,
        "pub fn finish_map_query_bif_resident_default_settlement(",
    );
    assert!(resident_default.contains(".category_word(default_role)"));
    assert!(resident_default.contains("holder.result = result"));
    assert!(resident_default.contains("holder.result_complete = true"));
    let activated_default = declaration_body(
        interp,
        "pub fn finish_map_query_bif_activated_default_settlement(",
    );
    assert!(activated_default.contains("results.len() != 1"));
    assert!(activated_default.contains("publish_into(&mut holder.result)"));
    let find_root = declaration_body(interp, "pub fn map_query_bif_find_result_root_ordinal(");
    assert!(find_root.contains("holder.result_initialized"));
    assert!(find_root.contains("holder.result_complete"));
    let replay = declaration_body(interp, "fn finish_selected_map_query_bif_replay(");
    assert!(replay.contains("!holder.result_complete"));
    assert!(replay.contains("prepared_operand_destination_slot"));

    let selected_static_dispatch = interp
        .rfind("fn dispatch_static_bif_call(")
        .map(|start| declaration_body(&interp[start..], "fn dispatch_static_bif_call("))
        .expect("selected static BIF dispatch exists");
    assert_eq!(
        selected_static_dispatch
            .matches("try_dispatch_selected_map_query_bif(")
            .count(),
        2,
        "arity-two and arity-three static calls share the map-query holder",
    );
    assert!(selected_static_dispatch.contains("ResidentStatelessBifSite::CallExtOnly"));
    let selected_opcode = declaration_body(interp, "fn dispatch_resident_stateless_opcode(");
    assert!(selected_opcode.contains("try_dispatch_selected_map_query_bif("));
    assert!(selected_opcode.contains("ResidentStatelessBifSite::GcBif"));

    let badkey = declaration_body(interp, "fn request_map_query_bif_badkey_materialization(");
    assert!(badkey.contains("ResidentExceptionRootSelection::map_query_bif"));
    assert!(badkey.contains("Atom::known(\"badkey\")"));
    assert!(badkey.contains("bif_error_with_synthetic_frame(19)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let settlement = declaration_body(kernel, "install_running_get_map_elements_settlement(");
    for action in [
        "Action::BifBoolean(value)",
        "Action::BifAtom(name)",
        "Action::BifResidentDefault",
        "Action::BifActivatedDefault { literals }",
        "Action::BifFindWrap",
    ] {
        assert!(
            settlement.contains(action),
            "missing terminal action {action}"
        );
    }
    assert!(settlement.contains("prepare_same_vm_module_literal_batch_install"));
    assert!(settlement.contains("map_query_result_term_build_root_map"));
    assert!(settlement.contains("prepare_term_build"));
    assert!(settlement.contains("RegionSetTermBuildRejection::Allocation"));

    let inventory = include_str!("../src/root_inventory.rs");
    let result_map = declaration_body(
        inventory,
        "pub(crate) fn map_query_result_term_build_root_map(",
    );
    assert!(result_map.contains("RootCategory::ResidentGetMapElementsSource"));
    assert!(result_map.contains("TermBuildRootMap::from_complete_inventory_ordinals"));

    let visit = declaration_body(interp, "pub fn visit_execution_roots_mut");
    let holder_roots = visit
        .find("for root in &mut holder.roots")
        .expect("map-query inputs are inventoried first");
    let semantic_roots = visit[holder_roots..]
        .find("for root in &mut holder.semantic_roots")
        .map(|offset| holder_roots + offset)
        .expect("map-query semantic roots follow inputs");
    let result = visit[semantic_roots..]
        .find("&mut holder.result")
        .map(|offset| semantic_roots + offset)
        .expect("the unpublished BIF result remains a separate root");
    let refresh = visit[result..]
        .find("retain_map_query(")
        .map(|offset| result + offset)
        .expect("semantic refresh excludes the separate result slot");
    assert!(holder_roots < semantic_roots && semantic_roots < result && result < refresh);

    let root_counts = declaration_body(interp, "pub fn execution_root_counts(");
    let map_query_counts = &root_counts[root_counts
        .find("self.resident_get_map_elements.as_ref().map_or(0, |holder|")
        .expect("map-query holder contributes one exact category")..];
    assert!(map_query_counts.contains("checked_add(1)"));
}

#[test]
fn default_helper_is_sequential_and_real_fixtures_cover_otp_alias_laws() {
    let maps = include_str!("../../dreamvm-interp/src/dispatch/maps.rs");
    for declaration in [
        "pub(crate) fn get_map_elements<",
        "fn get_map_elements_sequential<",
    ] {
        let offset = maps
            .find(declaration)
            .expect("legacy helper remains for default");
        assert!(
            maps[offset.saturating_sub(180)..offset]
                .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        );
    }

    let source = include_str!("../../dreamvm-test-fixtures/sources/map_ops_test.erl");
    assert!(source.contains("#{First := One, Second := Two} = Map"));
    assert!(source.contains("#{Key := Dynamic, activated_key := Literal} = Map"));
    assert!(source.contains("#{Key := Value} = #{1 => {literal, value}, 2 => other}"));
    assert!(source.contains("_ -> {absent, Sentinel}"));

    let sequential =
        include_str!("../../dreamvm-test-fixtures/sources/get_map_elements_sequential.S");
    assert!(sequential.contains("{atom,a},{x,1},{atom,missing},{x,2}"));
    assert!(sequential.contains("{atom,a},{y,0},{atom,b},{x,0}"));
    assert!(!sequential.contains("{atom,a},{x,1},{atom,b},{x,1}"));

    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("map_ops_test"))
        .expect("parse the pinned map opcode fixture");
    let module = lower(&repr, &BifTable::new()).expect("lower the pinned map opcode fixture");
    let operations = module
        .instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::GetMapElements { src, pairs, .. } => Some((src, pairs)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        operations
            .iter()
            .any(|(source, _)| matches!(source, Operand::Register(_)))
    );
    assert!(operations.iter().any(|(_, pairs)| {
        pairs
            .iter()
            .any(|(key, _)| matches!(key, Operand::Literal(_)))
    }));
    assert!(operations.iter().any(|(_, pairs)| {
        pairs
            .iter()
            .any(|(key, _)| matches!(key, Operand::Register(_)))
    }));
    assert!(
        operations
            .iter()
            .flat_map(|(_, pairs)| pairs.iter())
            .any(|(_, destination)| matches!(destination, Register::X(_)))
    );
}
