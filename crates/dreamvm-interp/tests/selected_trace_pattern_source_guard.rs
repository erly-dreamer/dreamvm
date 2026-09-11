//! Structural guard for selected lexical trace-pattern authority.

use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/rust_source.rs"]
mod rust_source;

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

fn declaration_body_at(source: &str, start: usize) -> &str {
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
    panic!("declaration body closes at byte {start}")
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    declaration_body_at(source, start)
}

fn declaration_bodies<'source>(
    source: &'source str,
    declaration: &str,
) -> Vec<(usize, &'source str)> {
    source
        .match_indices(declaration)
        .map(|(start, _)| (start, declaration_body_at(source, start)))
        .collect()
}

fn has_immediate_attribute(source: &str, item_start: usize, attribute: &str) -> bool {
    let line_start = source[..item_start]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    assert!(
        source[line_start..item_start].trim().is_empty(),
        "guarded item begins after non-whitespace on its declaration line"
    );

    let mut attribute_start = line_start;
    while attribute_start > 0 {
        let previous_end = attribute_start - 1;
        let previous_start = source[..previous_end]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
        let previous = source[previous_start..previous_end].trim();
        if !previous.starts_with("#[") {
            break;
        }
        attribute_start = previous_start;
    }
    source[attribute_start..line_start]
        .lines()
        .any(|line| line.trim() == attribute)
}

#[test]
fn trace_pattern_source_is_role_only_until_exact_detachment() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let request = declaration_body(&interp, "pub struct SelectedTracePatternSourceRequest");
    let holder = declaration_body(&interp, "struct SelectedTracePatternCompileHolder");

    for source_owner in ["ExecutionWord", "Term", "OffHeapTerm", "OwnedTerm"] {
        assert!(
            !request.contains(source_owner),
            "source request must not retain {source_owner}"
        );
    }
    for raw_owner in ["ExecutionWord", "Term", "OffHeapTerm"] {
        assert!(
            !holder.contains(raw_owner),
            "compile holder must not retain {raw_owner}"
        );
    }
    assert!(holder.contains("state: SelectedTracePatternCompileState"));

    let source_word = declaration_body(&interp, "pub fn selected_trace_pattern_source_word");
    assert!(source_word.contains("self.x_regs"));
    assert!(source_word.contains(".get(1)"));
    assert!(source_word.contains(".copied()"));
    assert!(!source_word.contains("clone"));
    assert!(!source_word.contains("OwnedTerm"));
}

#[test]
fn trace_pattern_publication_is_vm_and_generation_qualified() {
    let provider = read("crates/dreamvm-bif-erlang/src/trace.rs");
    let publish = declaration_body(
        &provider,
        "pub fn publish_selected_call_pattern_if_generation",
    );
    assert!(publish.contains("vm: &crate::vm_registries::VmRegistries"));
    assert!(publish.contains("expected_generation: u64"));
    assert!(publish.contains("current_generation != expected_generation"));
    assert!(publish.contains("publication,"));
    assert!(publish.contains(".store(next_generation, Ordering::Release)"));
    assert!(!publish.contains("trace_vm()"));
    assert!(!publish.contains("current_vm"));

    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let intercept = declaration_body(&interp, "fn try_intercept_selected_trace_pattern");
    assert!(intercept.contains("let (Some(vm), Some(terms))"));
    assert!(intercept.contains("publish_selected_call_pattern_if_generation"));
    assert!(intercept.contains("downcast_arc::<SelectedTraceMatchProgram>()"));
    assert!(!intercept.contains("trace_vm()"));
    assert!(!intercept.contains("current_vm"));
}

