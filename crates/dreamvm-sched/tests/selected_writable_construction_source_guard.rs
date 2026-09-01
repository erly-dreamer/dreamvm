//! Source laws for staged selected writable-binary settlement.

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
fn phase_one_retries_only_reversible_attempts_and_preserves_exact_extents() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");

    let prepare = declaration_body(interp, "pub fn prepare_writable_construction_settlement(");
    assert!(prepare.contains("prepare_selected_writable_construction"));
    let sizing = declaration_body(
        include_str!("../../dreamvm-interp/src/dispatch/binary.rs"),
        "pub(crate) fn prepare_selected_writable_construction<",
    );
    assert!(sizing.contains("placeholder: Some(_)"));
    assert!(sizing.contains("WritableConstructionPreparation::Ready"));
    assert!(sizing.contains("WritableConstructionPreparation::SemanticFailure"));
    assert!(sizing.contains("bit_capacity_within_system_limit"));

    let settle = declaration_body(
        kernel,
        "pub(crate) fn install_running_writable_construction_phase_one(",
    );
    assert!(settle.contains("let x_extent = request.live()"));
    assert!(settle.contains("let y_extent = task.interp.initialized_y_root_extent()"));
    assert!(settle.contains("writable_construction_complete_ordinal"));
    assert!(
        settle.contains(
            "Err(Failure::Allocation) => return RunningWritableConstructionPhaseOne::Retry"
        )
    );
    assert!(settle.contains("restore_writable_construction_phase_one"));
    assert!(settle.contains("RunningWritableConstructionPhaseOne::Retry"));
    assert!(settle.contains("RegionSetTermBuildRejection::Allocation"));
    assert!(settle.contains("InstallFailure::Fatal(Failure::HeapInstall)"));
    for exact in [
        "Err(AppendPreparationFailure::Inventory(_))",
        "Err(LiteralPreparationFailure::Inventory(_))",
        "Err(BuildPreparationFailure::Inventory(_))",
        "InstallFailure::Fatal(Failure::RootInventory)",
        "Err(AppendPreparationFailure::RootScratchAllocationFailure)",
        "Err(LiteralPreparationFailure::RootScratchAllocationFailure)",
        "Err(BuildPreparationFailure::RootScratchAllocationFailure)",
        "InstallFailure::Retry(Failure::Allocation)",
        "TermBuildPlanPreparationRejection::Allocation",
    ] {
        assert!(
            settle.contains(exact),
            "missing phase-one classification: {exact}"
        );
    }
    assert!(!settle.contains(
        "Err(AppendPreparationFailure::Inventory(_))\n                            | Err(AppendPreparationFailure::RootScratchAllocationFailure)"
    ));
    assert!(!settle.contains(
        "Err(LiteralPreparationFailure::Inventory(_))\n                            | Err(LiteralPreparationFailure::RootScratchAllocationFailure)"
    ));
    assert!(!settle.contains(
        "Err(BuildPreparationFailure::Inventory(_))\n                            | Err(BuildPreparationFailure::RootScratchAllocationFailure)"
    ));
    let plan_allocation = settle
        .find("TermBuildPlanPreparationRejection::Allocation")
        .expect("only explicit plan allocation retries");
    let broad_plan = settle[plan_allocation..]
        .find("Err(BuildPreparationFailure::Plan(_))")
        .map(|offset| plan_allocation + offset)
        .expect("all other plan rejections are classified");
    assert!(settle[broad_plan..].contains("InstallFailure::Fatal(Failure::HeapInstall)"));

    let reservation = sizing
        .find("BinaryBuilder::try_with_selected_bit_capacity(total_bits)")
        .expect("selected sizing uses the allocation-distinct reservation");
    assert!(sizing[reservation..].contains("SelectedBinaryBuilderReservationFailure::Allocation"));
    assert!(sizing[reservation..].contains("WritableConstructionSettlementFailure::Allocation"));
}

