//! Source laws for selected `erl_debugger:breakpoint/3` verdict settlement.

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

fn cfg_block<'source>(source: &'source str, cfg: &str) -> &'source str {
    let start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("cfg block must open");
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
    panic!("cfg block must close: {cfg}")
}

#[test]
fn selected_breakpoint_verdict_reads_words_and_uses_the_live_holder() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let intercept = declaration_body(interp, "fn try_intercept_erl_debugger_breakpoint(");
    let selected = cfg_block(
        intercept,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    assert!(selected.contains("with_selected_resident_term"));
    assert!(selected.contains("value.as_atom()"));
    assert!(selected.contains(".as_small()"));
    assert!(selected.contains("debugger_loaded_module(&m_atom)"));
    assert!(selected.contains("breakpoint_lines.contains_line(line)"));
    assert!(selected.contains("line_map.contains_line(line)"));
    assert!(selected.contains("prepare_selected_erl_debugger_breakpoint_verdict"));
    assert!(selected.contains("finish_resident_stateless_bif_replay"));
    for old_authority in [
        ".view()",
        "Term::",
        "finish_intercept_value",
        "advance_after_intercept",
        "InterpError::Exception",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected debugger verdict retains old authority: {old_authority}"
        );
    }

    let default = cfg_block(
        intercept,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(default.contains("self.process.x_regs[0].view()"));
    assert!(default.contains("Term::tuple"));
    assert!(default.contains("self.advance_after_intercept(is_tail)"));
}

#[test]
fn breakpoint_taxonomy_uses_the_rootless_stateless_result_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let prepare = declaration_body(
        interp,
        "fn prepare_selected_erl_debugger_breakpoint_verdict(",
    );
    assert!(prepare.contains("ResidentBifTarget::ErlDebuggerBreakpointVerdict"));
    assert!(prepare.contains("Register::X(0)"));
    assert!(prepare.contains("Label::NO_FAIL"));
    assert!(prepare.contains("erl_debugger_breakpoint = Some(verdict)"));

    let plan = declaration_body(interp, "impl ErlDebuggerBreakpointVerdict");
    assert!(plan.contains("PreparedTermBuildPlan::build(0"));
    assert!(plan.contains("Self::ModuleMissing(module)"));
    assert!(plan.contains("Self::LineRejected { unsupported, line }"));
    assert!(plan.contains("builder.select_result(result)"));

    let invoke = declaration_body(interp, "pub fn invoke_resident_stateless_bif(");
    assert!(invoke.contains("ResidentBifTarget::ErlDebuggerBreakpointVerdict"));
    assert!(invoke.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));

    let kernel = include_str!("../src/process_kernel.rs");
    let terminal = declaration_body(kernel, "fn install_running_resident_stateless_bif(");
    assert!(terminal.contains("build_running_resident_stateless_term"));
    assert!(terminal.contains("finish_resident_stateless_bif_return_build"));
    assert!(terminal.contains("ResidentBifTarget::ErlDebuggerBreakpointVerdict"));

    for source in [
        include_str!("../src/task.rs"),
        include_str!("../src/root_inventory.rs"),
        include_str!("../src/run_loop/mod.rs"),
    ] {
        assert!(!source.contains("ErlDebuggerBreakpointVerdict"));
    }
}

