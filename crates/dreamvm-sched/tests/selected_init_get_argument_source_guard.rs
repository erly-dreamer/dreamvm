//! Source laws for selected `init:get_argument/1` ownership and settlement.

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
fn selected_producer_reads_one_atom_and_reserves_the_live_holder() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let intercept = declaration_body(interp, "fn try_intercept_init(");
    let selected = intercept
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .nth(1)
        .expect("init intercept must carry a selected arm");
    assert!(selected.contains("func_name != \"get_argument\" || arity != 1"));
    assert!(selected.contains("with_selected_resident_term"));
    assert!(selected.contains("value.as_atom()"));
    assert!(selected.contains("resolve_init_get_argument_answer"));
    assert!(selected.contains("prepare_selected_init_get_argument"));
    assert!(selected.contains("finish_resident_stateless_bif_replay"));
    for old_authority in [
        "Term::",
        "Vec<Term>",
        "OffHeapTerm",
        "InterpError::Exception",
    ] {
        assert!(!selected.contains(old_authority));
    }

    let reserve = declaration_body(interp, "fn prepare_selected_init_get_argument(");
    assert!(reserve.contains("ResidentBifTarget::InitGetArgument"));
    assert!(reserve.contains("Register::X(0)"));
    assert!(reserve.contains("ResidentStatelessBifSite"));
    assert!(reserve.contains("Some(answer)"));
}

#[test]
fn selected_answer_uses_the_existing_rootless_build_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let answer = declaration_body(interp, "impl InitGetArgumentAnswer");
    assert!(answer.contains("PreparedTermBuildPlan::build(0"));
    assert!(answer.contains("builder.atom(erly_symbols::Atom::known(\"error\"))"));
    assert!(answer.contains("builder.atom(erly_symbols::Atom::known(\"ok\"))"));
    assert!(answer.contains("builder.cons(charlist, values)"));
    assert!(answer.contains("builder.cons(values, outer)"));
    assert!(answer.contains("builder.tuple(&[ok, outer])"));

    let invoke = declaration_body(interp, "pub fn invoke_resident_stateless_bif(");
    assert!(invoke.contains("ResidentBifTarget::InitGetArgument"));
    assert!(invoke.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));
    assert!(invoke.contains("arguments: Box::new([])"));
    assert!(invoke.contains("pins: Box::new([])"));

    let kernel = include_str!("../src/process_kernel.rs");
    let terminal = declaration_body(kernel, "fn install_running_resident_stateless_bif(");
    assert!(terminal.contains("with_running_root_inventory"));
    assert!(terminal.contains("build_running_resident_stateless_term"));
    assert!(terminal.contains("finish_resident_stateless_bif_return_build"));
}

#[test]
fn selected_family_adds_no_parallel_scheduler_holder() {
    for source in [
        include_str!("../src/task.rs"),
        include_str!("../src/root_inventory.rs"),
        include_str!("../src/run_loop/mod.rs"),
    ] {
        assert!(!source.contains("InitGetArgument"));
        assert!(!source.contains("init_get_argument"));
    }

    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    for declaration in ["fn dispatch_init<", "fn init_get_argument_answer("] {
        let start = interp
            .find(declaration)
            .unwrap_or_else(|| panic!("missing legacy declaration: {declaration}"));
        let prefix = &interp[start.saturating_sub(160)..start];
        assert!(prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    }
}

#[test]
fn real_fixture_and_oracle_pin_present_and_missing_shapes() {
    let source = include_str!("../../dreamvm-test-fixtures/sources/init_get_argument_probe.erl");
    assert!(source.contains("init:get_argument(Flag)"));
    assert!(source.contains("{init:get_argument(Present), init:get_argument(Missing)}"));

    let oracle = include_str!("selected_init_get_argument_oracle.rs");
    assert!(oracle.contains("scheduler.set_init_args"));
    assert!(oracle.contains("-dream_probe"));
    assert!(oracle.contains("run_pinned_otp"));
    assert!(oracle.contains("{{ok,[[\\\"alpha\\\",\\\"beta\\\"],[\\\"gamma\\\"]]},error}"));

    let bytes = dreamvm_test_fixtures::fixture_bytes("init_get_argument_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse the pinned init argument fixture");
    let rendered = format!("{repr:?}");
    assert!(rendered.contains("get_argument"));
}