#[test]
fn result_immediate_uses_only_the_exact_process_term_context() {
    let process = read("crates/dreamvm-process/src/resident_ops.rs");
    let context_small = declaration_body(&process, "pub fn small_word");
    assert!(context_small.contains("self.heap.borrow().small_word(value)"));
    assert!(!context_small.contains("execution_word_proof"));

    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let finish = declaration_body(&interp, "fn finish_selected_trace_pattern");
    assert!(finish.contains("ctx.term_context"));
    assert!(finish.contains(".small_word(count)"));
    assert!(!finish.contains("ExecutionWord::small"));
    assert!(!finish.contains("execution_word_proof"));
    let trace_finish = declaration_body(&interp, "fn finish_selected_trace_count");
    assert!(trace_finish.contains("ctx.term_context"));
    assert!(trace_finish.contains(".small_word(count)"));
    assert!(!trace_finish.contains("ExecutionWord::small"));
    assert!(!trace_finish.contains("execution_word_proof"));
    assert_eq!(
        interp.matches(".small_word(count)").count(),
        2,
        "only the two selected lexical trace terminals use this constructor"
    );
}

#[test]
fn call_trace_holder_and_destination_recipe_retain_no_resident_source() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let holder = declaration_body(&interp, "struct SelectedCallTraceEvaluationHolder");
    let pending = declaration_body(&interp, "struct SelectedCallTracePendingEmission");
    let process = read("crates/dreamvm-process/src/inbox.rs");
    let recipe = declaration_body(&process, "pub struct ResidentCallTraceRecipe");

    for declaration in [holder, pending, recipe] {
        for forbidden in ["ExecutionWord", "Term", "OffHeapTerm", "OwnedTerm"] {
            assert!(
                !declaration.contains(forbidden),
                "selected call-trace state must not retain {forbidden}"
            );
        }
    }
    for required in [
        "tracee: dreamvm_term::Pid",
        "module: erly_symbols::Atom",
        "function: erly_symbols::Atom",
        "arity: u32",
    ] {
        assert!(
            recipe.contains(required),
            "the destination recipe lost rootless identity: {required}"
        );
    }
}

#[test]
fn selected_call_preflight_is_generation_exact_and_precedes_the_body() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let preflight = declaration_body(&interp, "fn selected_call_trace_preflight_mfa");
    for required in [
        ".filter(|route| route.local)",
        "routes.len() != 1",
        "TRACE_ARITY_ONLY",
        "selected_trace_pattern_generation(vm)",
        "downcast_arc::<SelectedTraceMatchProgram>()",
        "SelectedTraceMatchEvaluationWorkspace::new(program)",
        "ResidentCallTraceRecipe::new(",
        "SelectedExceptionFromTraceMark::new(",
        "holder.armed_return_trace",
        "outcome.return_trace != outcome.exception_trace",
        "outcome.exception_trace && !supports_exception_trace",
    ] {
        assert!(
            preflight.contains(required),
            "selected call preflight lost exact qualification: {required}"
        );
    }
    assert!(!preflight.contains("trace_vm()"));
    assert!(!preflight.contains("current_vm"));

    for declaration in [
        "fn op_call<const JIT: bool>(",
        "fn op_call_only<const JIT: bool>(",
    ] {
        let call = declaration_body(&interp, declaration);
        let preflight_at = call
            .find("selected_call_trace_preflight")
            .expect("a selected local call evaluates tracing");
        let jit_at = call
            .find("self.try_jit_local_leaf")
            .expect("the local call retains its JIT route");
        let body_at = call
            .rfind("self.process.ip = target_ip")
            .expect("the local call eventually enters the callee");
        assert!(preflight_at < jit_at && jit_at < body_at, "{declaration}");
    }

    let synthetic = declaration_body(&interp, "fn dispatch_synthetic_user_mfa(");
    let synthetic_preflight = synthetic
        .find("selected_call_trace_preflight")
        .expect("synthetic calls share the selected preflight");
    assert!(synthetic_preflight < synthetic.find("enter_tail_module").unwrap());
    assert!(synthetic_preflight < synthetic.rfind("self.process.ip = entry_ip").unwrap());

    let fun = declaration_body(&interp, "fn dispatch_call_fun_term(");
    let fun_preflight = fun
        .rfind("selected_call_trace_preflight")
        .expect("regular fun calls share the selected preflight");
    assert!(fun_preflight < fun.rfind("ensure_x").unwrap());
    assert!(fun_preflight < fun.rfind("self.process.ip = entry_ip").unwrap());

    let funnel = declaration_body(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let funnel_preflight = funnel
        .find("selected_named_call_trace_preflight")
        .expect("resolved MFAs share one selected preflight");
    let continuation = funnel
        .find("before_body(self)")
        .expect("route-specific continuation commits after preflight");
    let intercept = funnel
        .find("run_intercept_chain")
        .expect("the intercept route remains below the preflight");
    let static_bif = funnel
        .find("dispatch_static_bif_call")
        .expect("the static BIF route remains below the preflight");
    assert!(funnel_preflight < continuation);
    assert!(continuation < intercept && continuation < static_bif);

    let named = declaration_body(&interp, "fn selected_named_call_trace_preflight(");
    let export_at = named
        .find("exports.is_exported")
        .expect("named targets require the exact export catalog");
    let holder_at = named
        .find("selected_call_trace_preflight_mfa")
        .expect("an exported target reaches the shared holder");
    assert!(export_at < holder_at);
    assert!(named.contains("selected_call_trace_preflight_mfa(module, function, arity, false)"));
    assert!(!named.contains("current_vm"));
    assert!(!named.contains("trace_vm()"));
}