#[test]
fn checked_zero_and_append_limit_have_distinct_retry_and_semantic_terminals() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let settle = declaration_body(
        kernel,
        "pub(crate) fn install_running_writable_construction_phase_one(",
    );
    let checked_zero = settle
        .find("if phase_one.tail_bits == 0")
        .expect("activated checked zero has an exact import arm");
    let allocation = settle[checked_zero..]
        .find("RegionSetFragmentInstallRejection::AllocationFailure")
        .expect("literal import allocation is classified explicitly");
    let incident = settle[checked_zero + allocation..]
        .find("!failure.retirement_incident")
        .expect("only a prepublication allocation can retry");
    assert!(incident > 0);
    assert!(settle.contains("InstallFailure::AppendSystemLimit"));
    let append_limit = settle
        .find("record_writable_append_system_limit")
        .expect("lower append limit becomes a durable semantic failure");
    let restore = settle[..append_limit]
        .rfind("restore_writable_construction_phase_one")
        .expect("the exact tail is restored before semantic settlement");
    assert!(restore < append_limit);

    let record = declaration_body(interp, "pub fn record_writable_append_system_limit(");
    for exact in [
        "type_atom: \"binary\"",
        "error_atom: \"size\"",
        "ResidentWritableFailureOffender::Operand(0)",
        "system_limit: true",
    ] {
        assert!(
            record.contains(exact),
            "missing exact append cause: {exact}"
        );
    }
}

#[test]
fn writer_publication_precedes_the_one_shot_copy_charge() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let settle = declaration_body(
        kernel,
        "pub(crate) fn install_running_writable_construction_phase_one(",
    );
    let partition = settle
        .find("writable_construction_result_partition")
        .expect("phase one claims the unpublished writer partition");
    let publish = settle[partition..]
        .find("partition.publish(built)")
        .map(|offset| partition + offset)
        .expect("writer publishes into the holder");
    let commit = settle[publish..]
        .find("commit_writable_construction_phase_one")
        .map(|offset| publish + offset)
        .expect("the interpreter latches phase one after publication");
    assert!(partition < publish && publish < commit);

    let latch = declaration_body(interp, "pub fn commit_writable_construction_phase_one(");
    let postappend = latch
        .find("ResidentWritableConstructionStage::PostAppend")
        .expect("the durable postappend stage is installed");
    let charge = latch
        .find("charge_selected_writable_copy_reductions")
        .expect("phase-one copied bits charge once");
    assert!(postappend < charge);
    assert_eq!(
        latch
            .matches("charge_selected_writable_copy_reductions")
            .count(),
        1
    );
    assert!(latch.contains("placeholder: None"));
}

