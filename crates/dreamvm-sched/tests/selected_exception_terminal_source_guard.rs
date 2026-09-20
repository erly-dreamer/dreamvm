//! Source guards for selected resident exception settlement.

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
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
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

fn cfg_prefix<'source>(source: &'source str, marker: &str) -> &'source str {
    let position = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected exception marker: {marker}"));
    &source[position.saturating_sub(512)..position]
}

fn position(source: &str, needle: &str) -> usize {
    source
        .find(needle)
        .unwrap_or_else(|| panic!("missing selected exception step: {needle}"))
}

fn assert_default_wake_scratch_is_cfg_isolated(run_loop: &str) {
    for body in [
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        std::mem::take(self.wakeups_scratch)
    }"#,
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        *self.wakeups_scratch = wakes;
    }"#,
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        std::mem::take(self.signal_wakeups_scratch)
    }"#,
        r#"#[cfg(not(feature = "term-heap-kernel-migration"))]
    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        *self.signal_wakeups_scratch = wakes;
    }"#,
    ] {
        assert!(
            run_loop.contains(body),
            "default wake scratch helper drifted"
        );
    }
    for body in [
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn take_default_message_wakes(&mut self) -> Vec<dreamvm_interp::Wake> {
        Vec::new()
    }"#,
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn restore_default_message_wakes(&mut self, wakes: Vec<dreamvm_interp::Wake>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw message wake"
        );
    }"#,
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn take_default_signal_wakes(&mut self) -> Vec<DreamPid> {
        Vec::new()
    }"#,
        r#"#[cfg(feature = "term-heap-kernel-migration")]
    fn restore_default_signal_wakes(&mut self, wakes: Vec<DreamPid>) {
        assert!(
            wakes.is_empty(),
            "selected resident callbacks publish no raw signal wake"
        );
    }"#,
    ] {
        assert!(
            run_loop.contains(body),
            "selected wake helper must remain scratch-free"
        );
    }
    assert!(!run_loop.contains("slot.wakeups_scratch"));
    assert!(!run_loop.contains("slot.signal_wakeups_scratch"));
}

#[test]
fn selected_unwind_moves_prearmed_marks_only_after_fallible_work() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let prepare = rust_item(&interp, "pub fn request_resident_exception_unwind(");

    let count = position(prepare, "trace_mark_count");
    let reserve = position(prepare, ".try_reserve_exact(trace_mark_count)");
    let destination_preflight = position(prepare, "self.x_regs.len() < 4");
    let role_reserve = position(prepare, ".try_reserve_exact(root_count)");
    let plan = position(prepare, "PreparedTermBuildPlan::build");
    let move_marks = position(prepare, "mark.exception_from.take()");
    assert!(destination_preflight < count);
    assert!(count < reserve);
    assert!(reserve < role_reserve);
    assert!(role_reserve < plan);
    assert!(reserve < plan);
    assert!(plan < move_marks);
    assert!(!prepare.contains("collect::<Vec"));
    assert!(!prepare.contains("built_frames"));

    let finish = rust_item(&interp, "pub fn finish_resident_exception_unwind(");
    assert!(finish.contains("ResidentExceptionUnwindDisposition::Caught(exception_from)"));
    assert!(finish.contains("ResidentExceptionUncaughtTerminal::new("));
    assert!(finish.contains("exception_trace_marks"));
    let postvalidation = finish
        .split_once("The checks above are the last fallible part of this terminal")
        .map(|(_, suffix)| suffix)
        .expect("exception unwind retains an explicit postvalidation boundary");
    assert!(!postvalidation.contains("return Err"));
    assert!(!postvalidation.contains(".ok_or("));
    assert!(!postvalidation.contains("?;"));
    let stale_live_clear = position(finish, "self.gc_live_hint = None;");
    let caught_outputs = position(finish, "self.x_regs[0] = non_value;");
    assert!(
        stale_live_clear < caught_outputs,
        "exception unwind must retire the abandoned live hint before publishing caught registers"
    );
}