#[test]
fn selected_breakpoint_enumeration_snapshots_into_the_live_map_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let intercept = declaration_body(interp, "fn try_intercept_erl_debugger_breakpoints(");
    let selected = cfg_block(
        intercept,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    for required in [
        "selected_erl_debugger_breakpoint_replay_ready",
        "with_selected_resident_term",
        "value.as_atom()",
        ".as_small()",
        "debugger_loaded_module(&m_atom)",
        "ErlDebuggerBreakpointEnumeration::ModuleMissing",
        "ErlDebuggerBreakpointEnumeration::FunctionModuleMissing",
        "ErlDebuggerBreakpointEnumeration::FunctionMissing",
        "ErlDebuggerBreakpointEnumeration::Module(snapshots)",
        "ErlDebuggerBreakpointEnumeration::Function(lines)",
        "debugger::is_line_breakpoint",
        "prepare_selected_erl_debugger_breakpoint_verdict",
        "finish_resident_stateless_bif_replay",
        "request_error_atom_materialization(\"badarg\")",
    ] {
        assert!(
            selected.contains(required),
            "selected debugger enumeration lost {required}"
        );
    }
    for old_authority in [
        ".view()",
        "Term::",
        "finish_intercept_value",
        "advance_after_intercept",
        "InterpError::Exception",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected debugger enumeration retains old authority: {old_authority}"
        );
    }
    let snapshot = selected
        .find("let verdict = match self.debugger_loaded_module(&m_atom)")
        .expect("the selected producer must snapshot the loaded generation");
    let publish = selected
        .find("prepare_selected_erl_debugger_breakpoint_verdict")
        .expect("the selected producer must publish the snapshot request");
    assert!(
        snapshot < publish,
        "the complete snapshot must precede yielding"
    );

    let verdict = declaration_body(interp, "impl ErlDebuggerBreakpointVerdict");
    assert!(verdict.contains("ErlDebuggerBreakpointEnumeration::Module(functions)"));
    assert!(verdict.contains("ErlDebuggerBreakpointEnumeration::Function(lines)"));
    assert!(verdict.contains("build_debugger_breakpoint_lines"));
    assert!(verdict.contains("builder.canonical_map"));
    assert!(verdict.contains("PreparedTermBuildPlan::build(0"));
    assert!(verdict.contains("builder.select_result(result)"));

    let prepare = declaration_body(
        interp,
        "fn prepare_selected_erl_debugger_breakpoint_verdict(",
    );
    assert!(prepare.contains("ResidentBifTarget::ErlDebuggerBreakpointVerdict"));
    assert!(prepare.contains("Register::X(0)"));
    assert!(prepare.contains("erl_debugger_breakpoint = Some(verdict)"));

    let default = cfg_block(
        intercept,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(default.contains("self.process.x_regs[0].view()"));
    assert!(default.contains("Term::map_from_pairs"));
    assert!(default.contains("self.advance_after_intercept(is_tail)"));
}

#[test]
fn selected_erts_debug_breakpoint_commits_one_lexical_count_verdict() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let intercept = declaration_body(interp, "fn try_intercept_erts_debug_breakpoint(");
    let selected = cfg_block(
        intercept,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    for required in [
        "with_selected_resident_term",
        "spec.tuple_arity()",
        ".with_tuple_element(0",
        ".with_tuple_element(1",
        ".with_tuple_element(2",
        "request_error_atom_materialization(\"badarg\")",
        "prepare_selected_erts_debug_breakpoint_verdict",
        "finish_resident_stateless_bif_replay",
    ] {
        assert!(
            selected.contains(required),
            "selected erts_debug breakpoint lost {required}"
        );
    }
    for old_authority in [
        ".view()",
        "Term::",
        "finish_intercept_value",
        "advance_after_intercept",
        "InterpError::Exception",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected erts_debug breakpoint retains old authority: {old_authority}"
        );
    }

    let prepare = declaration_body(interp, "fn prepare_selected_erts_debug_breakpoint_verdict(");
    assert!(prepare.contains("ResidentBifTarget::ErlDebuggerBreakpointVerdict"));
    assert!(prepare.contains("Register::X(0)"));
    assert!(prepare.contains("Label::NO_FAIL"));
    assert!(prepare.contains("erl_debugger_breakpoint = Some(verdict)"));

    let verdict = declaration_body(interp, "impl ErlDebuggerBreakpointVerdict");
    assert!(verdict.contains("Self::MatchCount { count, .. }"));
    assert!(verdict.contains("builder.small(count)"));
    assert!(verdict.contains("if *count == 0"));
    assert!(verdict.contains("breakpoint::set_interpreted(module.clone())"));
    assert!(verdict.contains("breakpoint::clear_interpreted(module)"));

    let replay = declaration_body(interp, "fn finish_resident_stateless_bif_replay(");
    let commit = replay
        .find("verdict.commit();")
        .expect("replay must commit the breakpoint registry verdict");
    let publish = replay
        .find(".write_process_word(holder.destination, holder.result)")
        .expect("replay must publish the built count");
    assert!(
        commit < publish,
        "registry commit must precede X0 publication"
    );

    let default = cfg_block(
        intercept,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(default.contains("self.process.x_regs[0]"));
    assert!(default.contains("Term::int(count as i64)"));
    assert!(default.contains("self.advance_after_intercept(is_tail)"));
}