#[test]
fn exception_trace_is_armed_before_every_selected_bytecode_entry() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let holder = declaration_body(&interp, "struct SelectedCallTraceEvaluationHolder");
    assert!(holder.contains("supports_exception_trace: bool"));
    assert!(holder.contains("armed_return_trace: Option<Box<ReturnTraceMark>>"));

    for (declaration, install) in [
        (
            "fn op_call<const JIT: bool>(",
            "return_trace: return_trace_mark",
        ),
        (
            "fn op_call_only<const JIT: bool>(",
            "push_tail_trace_return_frame(mark)",
        ),
        (
            "fn dispatch_synthetic_user_mfa(",
            "push_tail_trace_return_frame(return_trace)",
        ),
        (
            "fn dispatch_call_fun_term(",
            "return_trace: return_trace_mark",
        ),
    ] {
        let body = declaration_body(&interp, declaration);
        let preflight = body
            .rfind("selected_call_trace_preflight")
            .expect("selected bytecode entry freezes its exception mark");
        let mark_install = body[preflight..]
            .find(install)
            .map(|offset| preflight + offset)
            .unwrap_or_else(|| {
                panic!("selected bytecode entry installs the frozen mark: {declaration}")
            });
        let body_entry = body
            .rfind("self.process.ip =")
            .expect("selected bytecode entry enters its body");
        assert!(
            preflight < mark_install && mark_install < body_entry,
            "{declaration}"
        );
    }

    let preflight = declaration_body(&interp, "fn selected_call_trace_preflight_mfa");
    let unsupported = preflight
        .find("outcome.exception_trace && !supports_exception_trace")
        .expect("unsupported named routes reject exception actions");
    let publication = preflight
        .find("ResidentCallTraceRecipe::new(")
        .expect("accepted bytecode routes publish their call event");
    assert!(unsupported < publication);
}

#[test]
fn selected_pending_bytecode_coordinate_retains_no_term_owner() {
    let error = read("crates/dreamvm-error/src/lib.rs");
    let variant_start = error
        .find("BytecodeTracePending {")
        .expect("selected bytecode callbacks retain a trace-pending coordinate");
    let variant_end = error[variant_start..]
        .find("NativePending {")
        .map(|offset| variant_start + offset)
        .expect("the next execution variant bounds the trace coordinate");
    let variant = &error[variant_start..variant_end];
    for forbidden in ["ExecutionWord", "Term", "OffHeapTerm", "OwnedTerm"] {
        assert!(
            !variant.contains(forbidden),
            "the higher-order trace coordinate must not retain {forbidden}"
        );
    }
}