#[test]
fn init_writable_is_rootless_retryable_and_routes_capacity_to_system_limit() {
    let dispatch = include_str!("../../dreamvm-interp/src/dispatch/binary.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");

    let classifier = declaration_body(dispatch, "pub(crate) const fn writable_initial_capacity(");
    assert!(classifier.contains("value >= 0 && value <= OTP_SMALL_MAX"));
    assert!(classifier.contains("DEFAULT_WRITABLE_BYTES"));

    let opcode = declaration_body(interp, "fn op_bs_init_writable(");
    assert!(opcode.contains("with_selected_resident_term"));
    assert!(opcode.contains("WritableInitializationRequest"));
    assert!(opcode.contains("x_extent: self.process.x_regs.len()"));
    assert!(opcode.contains("y_extent: self.process.y_top"));
    assert!(!opcode.contains("Term::writable_binary"));

    let install = declaration_body(
        kernel,
        "pub(crate) fn install_running_writable_initialization(",
    );
    for exact in [
        "let x_extent = request.x_extent()",
        "let y_extent = request.y_extent()",
        "terminal_term_build_root_map",
        "builder.active_writable_binary(capacity)",
        "RegionSetTermBuildRejection::Allocation",
        "RunningWritableInitialization::Retry(request)",
        "RegionSetTermBuildRejection::Capacity",
        "request_writable_initialization_system_limit",
        "finish_writable_initialization(request, result)",
        "Err(PreparationFailure::Inventory(_))",
        "Err(PreparationFailure::RootScratchAllocationFailure)",
    ] {
        assert!(install.contains(exact), "missing BsInit law: {exact}");
    }
    let root_map = install
        .find("terminal_term_build_root_map")
        .expect("BsInit freezes an empty root map");
    let fatal_root_map = install[root_map..]
        .find("RunningWritableInitialization::Fatal")
        .expect("an invalid empty root map is fatal");
    let inventory = install[root_map + fatal_root_map..]
        .find("Err(PreparationFailure::Inventory(_))")
        .map(|offset| root_map + fatal_root_map + offset)
        .expect("inventory admission is classified separately");
    let scratch = install[inventory..]
        .find("Err(PreparationFailure::RootScratchAllocationFailure)")
        .map(|offset| inventory + offset)
        .expect("scratch allocation is classified separately");
    assert!(install[inventory..scratch].contains("Failure::RootInventory"));
    assert!(install[scratch..].contains("Failure::Allocation"));
    assert!(!install.contains(
        "Err(PreparationFailure::Inventory(_))\n                        | Err(PreparationFailure::RootScratchAllocationFailure)"
    ));
    assert!(!install.contains("Err(Failure::Allocation | Failure::RootInventory)"));
    let finish = declaration_body(interp, "pub fn finish_writable_initialization(");
    let next_ip = finish.find("let next_ip").expect("next IP is preflighted");
    let publish = finish
        .find("result.publish_into(&mut self.x_regs[0])")
        .expect("the accumulator publishes into X0");
    let advance = finish.find("self.ip = next_ip").expect("IP advances last");
    assert!(next_ip < publish && publish < advance);

    let request_limit = declaration_body(
        interp,
        "pub fn request_writable_initialization_system_limit(",
    );
    assert!(request_limit.contains("ResidentExceptionMaterializationFailure::BuildPlan"));
    assert!(request_limit.contains("WritableInitializationFailure::Allocation"));
    assert!(request_limit.contains("pending.retry_writable_initialization = true"));
    assert!(request_limit.contains("request.retry_writable_initialization = true"));

    let retry = declaration_body(
        interp,
        "pub fn retry_writable_initialization_exception_materialization(",
    );
    assert!(retry.contains("validate_resident_exception_materialization(&request)"));
    assert!(retry.contains("pending_resident_exception_materialization\n            .take()"));
    assert!(retry.contains("!pending.retry_writable_initialization"));
    assert!(retry.contains("pending.retire_writable_construction.is_some()"));
    assert!(!retry.contains("resident_writable_construction = None"));

    let resident_exception = declaration_body(
        kernel,
        "pub(crate) fn install_running_resident_exception_materialization(",
    );
    assert!(resident_exception.contains("request.retries_writable_initialization()"));
    assert!(
        resident_exception
            .contains("retry_writable_initialization_exception_materialization(request)")
    );

    let retry_call = install
        .find("RunningResidentExceptionMaterialization::Retry")
        .expect("system-limit exception allocation has a retry terminal");
    assert!(install[retry_call..].contains("RunningWritableInitialization::Retry(request)"));
}

