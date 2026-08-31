//! Source laws for the selected sequential-tracer system-info transaction.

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

fn assert_default_only(source: &str, declaration: &str) {
    let offset = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let prefix = &source[..offset];
    let line = prefix.lines().rev().find(|line| !line.trim().is_empty());
    assert_eq!(
        line.map(str::trim),
        Some("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "legacy authority must remain default-only: {declaration}"
    );
}

#[test]
fn selected_system_info_freezes_one_lexical_registry_answer() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = declaration_body(
        interp,
        "fn try_intercept_selected_system_info_sequential_tracer(",
    );
    for required in [
        "selected_system_info_sequential_tracer_replay_ready(",
        "with_selected_resident_term(",
        "atom_name_is(\"sequential_tracer\")",
        "let vm = ctx.vm_registries?",
        ".system_seq_tracer",
        "PoisonError::into_inner",
        "SystemInfoSequentialTracerAnswer::Tracer(pid)",
        "SystemInfoSequentialTracerAnswer::False",
        "prepare_selected_system_info_sequential_tracer(",
        "finish_resident_stateless_bif_replay()",
    ] {
        assert!(
            selected.contains(required),
            "selected system-info route lost required authority: {required}"
        );
    }
    for old_authority in [
        "current_or_fallback",
        "get_system_seq_tracer",
        ".view()",
        "Term::",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected system-info route retains raw authority: {old_authority}"
        );
    }

    let replay = selected
        .find("selected_system_info_sequential_tracer_replay_ready(")
        .expect("replay gate");
    let lexical = selected
        .find("with_selected_resident_term(")
        .expect("lexical key projection");
    let snapshot = selected
        .find(".system_seq_tracer")
        .expect("registry snapshot");
    let reserve = selected
        .find("prepare_selected_system_info_sequential_tracer(")
        .expect("holder reservation");
    assert!(replay < lexical && lexical < snapshot && snapshot < reserve);
}

#[test]
fn selected_answer_uses_the_existing_zero_root_return_build_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let plan = declaration_body(interp, "impl SystemInfoSequentialTracerAnswer {");
    for required in [
        "PreparedTermBuildPlan::build(0",
        "builder.atom(erly_symbols::Atom::known(\"sequential_tracer\"))",
        "builder.atom(erly_symbols::Atom::known(\"false\"))",
        "builder.pid(pid)",
        "builder.tuple(&[tag, tracer])",
        "builder.select_result(answer)",
    ] {
        assert!(
            plan.contains(required),
            "sequential-tracer plan lost exact result law: {required}"
        );
    }

    let invoke = declaration_body(interp, "pub fn invoke_resident_stateless_bif(");
    assert!(invoke.contains("ResidentBifTarget::SystemInfoSequentialTracer"));
    assert!(invoke.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));
    assert!(invoke.contains("system_info_sequential_tracer"));

    let replay = declaration_body(interp, "fn finish_resident_stateless_bif_replay(");
    assert!(replay.contains("write_process_word(holder.destination, holder.result)"));
    assert!(replay.contains("ResidentStatelessBifSite::CallExtOnly"));
    assert!(replay.contains("self.tail_return_step()"));

    let kernel = include_str!("../src/process_kernel.rs");
    let settlement = declaration_body(
        kernel,
        "pub(crate) fn install_running_resident_stateless_bif(",
    );
    assert!(settlement.contains("finish_resident_stateless_bif_return_build"));
    assert!(settlement.contains("ResidentBifTarget::SystemInfoSequentialTracer"));
}

#[test]
fn generic_system_info_behavior_and_ambient_getter_remain_default_only() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let sites = declaration_body(interp, "enum DispatchSite {");
    for site in [
        "CallExt,",
        "CallExtOnly,",
        "Apply,",
        "ApplyLast,",
        "CallFun,",
        "CallFunLast,",
        "Apply2 { is_tail: bool },",
        "Apply3 { is_tail: bool },",
    ] {
        assert!(
            sites.contains(site),
            "runtime producer set lost site: {site}"
        );
    }
    let chain = declaration_body(interp, "fn run_intercept_chain(");
    assert!(chain.contains(
        "self.try_intercept_runtime_bif(module_name, func_name, dest_arity, arity, site)"
    ));

    let runtime = declaration_body(interp, "fn try_intercept_runtime_bif(");
    let selected = runtime
        .find("try_intercept_selected_system_info_sequential_tracer")
        .expect("selected sequential-tracer gate");
    let generic_args = runtime
        .find("let args: Vec<Term>")
        .expect("default generic runtime argument collection");
    assert!(selected < generic_args);

    let system_info = include_str!("../../dreamvm-interp/src/dispatch/runtime_system_info.rs");
    assert_default_only(system_info, "\"sequential_tracer\" => {");
    let default = declaration_body(system_info, "\"sequential_tracer\" => {");
    assert!(default.contains("get_system_seq_tracer()"));
    assert!(default.contains("Term::pid(pid)"));
    assert!(default.contains("atom(\"false\")"));

    let seq_trace = include_str!("../../dreamvm-bif-erlang/src/seq_trace.rs");
    assert_default_only(seq_trace, "pub fn get_system_seq_tracer(");
}

#[test]
fn real_beam_and_pinned_otp_cover_false_pid_and_clear_results() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_trace_observability_diff.rs");
    assert!(oracle.contains("OTP 29.0.5"));
    assert!(oracle.contains("seq_trace:get_system_tracer()"));
    assert!(oracle.contains("seq_trace:set_system_tracer(self())"));
    assert!(oracle.contains("seq_trace:get_system_tracer() =:= self()"));
    assert!(oracle.contains("seq_trace:set_system_tracer(false) =:= self()"));
    assert!(oracle.contains("st_sys_tracer_cleared"));
}