#[test]
fn selected_higher_order_callbacks_bypass_the_default_pending_stack() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;
    let default_only = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let selected_only = "#[cfg(feature = \"term-heap-kernel-migration\")]";

    for signature in [
        "fn setup_closure_entry(",
        "fn dispatch_pending_native_apply_fun(",
        "fn resume_pending_callable_admission(",
    ] {
        for (offset, _) in production.match_indices(signature) {
            assert!(
                has_immediate_attribute(production, offset, default_only),
                "the legacy apply-fun producer remains default-only: {signature}",
            );
        }
    }

    let constructor = "Err(InterpError::ApplyFunRequested {";
    let mut accounted_constructors = 0usize;
    for signature in [
        "fn ho_tail_apply_fun_call(",
        "fn handle_sentinel_with_pending_apply_fun(",
        "fn try_intercept_apply2(",
        "fn bif_apply_fun_call_step(",
        "fn finish_ho_bif_step(",
        "fn op_gc_bif1(",
        "fn op_gc_bif2(",
        "fn op_gc_bif3(",
        "fn op_bif0(",
        "fn op_bif1(",
        "fn op_bif2(",
        "fn op_bif3(",
    ] {
        let mut declaration_constructors = 0usize;
        for (offset, body) in declaration_bodies(production, signature) {
            let body_constructors = body.matches(constructor).count();
            if body_constructors == 0 {
                continue;
            }
            assert!(
                has_immediate_attribute(production, offset, default_only),
                "an apply-fun constructor escaped its default-only declaration: {signature}",
            );
            declaration_constructors += body_constructors;
        }
        assert!(
            declaration_constructors > 0,
            "the accounted producer declaration disappeared: {signature}"
        );
        accounted_constructors += declaration_constructors;
    }
    assert_eq!(
        accounted_constructors,
        production.matches(constructor).count(),
        "every production ApplyFunRequested constructor must belong to an accounted default-only declaration"
    );

    for signature in [
        "fn try_intercept_apply2(",
        "fn op_gc_bif1(",
        "fn op_gc_bif2(",
        "fn op_gc_bif3(",
        "fn op_bif0(",
        "fn op_bif1(",
        "fn op_bif2(",
        "fn op_bif3(",
    ] {
        let (offset, selected) = declaration_bodies(production, signature)
            .into_iter()
            .find(|(offset, _)| has_immediate_attribute(production, *offset, selected_only))
            .unwrap_or_else(|| panic!("missing selected opcode route: {signature}"));
        assert!(has_immediate_attribute(production, offset, selected_only));
        assert!(
            !selected.contains(constructor),
            "the selected opcode route must not produce the default apply-fun park: {signature}",
        );
    }

    let funnel = declaration_body(production, "fn dispatch_resolved_mfa_after_preflight(");
    for branch in [
        "            if module_name == \"lists\"\n",
        "            if module_name == \"maps\"\n",
        "            if module_name == \"ssl\"\n",
        "                let ets_ho_idx = if ets_idx.is_none() {",
        "                if let Some(ho_idx) = ets_ho_idx {",
    ] {
        let offset = funnel
            .find(branch)
            .unwrap_or_else(|| panic!("missing guarded legacy HO branch: {branch}"));
        assert!(
            has_immediate_attribute(funnel, offset, default_only),
            "selected MFA dispatch must bypass the legacy HO producer: {branch}",
        );
    }

    let run_loop_source = read("crates/dreamvm-sched/src/run_loop/mod.rs");
    let run_loop = rust_source::code(&run_loop_source);
    let external_start = run_loop
        .find(
            "Err(InterpError::ApplyFunRequested {\n                    execution:\n                        execution @ dreamvm_error::ApplyFunExecution::ExternalAutoloadPending",
        )
        .expect("the default scheduler retains the external-fun autoload arm");
    assert!(has_immediate_attribute(
        &run_loop_source,
        external_start,
        default_only
    ));
    let generic_start = run_loop
        .find("Err(InterpError::ApplyFunRequested {\n                    execution,")
        .expect("the default scheduler retains the apply-fun park arm");
    assert!(external_start < generic_start);
    let external = &run_loop[external_start..generic_start];
    let external_push = external
        .find("task.interp.pending_apply_fun.push(PendingApplyFun {")
        .expect("external autoload roots its exact continuation");
    let external_balance = external
        .find("task.interp.higher_order_continuations_are_balanced()")
        .expect("external autoload proves caller and continuation balance");
    let external_wait = external
        .find("proc.status = ProcessStatus::Waiting")
        .expect("external autoload parks only after installing roots");
    let external_effect = external
        .find("post_effect = PostBeamSlotEffect::Autoload")
        .expect("external autoload exposes its effect last");
    assert!(
        external_push < external_balance
            && external_balance < external_wait
            && external_wait < external_effect
    );
    assert!(!external.contains("take_callable_admission_future()"));

    assert!(has_immediate_attribute(
        &run_loop_source,
        generic_start,
        default_only
    ));
    let generic_end = run_loop[generic_start..]
        .find("Err(InterpError::HaltCalled)")
        .map(|offset| generic_start + offset)
        .expect("the next scheduler error arm bounds apply-fun parking");
    let generic = &run_loop[generic_start..generic_end];
    assert!(generic.contains("task.interp.pending_apply_fun.push(PendingApplyFun {"));
    assert!(generic.contains("take_callable_admission_future()"));
    assert!(!generic.contains("ExternalAutoloadPending"));
    assert_eq!(
        run_loop
            .matches("task.interp.pending_apply_fun.push(PendingApplyFun {")
            .count(),
        2,
        "only the two cfg-default scheduler arms may install legacy apply-fun continuations"
    );

    let settled_start = run_loop
        .find("Err(InterpError::ExternalFunAutoloadResolved { module })")
        .expect("the resolved external callback has an exact settlement arm");
    assert!(has_immediate_attribute(
        &run_loop_source,
        settled_start,
        default_only
    ));
    let settled_end = run_loop[settled_start..]
        .find("Err(InterpError::ApplyFunRequested {")
        .map(|offset| settled_start + offset)
        .expect("apply-fun admission bounds resolved waiter settlement");
    rust_source::ordered(
        &run_loop[settled_start..settled_end],
        &[
            ".discard_waiter_exact(&erl_pid, &module)",
            "proc.status = ProcessStatus::Runnable",
            "RunResult::Yielded(erl_pid)",
        ],
    );

    let coordinator_source = read("crates/dreamvm-sched/src/autoload.rs");
    let coordinator_begin = rust_source::item(
        &coordinator_source,
        "pub(crate) fn begin(&mut self, module: &AtomIndex, caller: &DreamPid)",
    );
    let coordinator_begin_code = rust_source::code(coordinator_begin);
    assert!(coordinator_begin_code.contains("self.completions.get(&caller_key)"));
    assert!(!coordinator_begin_code.contains("self.completions.remove(&caller_key)"));
    rust_source::ordered(
        &coordinator_begin_code,
        &[
            "self.completions.get(&caller_key)",
            "BeginFlight::CompletionPending",
        ],
    );

    let completion_pending_start = run_loop
        .find("AutoloadRequest::CompletionPending => {")
        .expect("the default post-effect recognizes a retained completion");
    assert!(has_immediate_attribute(
        &run_loop_source,
        completion_pending_start,
        default_only
    ));
    let completion_pending_end = run_loop[completion_pending_start..]
        .find("AutoloadRequest::Failed(")
        .map(|offset| completion_pending_start + offset)
        .expect("the failure arm bounds the retained-completion branch");
    let completion_pending = &run_loop[completion_pending_start..completion_pending_end];
    assert!(completion_pending.contains("resume_beam_after_autoload(&pid, None)"));
    for forbidden in [
        "take_completion",
        "discard_waiter",
        "failed_autoload",
        "trace_autoload",
    ] {
        assert!(
            !completion_pending.contains(forbidden),
            "the post-effect may only make the retained-terminal caller runnable: {forbidden}",
        );
    }
    let slot_completion = declaration_body(&run_loop, "fn apply_autoload_completion(");
    assert!(slot_completion.contains(".take_completion(pid)"));

    let import = run_loop
        .find("use dreamvm_process::PendingApplyFun;")
        .expect("the default scheduler imports its exact continuation owner");
    assert!(has_immediate_attribute(
        &run_loop_source,
        import,
        default_only
    ));
}

