//! Source guards for selected stateless BIF resident dispatch.

fn section<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    source
        .split(start)
        .nth(1)
        .and_then(|tail| tail.split(end).next())
        .expect("the guarded production section remains present")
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
fn operand_order_and_call_brand_have_no_legacy_term_fallback() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let operands = section(
        interp,
        "fn prepare_resident_stateless_bif_operands",
        "fn prepare_resident_stateless_bif_x_prefix",
    );
    for arm in [
        "Operand::Register(Register::X(index))",
        "arguments.push(self.nil_word)",
        "Operand::Register(Register::Y(index))",
        "Operand::Literal(value)",
        "literal_slots.push(ordinal)",
    ] {
        assert!(operands.contains(arm));
    }

    let invocation = section(
        interp,
        "pub fn invoke_resident_stateless_bif",
        "pub fn pin_resident_stateless_bif_argument",
    );
    assert_eq!(invocation.matches(".reduction_cost(").count(), 1);
    assert_eq!(invocation.matches(".dispatch(").count(), 1);
    assert!(invocation.contains("let args = BifArgs::from_scope(term_scope)"));
    assert!(invocation.contains("NativeCall::from_backend(&brand, &mut call_backend)"));
    for forbidden in ["eval_operand", "peek_operand", "Vec<Term>", "OffHeapTerm"] {
        assert!(!invocation.contains(forbidden));
    }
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

    assert!(run_loop.contains("StatelessBifDispatchRequested { request }"));
    assert!(run_loop.contains("install_running_resident_stateless_bif"));
    assert!(run_loop.contains("Ok(()) => continue"));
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