#[test]
fn selected_interpreted_module_reroute_builds_args_through_the_live_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let reroute = declaration_body(interp, "fn try_reroute_breakpoint(");
    let target_words = reroute
        .find("let (target_module, target_function)")
        .expect("the selected reroute must resolve both lexical atom identities");
    let selected = cfg_block(
        &reroute[target_words..],
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
    );
    for required in [
        "selected_erl_debugger_reroute_args_replay_ready",
        "reserve_selected_erl_debugger_reroute_args",
        "finish_selected_erl_debugger_reroute_args",
        "terms.atom_word(&target_module)",
        "terms.atom_word(&target_function)",
        "self.process.x_regs[0] = target_module",
        "self.process.x_regs[1] = target_function",
    ] {
        assert!(
            selected.contains(required),
            "selected debugger reroute lost {required}"
        );
    }
    for old_authority in ["args_list_for_undef", "Term::", ".view()", "Vec<Term>"] {
        assert!(
            !selected.contains(old_authority),
            "selected debugger reroute retains old authority: {old_authority}"
        );
    }
    let atom_words = selected
        .find("terms.atom_word(&target_module)")
        .expect("the atom words must be prepared before publication");
    let publish_args = selected
        .find("finish_selected_erl_debugger_reroute_args")
        .expect("the complete argument list must publish once");
    let enter_handler = selected
        .find(".replace(ExecutionModuleOwner::activated(handler_mod))")
        .expect("the handler generation must switch after result publication");
    assert!(atom_words < publish_args);
    assert!(publish_args < enter_handler);

    let reserve = declaration_body(interp, "fn reserve_selected_erl_debugger_reroute_args(");
    assert!(reserve.contains("arguments.extend_from_slice(&self.x_regs[..arity])"));
    assert!(reserve.contains("ResidentBifTarget::ErlDebuggerRerouteArgs"));
    assert!(reserve.contains("destination: Register"));
    assert!(reserve.contains("destination,"));
    assert!(selected.contains("Register::X(2)"));

    let invoke = declaration_body(interp, "pub fn invoke_resident_stateless_bif(");
    assert!(invoke.contains("ResidentBifTarget::ErlDebuggerRerouteArgs"));
    assert!(invoke.contains("PreparedTermBuildPlan::build(root_count"));
    assert!(invoke.contains("list = builder.cons(value, list)"));
    assert!(invoke.contains("arguments.extend(0..root_count)"));
    assert!(invoke.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));

    let finish = declaration_body(interp, "fn finish_selected_erl_debugger_reroute_args(");
    assert!(finish.contains("Some(ResidentStatelessBifTerminal::Return)"));
    assert!(finish.contains("self.write_process_word(holder.destination, holder.result)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let terminal = declaration_body(kernel, "fn install_running_resident_stateless_bif(");
    assert!(terminal.contains("build_running_resident_stateless_term"));
    assert!(terminal.contains("finish_resident_stateless_bif_return_build"));
    assert!(terminal.contains("ResidentBifTarget::ErlDebuggerRerouteArgs"));

    let default = cfg_block(
        reroute,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(default.contains("self.args_list_for_undef(dest_arity)"));
    assert!(default.contains("Term::atom(target_module)"));
    assert!(default.contains("self.process.x_regs[2] = args_list"));
}

#[test]
fn real_beam_and_pinned_otp_pin_every_breakpoint_outcome() {
    let interpret = include_str!("../../dreamvm/tests/int_interpret_probe.rs");
    assert!(interpret.contains("int_i_interprets_module_and_call_evaluates_via_dbg_ieval"));
    assert!(interpret.contains("{module, int_subject} = int:i(int_subject)"));
    assert!(interpret.contains("21 = int_subject:f(10)"));
    assert!(interpret.contains("error_handler:breakpoint/3 -> dbg_ieval"));

    let breakpoints = include_str!("../../dreamvm-interp/tests/erl_debugger_breakpoints.rs");
    assert!(breakpoints.contains("OTP 29.0.5"));
    assert!(breakpoints.contains("{arm_body,ok}"));
    assert!(breakpoints.contains("{disarm_body,ok}"));
    assert!(breakpoints.contains("{error,{unsupported,35}}"));
    assert!(breakpoints.contains("{error,{badkey,37}}"));
    assert!(breakpoints.contains("{error,{badkey,no_such_module_xyzzy}}"));

    let autohit = include_str!("../../dreamvm-interp/tests/erl_debugger_autohit.rs");
    assert!(autohit.contains("OTP 29.0.5"));
    assert!(autohit.contains("debugger_autohit_line_breakpoint_suspends_and_resumes"));
    assert!(autohit.contains("debugger_breakpoint_badkey_on_unloaded_module"));

    for fixture in [
        "erl_debugger_breakpoints_test",
        "cover_compiled",
        "factorial",
        "erl_debugger_autohit_test",
    ] {
        let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
        dreamvm_loader::parse_beam(bytes)
            .unwrap_or_else(|error| panic!("parse pinned debugger fixture {fixture}: {error}"));
    }
}
