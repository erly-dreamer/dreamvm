//! Source guards for selected stateless BIF resident dispatch.

fn section<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    source
        .split(start)
        .nth(1)
        .and_then(|tail| tail.split(end).next())
        .expect("the guarded production section remains present")
}

fn squashed(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn request_holder_and_inventory_keep_one_exact_rooted_cohort() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = section(
        interp,
        "pub struct ResidentStatelessBifRequest",
        "impl core::fmt::Debug for ResidentStatelessBifRequest",
    );
    let holder = section(
        interp,
        "struct ResidentStatelessBifCohort",
        "pub struct PreparedResidentStatelessBifTarget",
    );

    for field in [
        "generation:",
        "resume_ip:",
        "target:",
        "site:",
        "destination:",
        "fail:",
        "tail:",
        "owner:",
    ] {
        assert!(request.contains(field));
        assert!(holder.contains(field));
    }
    assert!(request.contains("activated: Box<[ResidentActivatedOperandCoordinate]>"));
    assert!(request.contains("literal_slots: Box<[usize]>"));
    assert!(interp.contains("pub fn prepare_literal_batch("));
    assert!(interp.contains("Result<PreparedModuleLiteralValueBatch,"));
    assert!(!request.contains("ActivatedModuleLiteralValue"));
    assert!(!request.contains("PreparedModuleLiteralValue>"));
    assert!(holder.contains("arguments: Box<[ProcessWord]>"));
    assert!(holder.contains("exception: Option<ResidentException>"));
    assert!(interp.contains("InterpreterExecutionRootRole::ResidentStatelessBif"));
    assert!(interp.contains(".checked_add(1)"));
    assert!(interp.contains("ResidentException::term_root_count"));
}

#[test]
fn scheduler_settles_every_terminal_before_replay() {
    let kernel = include_str!("../src/process_kernel.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let transaction = section(
        kernel,
        "pub(crate) fn install_running_resident_stateless_bif",
        "pub(crate) fn install_running_resident_exception_materialization",
    );

    for terminal in [
        "ReturnArgument(index)",
        "ReturnTerm(pin)",
        "ReturnBuild",
        "Exception { spec, value }",
        "ResidentStatelessBifInvocation::Trap(future)",
        "ResidentStatelessBifInvocation::Yielding(start)",
    ] {
        assert!(transaction.contains(terminal));
    }
    assert!(kernel.contains("prepare_term_build_with_pins"));
    assert!(transaction.contains("with_running_root_inventory"));
    assert!(transaction.contains("abort_resident_stateless_bif(request)"));
    let guard = transaction.find("request.has_failure_branch()").unwrap();
    let exception_build = transaction.find("let entry = table").unwrap();
    assert!(
        guard < exception_build,
        "guards branch before exception allocation"
    );

    let replay = section(
        run_loop,
        "Err(InterpError::StatelessBifDispatchRequested { request }) => {",
        "Err(InterpError::ProcessBifSettlementReady { completion }) => {",
    );
    assert!(replay.contains("install_running_resident_stateless_bif("));
    assert!(replay.contains("RunningResidentMaterialization::Installed => continue"));
    assert!(replay.contains("PendingResidentMaterialization::StatelessBif(request)"));
    assert!(replay.contains("InterpError::StatelessBifDispatchFailed(failure)"));
}

#[test]
fn replay_abort_and_hibernate_have_one_lifecycle_authority() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let replay = section(
        interp,
        "fn finish_resident_stateless_bif_replay",
        "fn dispatch_static_bif_call",
    );
    for terminal in [
        "ResidentStatelessBifTerminal::Return",
        "ResidentStatelessBifTerminal::GuardFailed",
        "ResidentStatelessBifTerminal::Exception",
        "ResidentStatelessBifTerminal::Trap(future)",
        "ResidentStatelessBifTerminal::Yielding(start)",
    ] {
        assert!(replay.contains(terminal));
    }
    assert!(interp.contains("pub fn abort_resident_stateless_bif"));
    assert!(interp.contains("self.resident_stateless_bif = None"));
    assert!(interp.contains("hibernate root scope excludes stateless BIF dispatch"));
}