#[test]
fn selected_unwind_preserves_every_live_y_restore_authority_and_scrubs_the_dead_tail() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let scrub = rust_item(&interp, "fn scrub_unrestorable_y_tail(");
    for authority in [
        ".catch_stack",
        "frame.y_stack_depth as usize",
        ".call_stack.iter().map(|frame| frame.caller_y_top)",
        ".fold(self.y_top, usize::max)",
    ] {
        assert!(
            scrub.contains(authority),
            "missing Y restore authority: {authority}"
        );
    }
    assert!(scrub.contains("self.scrub_abandoned_y_slots(retained_y_ceiling, self.y_stack.len())"));

    let finish = rust_item(&interp, "pub fn finish_resident_exception_unwind(");
    let truncate = position(finish, "self.call_stack.truncate(target_call_depth);");
    let catch_ceiling = position(finish, ".catch_stack");
    let return_ceiling = position(finish, ".call_stack.iter().map(|frame| frame.caller_y_top)");
    let scrub_tail = position(
        finish,
        "self.scrub_abandoned_y_slots(retained_y_ceiling, self.y_stack.len())",
    );
    let publish_watermark = position(finish, "self.y_top = target_y_depth;");
    assert!(truncate < catch_ceiling);
    assert!(catch_ceiling < return_ceiling);
    assert!(return_ceiling < scrub_tail);
    assert!(scrub_tail < publish_watermark);

    let local = rust_item(&interp, "fn op_deallocate_local(");
    let ordinary = rust_item(&interp, "fn op_deallocate(");
    assert!(local.contains("self.process.scrub_unrestorable_y_tail();"));
    assert!(ordinary.contains("self.process.scrub_unrestorable_y_tail();"));
}

#[test]
fn scheduler_sequences_events_before_handler_or_owner_exit() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    let holder = rust_item(
        &task,
        "pub(crate) struct PendingResidentExceptionFromSequence",
    );
    for authority in [
        "value: dreamvm_term::OwnedTerm",
        "marks: std::vec::IntoIter<dreamvm_interp::ResidentExceptionFromMark>",
        "current: Option<PendingResidentExceptionFromEvent>",
        "first_incident: Option<crate::host_attachment::HostPanic>",
    ] {
        assert!(holder.contains(authority));
    }
    for forbidden in [
        "ExecutionWord",
        "dreamvm_term::Term,",
        "ProcessTermContext",
        "RunLease",
    ] {
        assert!(!holder.contains(forbidden));
    }

    let settle = rust_item(
        &kernel,
        "pub(crate) fn settle_running_exception_from_sequence(",
    );
    assert!(settle.contains("pending.restore_event(event)"));
    assert!(settle.contains("pending.retain_incident(incident)"));
    assert!(settle.contains("pending.finish()"));
    assert_eq!(
        settle
            .matches("settle_running_exception_from_event(")
            .count(),
        1,
        "one resumed slot attempts at most one trace event",
    );

    let install_sequence = position(&run_loop, "PendingResidentExceptionFromSequence::caught(");
    assert!(install_sequence > 0);
    assert!(run_loop.contains("PendingResidentExceptionContinuation::Caught"));
    assert!(run_loop.contains("PendingResidentExceptionFromSequence::uncaught("));
    assert!(run_loop.contains("select_active_uncaught_exception("));
    assert!(run_loop.contains("retain_active_terminal_contained_incident(incident)"));
}

