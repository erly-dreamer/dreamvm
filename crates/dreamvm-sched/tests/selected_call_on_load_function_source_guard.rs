//! Source laws for selected on-load execution and publication admission.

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
fn selected_call_on_load_projects_the_module_and_enters_the_pending_owner() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = declaration_body(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erlang\" && func_name == \"call_on_load_function\"",
    );

    for required in [
        "with_selected_resident_term",
        "request_bif_badarg_materialization",
        "acquire_pending_on_load(&module)",
        "ExecutionModuleOwner::pending_on_load(lease)",
        "selected_call_trace_preflight(&target, entry_ip)",
        "push_tail_trace_return_frame(return_trace)",
        "return_trace,",
    ] {
        assert!(
            selected.contains(required),
            "selected on-load dispatch lost required authority: {required}"
        );
    }
    for old_authority in [
        ".view()",
        "Term::",
        "maybe_wrap_apply_top_frame",
        "InterpError::Exception",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected on-load dispatch retains old authority: {old_authority}"
        );
    }
}

#[test]
fn runtime_intercept_chain_reaches_the_selected_on_load_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let chain = declaration_body(interp, "fn run_intercept_chain(");
    assert!(chain.contains("self.try_intercept_runtime_bif("));

    let selected = declaration_body(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erlang\" && func_name == \"call_on_load_function\"",
    );
    let projection = selected
        .find("with_selected_resident_term")
        .expect("selected on-load module projection");
    let lease = selected
        .find("acquire_pending_on_load(&module)")
        .expect("pending on-load execution lease");
    let preflight = selected
        .find("selected_call_trace_preflight(&target, entry_ip)")
        .expect("selected call trace preflight");
    let enter = selected
        .find("self.process.ip = entry_ip")
        .expect("on-load bytecode entry terminal");
    assert!(projection < lease && lease < preflight && preflight < enter);
}

#[test]
fn default_on_load_intercept_keeps_the_raw_term_compatibility_path() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let default = declaration_body(
        interp,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"erlang\" && func_name == \"call_on_load_function\"",
    );
    assert!(default.contains("argument.view()"));
    assert!(default.contains("maybe_wrap_apply_top_frame"));
    assert!(default.contains("return_trace: None"));
}

#[test]
fn selected_finish_after_on_load_reuses_the_code_service_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = declaration_body(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erlang\" && func_name == \"finish_after_on_load\"",
    );

    for required in [
        "with_selected_resident_term",
        "decode_selected_boolean",
        "CodeServiceOperation::FinishAfterOnLoad(module)",
        "self.bif_trap_step(",
        "mark_pending_on_load_failed(&module)",
        "request_bif_badarg_materialization(",
        ".atom_word(&true_atom)",
    ] {
        assert!(
            selected.contains(required),
            "selected finish-after-on-load lost required authority: {required}"
        );
    }
    for old_authority in [
        ".view()",
        "Term::",
        "maybe_wrap_apply_top_frame",
        "InterpError::Exception",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected finish-after-on-load retains old authority: {old_authority}"
        );
    }

    let decode_module = selected
        .find("with_selected_resident_term")
        .expect("selected module projection");
    let decode_keep = selected
        .find("decode_selected_boolean")
        .expect("selected keep projection");
    let submit = selected
        .find("CodeServiceOperation::FinishAfterOnLoad(module)")
        .expect("code-service publication terminal");
    assert!(decode_module < decode_keep && decode_keep < submit);
}

#[test]
fn default_finish_after_on_load_keeps_the_raw_term_compatibility_path() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let default = declaration_body(
        interp,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"erlang\" && func_name == \"finish_after_on_load\"",
    );
    assert!(default.contains("module_argument.view()"));
    assert!(default.contains("keep_argument.view()"));
    assert!(default.contains("CodeServiceOperation::FinishAfterOnLoad(module)"));
    assert!(default.contains("InterpError::Exception"));
}