#[test]
fn selected_bif_metadata_and_default_undef_keep_separate_authorities() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    assert_eq!(
        interp.matches("pub fn has_failure_branch(&self)").count(),
        2
    );
    assert!(!interp.contains("pub const fn has_failure_branch(&self)"));
    assert!(
        interp
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn bif0_undef(")
    );
}

#[test]
fn lexical_argument_pins_join_live_beam_producers_to_scheduler_terminals() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let stateless_pin = section(
        interp,
        "pub fn pin_resident_stateless_bif_argument",
        "pub fn finish_resident_stateless_bif_return_argument",
    );
    let direct_pin = section(
        interp,
        "pub fn pin_direct_process_bif_argument",
        "pub fn detach_direct_process_bif_tuple_element",
    );
    for pin in [stateless_pin, direct_pin] {
        assert!(pin.contains("with_term_ref(word, |value|"));
        assert!(pin.contains("ProcessTermScope::pin_term_ref(&value)"));
        for forbidden in [
            "Vec<Term>",
            "OffHeapTerm",
            "ExecutionWord",
            "ReprView",
            "peek_operand",
            "eval_operand",
        ] {
            assert!(!pin.contains(forbidden), "retired authority {forbidden}");
        }
    }

    let direct_invoke = section(
        interp,
        "pub fn invoke_direct_process_bif",
        "fn validate_direct_process_bif_call",
    );
    assert_eq!(
        direct_invoke
            .matches("ResidentStatelessBifCallBackend::new(true)")
            .count(),
        1
    );
    let backend = direct_invoke
        .find("ResidentStatelessBifCallBackend::new(true)")
        .expect("one private terminal backend");
    let lexical_scope = direct_invoke
        .find("let asynchronous = {")
        .expect("dispatch lexical scope");
    let terminal = direct_invoke
        .find("let invocation = match asynchronous")
        .expect("owned outcome precedes terminal extraction");
    assert!(backend < lexical_scope);
    assert!(lexical_scope < terminal);
    assert!(direct_invoke.contains("NativeCall::from_backend(&brand, &mut call_backend)"));
    assert!(direct_invoke.contains("dispatch_selected(call.bif"));
    assert!(direct_invoke.contains("process.take_effect()"));
    for forbidden in ["Vec<Term>", "OffHeapTerm", "ResidentStatelessBifRequest"] {
        assert!(
            !direct_invoke.contains(forbidden),
            "retired authority {forbidden}"
        );
    }

    let kernel = include_str!("../src/process_kernel.rs");
    let stateless_settlement = section(
        kernel,
        "pub(crate) fn install_running_resident_stateless_bif",
        "pub(crate) fn install_running_resident_exception_materialization",
    );
    assert!(stateless_settlement.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));
    assert!(stateless_settlement.contains("ResidentStatelessBifStagedTerminal::Exception"));
    assert!(stateless_settlement.contains("pin_resident_stateless_bif_argument"));

    let direct_settlement = section(
        kernel,
        "pub(crate) fn settle_running_direct_process_bif",
        "fn prepare_running_process_bif_postpublication_containment",
    );
    assert!(direct_settlement.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));
    assert!(direct_settlement.contains("ResidentStatelessBifStagedTerminal::Exception"));
    assert!(direct_settlement.contains("pin_direct_process_bif_argument"));

    let lists = include_str!("../../dreamvm-bif-lists/src/construction.rs");
    let reverse = section(lists, "pub fn bif_reverse_1_selected", "// lists:append/2");
    assert!(reverse.contains("ExceptionSpec::FunctionClause"));

    let process = include_str!("../../dreamvm-bif-erlang/src/process.rs");
    let process_info = section(
        process,
        "fn bif_process_info_selected<'call>",
        "pub fn process_info_single_key",
    );
    assert!(process_info.contains("raise(ExceptionSpec::Badarg)"));

    let fixture = include_str!("../../dreamvm-test-fixtures/sources/bif_reduction_cost.erl");
    assert!(fixture.contains("lists:reverse([a | b])"));
    assert!(fixture.contains("erlang:process_info(not_a_pid, status)"));
    assert!(fixture.contains("{Reason, {Module, Function, Arguments}}"));
}