#[test]
fn scheduler_exception_terminals_recover_slot_scratch_without_double_charging() {
    let run_loop = read(workspace_root().join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    assert_default_wake_scratch_is_cfg_isolated(&run_loop);
    let unwind = run_loop
        .split_once("Err(InterpError::ResidentExceptionUnwindRequested { request }) =>")
        .map(|(_, suffix)| suffix)
        .expect("selected exception-unwind scheduler arm")
        .split_once("Err(InterpError::ResidentExceptionReady) =>")
        .map(|(arm, _)| arm)
        .expect("selected exception-unwind scheduler arm end");

    let restore_wakeups = position(
        unwind,
        "slot.restore_default_message_wakes(iteration_wakeups);",
    );
    let restore_signals = position(
        unwind,
        "slot.restore_default_signal_wakes(iteration_signal_wakeups);",
    );
    let restore_modules = position(
        unwind,
        "*slot.deleted_modules_scratch = iteration_deleted_modules;",
    );
    let charge = position(unwind, "operand_materialization_elapsed += elapsed;");
    let install = position(
        unwind,
        "active_kernel.install_running_resident_exception_unwind(",
    );
    assert!(restore_wakeups < restore_signals);
    assert!(restore_signals < restore_modules);
    assert!(restore_modules < charge);
    assert!(charge < install);

    for scratch in [
        "slot.take_default_message_wakes()",
        "slot.take_default_signal_wakes()",
        "std::mem::take(slot.deleted_modules_scratch)",
    ] {
        assert_eq!(
            unwind.matches(scratch).count(),
            3,
            "caught, marked-uncaught, and unhandled terminals recover {scratch}",
        );
    }
    assert_eq!(
        unwind
            .matches(".map(|_| operand_materialization_elapsed)")
            .count(),
        3,
    );
    assert!(!unwind.contains("operand_materialization_elapsed + elapsed"));
}

#[test]
fn selected_postclose_terminal_has_no_trace_mark_or_legacy_term_escape() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    for marker in [
        "Exception(dreamvm_error::Exception),",
        "fn stage_exception_from<P: SchedulingPolicy>(",
        "fn raise_exception<P: SchedulingPolicy>(",
    ] {
        assert!(
            cfg_prefix(&interp, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
            "legacy exception authority must be default-only: {marker}",
        );
    }

    let post_effect = rust_item(&run_loop, "pub(crate) enum PostBeamSlotEffect");
    assert!(!post_effect.contains("ResidentExceptionFromMark"));
    let completion = rust_item(&run_loop, "pub(crate) struct PendingActiveBeamCompletion");
    assert!(!completion.contains("Term"));
    assert!(completion.contains("PendingActiveBeamOutcome"));
}

#[test]
fn selected_exception_sources_join_exact_resident_or_activated_authority() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));

    let selection = rust_item(&interp, "enum ResidentExceptionRootSelectionKind");
    for authority in [
        "XPrefix(usize)",
        "Register(Register)",
        "owner: ExecutionModuleDispatchBorrow",
        "value: ModuleValue",
    ] {
        assert!(selection.contains(authority));
    }
    for forbidden in ["ExecutionWord", "Term,", "OffHeapTerm", "Arc<DreamModule>"] {
        assert!(!selection.contains(forbidden));
    }

    let map = rust_item(
        &inventory,
        "pub(crate) fn resident_exception_term_build_root_map(",
    );
    assert!(map.contains("selection.x_prefix_count()"));
    assert!(map.contains("selection.register_coordinate()"));
    assert!(map.contains("RootCategory::XRegister"));
    assert!(map.contains("RootCategory::YStack, self.y_extent - 1 - logical"));

    let install = rust_item(
        &kernel,
        "pub(crate) fn install_running_resident_exception_materialization(",
    );
    let prepare_literal = position(install, ".prepare_activated_literal_batch(term_lease)");
    let literal_install = position(install, "prepare_same_vm_module_literal_term_build(");
    let resident_maps = install
        .match_indices(".resident_exception_term_build_root_map(&root_selection)")
        .map(|(position, _)| position)
        .collect::<Vec<_>>();
    assert_eq!(resident_maps.len(), 2);
    let resident_install = position(install, "heap_scope.prepare_term_build(");
    assert!(resident_maps[0] < prepare_literal);
    assert!(prepare_literal < literal_install);
    assert!(literal_install < resident_maps[1]);
    assert!(resident_maps[1] < resident_install);
}