#[test]
fn selected_finish_loading_projects_refs_before_claiming_the_batch() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let decoder = declaration_body(interp, "fn decode_selected_prepared_code_handles(");
    for required in [
        ".visit_list(usize::MAX",
        ".with_ordinary_ref(|_| ())",
        ".try_reserve_exact(elements)",
        ".with_ordinary_ref(Clone::clone)",
        "RegionSetListVisit::Proper",
    ] {
        assert!(
            decoder.contains(required),
            "selected prepared-code decoder lost lexical law: {required}"
        );
    }
    for old_authority in ["ReprView", "Term::", "Vec<Term>"] {
        assert!(
            !decoder.contains(old_authority),
            "selected prepared-code decoder retains old authority: {old_authority}"
        );
    }

    let selected = declaration_body(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erlang\" && func_name == \"finish_loading\"",
    );
    for required in [
        "decode_selected_prepared_code_handles(",
        ".claim_many(&handles)",
        "CodeServiceOperation::FinishLoading { inputs, claim }",
        "self.bif_trap_step(",
        "request_bif_badarg_materialization(\"erlang\", \"finish_loading\", 1)",
    ] {
        assert!(
            selected.contains(required),
            "selected finish-loading transaction lost authority: {required}"
        );
    }
    for old_authority in [
        "prepared_code_handles(&self.process.x_regs[0])",
        ".view()",
        "Term::",
        "InterpError::Exception",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected finish-loading transaction retains old authority: {old_authority}"
        );
    }

    let decode = selected
        .find("decode_selected_prepared_code_handles(")
        .expect("selected prepared-handle decode");
    let claim = selected
        .find(".claim_many(&handles)")
        .expect("prepared batch claim");
    let submit = selected
        .find("CodeServiceOperation::FinishLoading { inputs, claim }")
        .expect("finish-loading trap submission");
    assert!(decode < claim && claim < submit);
}

#[test]
fn default_finish_loading_keeps_the_raw_term_compatibility_path() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let declaration = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"erlang\"\n            && func_name == \"finish_loading\"";
    let start = interp
        .find(declaration)
        .expect("default finish-loading declaration");
    let end = interp[start..]
        .find("\n        let args: Vec<Term>")
        .expect("default finish-loading terminal boundary");
    let default = &interp[start..start + end];
    assert!(default.contains("prepared_code_handles(&self.process.x_regs[0])"));
    assert!(default.contains("CodeServiceOperation::FinishLoading { inputs, claim }"));
    assert!(default.contains("self.bif_trap_step("));
}

#[test]
fn real_beam_and_pinned_otp_cover_the_complete_on_load_sequence() {
    let source = include_str!("../../dreamvm-test-fixtures/sources/on_load_ok.erl");
    assert!(source.contains("-on_load(init/0)."));
    assert!(source.contains("persistent_term:put(on_load_ok_key, on_load_ran)"));

    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned on_load_ok fixture");
    assert!(format!("{repr:?}").contains("on_load_ok"));

    let pipeline = include_str!("code_loading_pipeline.rs");
    assert!(pipeline.contains("raw_finish_loading_runs_public_on_load_continuation"));
    assert!(pipeline.contains("erlang:prepare_loading(finish_after_target"));
    assert!(pipeline.contains("erlang:finish_loading([Handle])"));
    assert!(pipeline.contains("finish_loading_badarg_on_non_handle_list"));
    assert!(pipeline.contains("finish_loading_empty_batch_returns_ok"));
    assert!(pipeline.contains("erlang:call_on_load_function(finish_after_target)"));
    assert!(pipeline.contains("erlang:finish_after_on_load(finish_after_target, true)"));

    let oracle = include_str!("selected_call_on_load_function_oracle.rs");
    assert!(oracle.contains("OtpInstallation::discover()"));
    assert!(oracle.contains("badarg_shape(42)"));
    assert!(oracle.contains("badarg_shape(on_load_missing)"));
    assert!(oracle.contains("finish_badarg_shape(42, true)"));
    assert!(oracle.contains("finish_badarg_shape(on_load_missing, true)"));
    assert!(oracle.contains("finish_badarg_shape(on_load_ok, invalid_keep)"));
    assert!(oracle.contains("finish_loading_badarg_shape([{not_a_handle}])"));
    assert!(oracle.contains("finish_loading_badarg_shape([Prepared | improper])"));
    assert!(oracle.contains("finish_loading_badarg_shape([make_ref()])"));
    assert!(oracle.contains("erlang:finish_loading([DuplicatePrepared, DuplicatePrepared])"));
    assert!(oracle.contains("erlang:finish_loading([DuplicatePrepared])"));
}