#[test]
fn inline_process_bif_holder_is_generation_and_live_owner_qualified() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let prepare = section(
        interp,
        "fn prepare_resident_inline_process_bif_operands(",
        "fn prepare_resident_process_dictionary_operands(",
    );
    assert!(prepare.contains("ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif"));
    assert!(squashed(prepare).contains(
        "self.prepare_resident_stateless_operands( ResidentBifTarget::InlineProcessBif(bif), site,"
    ));

    let materialized = section(
        interp,
        "fn materialized_inline_process_bif_call(",
        "fn prepare_direct_port_call(",
    );
    assert!(
        materialized.contains("ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif")
    );
    assert!(materialized.contains("holder.target != ResidentBifTarget::InlineProcessBif(bif)"));
    assert!(materialized.contains("holder.site != expected_site"));
    assert!(materialized.contains("generation: holder.generation"));

    let state = section(
        interp,
        "fn direct_process_bif_state_matches(",
        "fn validate_direct_process_bif_invocation(",
    );
    assert!(state.contains("holder.generation == target.generation"));
    assert!(state.contains("holder.target == ResidentBifTarget::InlineProcessBif(call.bif)"));
    assert!(state.contains("holder.site == call.site"));
    assert!(state.contains("ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif"));
    assert!(state.contains("holder.owner.same_dispatch_owner(&call.owner)"));

    let invocation = section(
        interp,
        "fn validate_direct_process_bif_invocation(",
        "fn validate_direct_process_bif_call(",
    );
    assert!(invocation.contains("!call.owner.same_dispatch_owner(current_owner)"));
    assert!(invocation.contains("!call.owner.same_activated_generation(current_owner)"));
    assert!(invocation.contains("ResidentStatelessBifFailure::StaleRequest"));

    let settlement = section(
        interp,
        "fn validate_direct_process_bif_call(",
        "fn direct_process_bif_argument_word(",
    );
    assert!(settlement.contains("call.owner.same_owner(owner)"));
    assert!(settlement.contains("same_activated_generation(&owner.dispatch_borrow())"));
    assert!(settlement.contains("ResidentStatelessBifFailure::StaleRequest"));

    let clear = section(
        interp,
        "fn clear_materialized_process_bif_holder(",
        "pub fn cancel_direct_process_bif_tail_return(",
    );
    assert!(clear.contains("holder.generation != target.generation"));
    assert!(clear.contains("holder.target != ResidentBifTarget::InlineProcessBif(call.bif)"));
    assert!(clear.contains("self.resident_stateless_bif = Some(holder)"));
    assert!(clear.contains("ResidentStatelessBifFailure::StaleRequest"));

    let dispatch = section(
        interp,
        "fn dispatch_direct_process_bif(\n",
        "fn finish_resident_stateless_bif_replay(",
    );
    assert!(dispatch.contains("&self.cur_module.owner().dispatch_borrow()"));
    assert!(dispatch.contains("invoke_direct_process_bif("));

    let bif2 = section(interp, "fn op_bif2(\n", "fn op_bif1(\n");
    assert!(bif2.contains("entry.module == \"erlang\""));
    assert!(bif2.contains("entry.function == \"process_flag\""));
    assert!(bif2.contains("entry.arity == 2"));
    assert!(bif2.contains("materialized_inline_process_bif_call("));
    assert!(squashed(bif2).contains(
        "materialized_inline_process_bif_call( process_index, ResidentStatelessBifSite::Bif, 2,"
    ));

    let bif1 = section(interp, "fn op_bif1(\n", "fn op_bif3(\n");
    assert!(bif1.contains("entry.module == \"erlang\""));
    assert!(bif1.contains("entry.function == \"node\""));
    assert!(bif1.contains("entry.arity == 1"));
    assert!(bif1.contains("prepare_resident_inline_process_bif_operands("));
    assert!(bif1.contains("ResidentStatelessBifSite::Bif"));
    assert!(bif1.contains("materialized_inline_process_bif_call("));
    assert!(squashed(bif1).contains(
        "materialized_inline_process_bif_call( process_index, ResidentStatelessBifSite::Bif, 1,"
    ));

    let gc_bif1 = section(interp, "fn op_gc_bif1(\n", "fn op_gc_bif3(\n");
    assert!(gc_bif1.contains("self.process.record_gc_live(*live)"));
    assert!(gc_bif1.contains("entry.module == \"erlang\""));
    assert!(gc_bif1.contains("entry.function == \"list_to_atom\""));
    assert!(gc_bif1.contains("entry.arity == 1"));
    assert!(gc_bif1.contains("prepare_resident_inline_process_bif_operands("));
    assert!(gc_bif1.contains("ResidentStatelessBifSite::GcBif"));
    assert!(squashed(gc_bif1).contains("*dst, *fail,"));
    assert!(gc_bif1.contains("self.cur_module.owner().dispatch_borrow()"));
    assert!(gc_bif1.contains("&[a.clone()]"));
    assert!(gc_bif1.contains("materialized_inline_process_bif_call("));
    assert!(squashed(gc_bif1).contains(
        "materialized_inline_process_bif_call( process_index, ResidentStatelessBifSite::GcBif, 1,"
    ));
    assert!(gc_bif1.contains("return self.dispatch_direct_process_bif(call)"));

    let runtime_gate = section(
        interp,
        "fn runtime_bif_may_intercept(",
        "enum SelectedTracePatternSourceKind",
    );
    assert!(squashed(runtime_gate).contains(
        "if (func_name, arity) == (\"list_to_atom\", 1) { return cfg!(not(feature = \"term-heap-kernel-migration\")); }"
    ));

    let runtime_dispatch = section(
        interp,
        "fn dispatch_erlang_runtime_bif_complete(",
        "struct ErtsInternalApplyBifEnv",
    );
    assert!(squashed(runtime_dispatch).contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))] (\"list_to_atom\", 1) => Some(dispatch::runtime_atom::dispatch_list_to_atom("
    ));

    let atom_bif1 = section(interp, "fn try_atom_bif_1(", "fn try_atom_bif_2(");
    assert!(squashed(atom_bif1).contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))] \"list_to_atom\" => Some(dispatch::runtime_atom::dispatch_list_to_atom("
    ));

    let runtime_atom = include_str!("../../dreamvm-interp/src/dispatch/runtime_atom.rs");
    let list_to_atom = section(
        runtime_atom,
        "pub(crate) fn dispatch_list_to_atom(",
        "pub(crate) fn dispatch_binary_to_atom_2(",
    );
    assert!(squashed(runtime_atom).contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))] pub(crate) fn dispatch_list_to_atom("
    ));
    assert!(list_to_atom.contains(".intern(&name)"));
}