#[test]
fn selected_reraises_and_timeout_faults_use_resident_authority() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));

    let raise = rust_item(&interp, "fn op_raise(");
    let raise_default = position(
        raise,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let selected_raise = &raise[..raise_default];
    assert!(
        selected_raise
            .contains("ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace")
    );
    assert!(selected_raise.contains("install_resident_exception(exception)"));
    assert!(selected_raise.contains("InterpError::ResidentExceptionReady"));
    assert!(!selected_raise.contains("InterpError::Exception("));

    let raw_raise = rust_item(&interp, "fn op_raw_raise(");
    let raw_raise_default = position(
        raw_raise,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let selected_raw_raise = &raw_raise[..raw_raise_default];
    for authority in [
        ".with_term_ref(class_word",
        ".atom_word(&badarg)",
        "ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace(class)",
        "install_resident_exception(",
        "InterpError::ResidentExceptionReady",
    ] {
        assert!(selected_raw_raise.contains(authority));
    }
    for forbidden in ["InterpError::Exception(", "Term::", "OffHeapTerm"] {
        assert!(!selected_raw_raise.contains(forbidden));
    }

    let wait = rust_item(&interp, "fn op_wait_timeout(");
    let timeout_default = position(
        wait,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            let timeout_val",
    );
    let selected_timeout = &wait[..timeout_default];
    let classify = position(selected_timeout, "with_lexical_operand(");
    let reset = position(selected_timeout, "reset_receive_save(&caller)");
    let request = position(
        selected_timeout,
        "request_error_atom_materialization(\"timeout_value\")",
    );
    assert!(classify < reset);
    assert!(reset < request);
    assert!(!selected_timeout.contains("InterpError::Exception("));
}

#[test]
fn selected_float_and_callable_opcodes_use_scalar_lexical_projections() {
    let root = workspace_root();
    let term = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let literal =
        read(root.join("crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"));
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));

    for projection in [
        "pub fn exact_f64(",
        "pub fn fconv_f64(",
        "pub fn callable_arity(",
        "pub fn function_arity_argument(",
    ] {
        assert!(term.contains(projection));
        assert!(literal.contains(projection));
    }

    for (marker, required) in [
        ("fn op_fconv(", "term.fconv_f64()"),
        ("fn op_fmove_to_f_reg(", "term.exact_f64()"),
        ("fn op_is_function(", "term.callable_arity()"),
        ("fn op_is_function2(", "term.function_arity_argument()"),
    ] {
        let opcode = rust_item(&interp, marker);
        let default = position(
            opcode,
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        );
        let selected = &opcode[..default];
        assert!(selected.contains("with_lexical_operand("));
        assert!(selected.contains(required));
        assert!(!selected.contains("eval_operand("));
        assert!(!selected.contains("peek_operand("));
        assert!(!selected.contains("InterpError::Exception("));
        assert!(!selected.contains("Term::"));
        assert!(!selected.contains("OffHeapTerm"));
    }

    for marker in ["fn op_fconv(", "fn op_fmove_to_f_reg("] {
        let opcode = rust_item(&interp, marker);
        let default = position(
            opcode,
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        );
        assert!(opcode[..default].contains("request_error_atom_materialization(\"badarith\")"));
    }

    let function2 = rust_item(&interp, "fn op_is_function2(");
    let default = position(
        function2,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let selected = &function2[..default];
    assert!(selected.contains("LexicalFunctionArityArgument::Exact(arity)"));
    assert_eq!(selected.matches("with_lexical_operand(").count(), 2);
}

#[test]
fn selected_fresh_opcode_faults_keep_their_exact_operand_coordinate() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));

    for (marker, reason) in [
        ("fn op_case_end(", "case_clause"),
        ("fn op_badmatch(", "badmatch"),
        ("fn op_try_case_end(", "try_clause"),
    ] {
        let opcode = rust_item(&interp, marker);
        let default = position(
            opcode,
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        );
        let selected = &opcode[..default];
        assert!(selected.contains("request_tagged_operand_error_materialization("));
        assert!(selected.contains("self.cur_module.owner().dispatch_borrow()"));
        assert!(selected.contains(reason));
        assert!(!selected.contains("InterpError::Exception("));
        assert!(!selected.contains("eval_operand("));
    }

    let if_end = rust_item(&interp, "fn op_if_end(");
    let default = position(
        if_end,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let selected = &if_end[..default];
    assert!(selected.contains("request_error_atom_materialization(\"if_clause\")"));
    assert!(!selected.contains("InterpError::Exception("));
}