#[test]
fn selected_call_publication_revalidates_and_conserves_the_recipe() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let take = declaration_body(&interp, "pub fn take_selected_call_trace_emission");
    assert!(take.contains("current_provider_generation: u64"));
    assert!(take.contains(".provider_generation"));
    assert!(take.contains("!= current_provider_generation"));
    assert!(take.contains("self.selected_call_trace = None"));

    let scheduler = read("crates/dreamvm-sched/src/process_kernel.rs");
    let publish = declaration_body(
        &scheduler,
        "pub(crate) fn publish_running_selected_call_trace",
    );
    let generation_at = publish
        .find("selected_trace_pattern_generation(vm)")
        .expect("publication revalidates the exact VM generation");
    let take_at = publish
        .find("take_selected_call_trace_emission")
        .expect("publication withdraws the destination recipe");
    let commit_at = publish
        .find("commit_prepared_resident_signal_delivery")
        .expect("publication eventually commits the destination batch");
    let complete_at = publish
        .rfind("complete_selected_call_trace_emission")
        .expect("publication acknowledges the same-IP boundary");
    assert!(generation_at < take_at && take_at < commit_at && commit_at < complete_at);
    assert!(publish.contains("restore_selected_call_trace_emission"));
    assert!(publish.contains("RunningResidentMaterialization::Retry(request)"));
}