#[test]
fn process_flag_bif2_retries_only_prepublication_literal_admission() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let prepare = section(
        interp,
        "fn prepare_resident_stateless_operand_iter<'operand, I>(",
        "fn prepare_resident_stateless_operands(",
    );
    let reserve = section(
        interp,
        "fn reserve_resident_stateless_bif(",
        "fn prepare_resident_stateless_operand_iter<'operand, I>(",
    );

    let argument_reserve = prepare
        .find(".try_reserve_exact(operands.len())")
        .expect("argument storage is reserved before holder publication");
    let literal_reserve = prepare
        .rfind(".try_reserve_exact(literal_count)")
        .expect("literal coordinates are reserved before holder publication");
    let holder_reserve = prepare
        .rfind("self.reserve_resident_stateless_bif(")
        .expect("the complete operand cohort enters one holder");
    assert!(argument_reserve < holder_reserve);
    assert!(literal_reserve < holder_reserve);

    let replay_match = reserve
        .find("if let Some(holder) = self.resident_stateless_bif.as_ref()")
        .expect("same-IP replay validates the installed holder");
    let replay_return = reserve[replay_match..]
        .find("return Ok(())")
        .map(|offset| replay_match + offset)
        .expect("an exact ready holder returns without reminting");
    let generation = reserve
        .find("let generation = self")
        .expect("fresh holder generation is minted once");
    assert!(replay_return < generation);
    for exact_field in [
        "holder.resume_ip == resume_ip",
        "holder.target == target",
        "holder.site == site",
        "holder.destination == destination",
        "holder.fail == fail",
        "holder.tail == tail",
        "holder.owner.same_dispatch_owner(&owner)",
        "holder.arguments.len() == arguments.len()",
        "holder.literals_ready",
    ] {
        assert!(
            reserve.contains(exact_field),
            "missing replay key {exact_field}"
        );
    }
    let cohort_capacity = reserve
        .find("arguments.capacity() != arguments.len()")
        .expect("all move-only cohort storage is exact before generation mint");
    let destination = reserve
        .find("self.reserve_operand_destination(destination)")
        .expect("destination storage is reserved before generation mint");
    assert!(cohort_capacity < generation);
    assert!(destination < generation);
    let holder_install = reserve
        .find("self.resident_stateless_bif = Some(ResidentStatelessBifCohort")
        .expect("generation enters the resident cohort");
    let request_install = reserve
        .find("request: ResidentStatelessBifRequest")
        .expect("the same generation enters the scheduler request");
    assert!(generation < holder_install && holder_install < request_install);
    assert!(reserve[holder_install..request_install].contains("generation,"));
    assert!(reserve[request_install..].contains("generation,"));

    let kernel = include_str!("../src/process_kernel.rs");
    let install = section(
        kernel,
        "pub(crate) fn install_running_resident_stateless_bif",
        "pub(crate) fn install_running_resident_exception_materialization",
    );
    let validate = install
        .find("prepare_resident_stateless_bif(&request)")
        .expect("request identity is validated before materialization");
    let literal_inventory = install
        .find("prepare_same_vm_module_literal_batch_install")
        .expect("activated literals enter complete root inventory");
    let publish = install
        .find("publish_resident_stateless_bif_literals")
        .expect("literal cohort is published once");
    let published = install
        .find("region_published = true")
        .expect("publication is recorded after installation");
    let inline_process_bif_ready = install
        .find("ResidentBifTarget::InlineProcessBif(_)")
        .expect("an inline process BIF waits for literal publication before replay");
    assert!(validate < literal_inventory);
    assert!(literal_inventory < publish && publish < published);
    assert!(published < inline_process_bif_ready);
    assert!(install.contains("!region_published"));
    assert!(install.contains("ResidentStatelessBifFailure::RootInventory"));
    assert!(install.contains("RunningResidentMaterialization::Retry(request)"));

    let run_loop = include_str!("../src/run_loop/mod.rs");
    let pending = section(
        run_loop,
        "if let Some(pending) = task.pending_resident_materialization.take()",
        "let mut proc_ctx = ProcessBifCtx",
    );
    assert!(pending.contains("PendingResidentMaterialization::StatelessBif(request)"));
    assert!(pending.contains("RunningResidentMaterialization::Retry(request)"));
    assert!(pending.contains("task.pending_resident_materialization = Some(request)"));
    assert!(pending.contains("Err(InterpError::Yielded"));

    let immediate = section(
        run_loop,
        "Err(InterpError::StatelessBifDispatchRequested { request }) => {",
        "Err(InterpError::ProcessBifSettlementReady { completion }) => {",
    );
    assert!(immediate.contains("RunningResidentMaterialization::Retry(request)"));
    assert!(immediate.contains("PendingResidentMaterialization::StatelessBif(request)"));
    assert!(immediate.contains("Err(InterpError::Yielded"));
}
