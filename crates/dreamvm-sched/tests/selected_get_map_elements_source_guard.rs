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

    let finish = declaration_body(term, "pub fn finish_get_map_elements_selection(");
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
    assert!(holder.contains("resident_source: Option<ProcessWord>"));
    assert!(holder.contains("next_pair: usize"));
    assert!(holder.contains("selection: Option<PreparedGetMapElementsSelectionBatch>"));
    let visit = declaration_body(interp, "pub fn visit_execution_roots_mut");
    assert!(visit.contains("ResidentGetMapElementsSource"));
    assert!(visit.contains("holder.resident_source.as_mut()"));

    let opcode = declaration_body(interp, "fn selected_get_map_elements(");
    let reserve = opcode
        .find("try_reserve_exact(pairs.len())")
        .expect("destination metadata is reserved before lookup");
    let destinations = opcode
        .find("reserve_operand_destination")
        .expect("every X or Y destination is preflighted");
    let semantic = opcode
        .find("selected_semantic_pair_with_resident_left")
        .expect("lookup begins only after destination preflight");
    let final_read = opcode
        .find("finish_selected_get_map_elements_selection")
        .expect("the completed coordinates enter one final lexical read");
    assert!(reserve < destinations && destinations < semantic && semantic < final_read);
    assert!(opcode.contains(".next_pair"));
    assert!(opcode.contains("begin_get_map_elements_selection(1)"));
    assert!(opcode.contains("begin_operand_sequence(1)"));
    for forbidden in [
        "store_register",
        "write_process_word",
        "Term::",
        "OffHeapTerm",
    ] {
        assert!(!opcode.contains(forbidden));
    }

    let commit = declaration_body(interp, "pub fn finish_get_map_elements_settlement(");
    let cardinality = commit
        .find("results.len() != 1")
        .expect("the opaque cohort covers exactly the current pair");
    let current = commit
        .find("holder.destinations[holder.next_pair]")
        .expect("publication selects only the current destination");
    let publish = commit
        .find("result.publish_into")
        .expect("the current value has one allocation-free publication tail");
    let pair_advance = commit
        .find("holder.next_pair = next_pair")
        .expect("the pair cursor advances only after publication");
    let advance = commit
        .find("self.ip = next_ip")
        .expect("the opcode advances only after the final pair");
    assert!(cardinality < current && current < publish && publish < pair_advance);
    assert!(pair_advance < advance);

    let retry = declaration_body(interp, "pub fn retry_get_map_elements_settlement(");
    assert!(!retry.contains("self.resident_get_map_elements = None"));
    assert!(retry.contains("holder.selection.is_some()"));
    assert!(retry.contains("self.ip != request.resume_ip"));
    let abort = declaration_body(interp, "pub fn abort_get_map_elements_settlement(");
    assert!(abort.contains("self.resident_get_map_elements = None"));

    let semantic = declaration_body(interp, "fn selected_semantic_pair_with_resident_left(");
    let stale = semantic
        .find("PreparedLexicalSemanticWorkspaceRejection::PublicationChanged")
        .expect("a stale final projection restarts the current pair");
    let replay = semantic[stale..]
        .find("resume_ip: ip")
        .expect("stale projection resumes at the unchanged opcode IP");
    let holder_clear = semantic[stale..stale + replay].find("resident_get_map_elements = None");
    assert!(holder_clear.is_none());

    let exception_finish =
        declaration_body(interp, "fn finish_resident_exception_materialization(");
    assert!(exception_finish.contains("pending.retire_get_map_elements"));
    assert!(exception_finish.contains("holder.generation == generation"));
    assert!(exception_finish.contains("self.resident_get_map_elements = None"));
    let exception_abort = declaration_body(interp, "fn abort_resident_exception_materialization(");
    assert!(exception_abort.contains("pending.retire_get_map_elements"));
    assert!(exception_abort.contains("holder.generation == generation"));
    assert!(exception_abort.contains("self.resident_get_map_elements = None"));
    let destination = declaration_body(interp, "fn prepared_operand_destination_slot(");
    assert!(destination.contains("ResidentOperandDestination::X"));
    assert!(destination.contains("ResidentOperandDestination::Y"));
}

#[test]
fn scheduler_installs_one_pair_or_retries_the_same_unpublished_pair() {
    let kernel = include_str!("../src/process_kernel.rs");
    let settlement = declaration_body(kernel, "install_running_get_map_elements_settlement(");
    let take = settlement
        .find("take_get_map_elements_selection")
        .expect("scheduler claims the exact retained batch");
    let inventory = settlement
        .find("RootCountPlan::running")
        .expect("all current roots are inventoried before mutation");
    let install = settlement
        .find("install_get_map_elements_selection")
        .expect("one fused heap transaction installs the current result");
    let retry = settlement
        .find("retry_get_map_elements_settlement")
        .expect("precommit capacity failure retires the batch for replay");
    assert!(take < inventory && inventory < install && install < retry);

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