#[test]
fn unsupported_selected_trace_surface_fails_before_registry_mutation() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let trace = declaration_body(&interp, "fn try_intercept_selected_trace(");
    let flags_at = trace
        .find("TRACE_ARITY_ONLY")
        .expect("the initial selected call subset requires arity-only events");
    let mutation_at = trace
        .find("update_process_trace")
        .expect("the checked trace request eventually mutates its tracee");
    assert!(flags_at < mutation_at);

    let trace_pattern = declaration_body(&interp, "fn try_intercept_selected_trace_pattern(");
    let dialect_at = trace_pattern
        .find("supports_rootless_call_v1")
        .expect("compiled programs pass the exact live dialect gate");
    let publication_at = trace_pattern
        .rfind("publish_selected_call_pattern_if_generation")
        .expect("the admitted program is published atomically");
    assert!(dialect_at < publication_at);
}

#[test]
fn vm_trace_authority_is_explicit_and_constructed_contexts_fail_closed() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let context = declaration_body(&interp, "pub struct ProcessBifCtx<'a>");
    assert!(context.contains("pub vm_registries: Option<&'a dreamvm_bif_erlang::VmRegistries>"));
    let constructed = declaration_body(&interp, "pub fn for_test(");
    assert!(
        constructed
            .contains("Self::for_test_with_current(table, process_bif_table, atom_table, None)")
    );
    assert!(!constructed.contains("vm_registries"));
    let initialized = declaration_body(&interp, "fn for_test_with_current(");
    assert!(initialized.contains("vm_registries: None"));
    assert!(!initialized.contains("current_vm()"));

    let run_loop = read("crates/dreamvm-sched/src/run_loop/mod.rs");
    let production = declaration_body(&run_loop, "let mut proc_ctx = ProcessBifCtx {");
    assert!(production.contains("vm_registries: Some(slot.env.vm_registries.as_ref())"));
    assert!(!production.contains("current_vm()"));
}