#[test]
fn postappend_streams_in_order_and_branches_with_the_rewritten_destination() {
    let binary = include_str!("../../dreamvm-interp/src/dispatch/binary.rs");
    let finish = declaration_body(
        binary,
        "pub(crate) fn finish_selected_writable_construction<",
    );
    let charge = finish
        .find("charge_selected_writable_copy_reductions(process, copied_bits)")
        .expect("a successful binary put charges immediately");
    let advance = finish[charge..]
        .find("next_segment = next_segment")
        .map(|offset| charge + offset)
        .expect("the cursor advances only after the charge");
    assert!(charge < advance);
    let durable_failure = finish
        .find("ResidentWritableConstructionStage::PostAppendFailure { failure }")
        .expect("the exact failed put becomes durable");
    let settle = finish[durable_failure..]
        .find("settle_selected_writable_failure(process, request)")
        .map(|offset| durable_failure + offset)
        .expect("the durable failure selects its terminal without replay");
    assert!(durable_failure < settle);

    let failure = declaration_body(binary, "fn settle_selected_writable_failure<");
    let resolve = failure
        .find("resolve_label(holder.owner.module(), holder.fail)")
        .expect("the branch target resolves before retirement");
    let take = failure
        .find("resident_writable_construction\n        .take()")
        .expect("the holder retires once");
    let restore = failure
        .find("prepared_operand_destination_slot(holder.dst) = restored")
        .expect("the rewritten old destination is republished");
    let branch = failure
        .find("process.ip = branch_ip")
        .expect("the fail label wins");
    assert!(resolve < take && take < restore && restore < branch);
    assert!(failure.contains("holder.fail == Label::NO_FAIL"));
    assert!(!failure.contains("install_resident_exception"));
}

#[test]
fn success_distinguishes_checked_zero_active_writer_and_fresh_ordinary() {
    let binary = include_str!("../../dreamvm-interp/src/dispatch/binary.rs");
    let finish = declaration_body(
        binary,
        "pub(crate) fn finish_selected_writable_construction<",
    );
    for exact in [
        "WritableConstructionFinishDisposition::CheckedZeroIdentity",
        "WritableConstructionFinishDisposition::ActiveWriter",
        "WritableConstructionFinishDisposition::FreshOrdinary",
        "finish_active_writable_tail(writer, source_bits, tail)",
        "finalize_fresh_writable_binary(writer)",
    ] {
        assert!(
            finish.contains(exact),
            "missing success disposition: {exact}"
        );
    }
    let publish = finish
        .find("prepared_operand_destination_slot(holder.dst) = holder.phase_one_writer")
        .expect("the result publishes into dst");
    let advance = finish[publish..]
        .find("process.ip = process")
        .map(|offset| publish + offset)
        .expect("IP advances after result publication");
    assert!(publish < advance);
}

#[test]
fn no_fail_eep54_retains_all_offender_classes_and_retries_exception_only() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let request = declaration_body(
        interp,
        "pub fn request_writable_construction_exception_materialization(",
    );
    for exact in [
        "ResidentWritableFailureOffender::ResolvedSmall",
        "ResidentExceptionRootSelection::writable_construction_root",
        "ResidentExceptionRootSelection::writable_construction_activated",
        "builder.tuple(&[segment, type_atom, error_atom, offender])",
        "Atom::known(\"cause\")",
        "Atom::known(\"format_bs_fail\")",
        "Atom::known(\"erl_erts_errors\")",
        "ResidentExceptionInstallMetadata::binary_construction_failure",
    ] {
        assert!(request.contains(exact), "missing EEP54 law: {exact}");
    }
    assert!(request.contains("holder.fail != Label::NO_FAIL"));

    let retry = declaration_body(interp, "pub fn retry_writable_exception_materialization(");
    assert!(retry.contains("pending_resident_exception_materialization\n            .take()"));
    assert!(retry.contains("resident_writable_construction\n            .as_ref()"));
    assert!(!retry.contains("resident_writable_construction = None"));

    let install = declaration_body(
        kernel,
        "pub(crate) fn install_running_writable_construction_exception(",
    );
    assert!(install.contains("RunningWritableConstructionException::Retry(request)"));
    assert!(!install.contains("install_running_writable_construction_phase_one"));

    let resident_exception = declaration_body(
        kernel,
        "pub(crate) fn install_running_resident_exception_materialization(",
    );
    assert!(resident_exception.contains("if retains_writable"));
    assert!(resident_exception.contains("retry_writable_exception_materialization(request)"));

    let admission = declaration_body(interp, "fn selected_admit_writable_construction(");
    assert!(admission.contains("Register::Y(index)"));
    assert!(admission.contains("logical >= self.process.y_top"));
    assert!(admission.contains("self.process.y_stack[self.process.y_top - 1 - logical]"));
}