#[test]
fn selected_func_info_builds_one_resident_function_clause_transaction() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let error = read(root.join("crates/dreamvm-error/src/exception.rs"));

    let request = rust_item(&interp, "fn request_function_clause_materialization(");
    assert!(request.contains("ResidentExceptionRootSelection::x_prefix(arity)"));
    assert!(request.contains("builder.atom(Atom::known(\"function_clause\"))"));
    assert!(request.contains("builder.tuple(&[reason, args])"));
    assert!(
        request.contains("ResidentExceptionInstallMetadata::function_clause_with_top_frame_args()")
    );
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord"] {
        assert!(!request.contains(forbidden));
    }

    let opcode = rust_item(&interp, "fn op_func_info(");
    let default = position(
        opcode,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let selected = &opcode[..default];
    assert!(selected.contains("request_function_clause_materialization(arity)"));
    assert!(!selected.contains("Term::"));
    assert!(!selected.contains("InterpError::Exception("));

    let metadata = rust_item(&error, "pub fn function_clause_with_top_frame_args(");
    assert!(metadata.contains("with_reason_code(6)"));
    assert!(
        metadata.contains("OwnedExceptionTermLayout::new(true, false, false, false, false, false)")
    );
}

#[test]
fn selected_exact_atom_word_stays_inside_the_live_process_scope() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/resident_ops.rs"));

    let backend = rust_item(
        &process,
        "impl CurrentProcessHeapBackend for dreamvm_gc::ProcessTermScope<'_>",
    );
    let context = rust_item(&process, "pub fn atom_word(");
    assert!(backend.contains("self.atom(atom)"));
    assert!(context.contains("self.heap.borrow().atom_word(atom)"));
    for forbidden in ["RegionSetOwner", "Term::", "OffHeapTerm"] {
        assert!(!context.contains(forbidden));
    }
}

#[test]
fn real_exception_trace_fixture_pins_caught_and_uncaught_ordering() {
    let root = workspace_root();
    let fixture =
        read(root.join("crates/dreamvm-test-fixtures/sources/selected_exception_trace.erl"));
    let oracle = read(root.join("crates/dreamvm-sched/tests/selected_exception_trace_oracle.rs"));

    assert!(fixture.contains("Match = [{'_', [], [{exception_trace}]}]"));
    let classify = fixture
        .split_once("classify([")
        .map(|(_, suffix)| suffix)
        .expect("selected exception fixture retains its exact event classifier");
    let caught_inner = position(classify, "caught_inner, 0");
    let caught_outer = position(classify, "caught_outer, 0");
    let caught_continuation = position(classify, "{continued, Caught, nested}");
    let uncaught_inner = position(classify, "uncaught_inner, 0");
    let uncaught_outer = position(classify, "uncaught_outer, 0");
    let uncaught_terminal = position(classify, "{down, Uncaught, _Reason}");
    assert!(caught_inner < caught_outer);
    assert!(caught_outer < caught_continuation);
    assert!(uncaught_inner < uncaught_outer);
    assert!(uncaught_outer < uncaught_terminal);

    for class_reason in [
        "{error, class_error}",
        "{throw, class_throw}",
        "{exit, class_exit}",
    ] {
        assert!(classify.contains(class_reason));
    }
    assert!(oracle.contains("fn run_dream()"));
    assert!(oracle.contains("fn run_pinned_otp()"));
    assert!(oracle.contains("assert_eq!(dream, otp.trim())"));
    assert!(!oracle.contains("#[ignore]"));
}
