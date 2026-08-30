//! Source laws for selected `erlang:++/2` `call_ext` settlement.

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

fn cfg_prefix<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    &source[start.saturating_sub(256)..start]
}

#[test]
fn selected_hot_call_ext_uses_the_canonical_mfa_dispatch_once() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = declaration_body(interp, "fn op_call_ext_local<const JIT: bool>(");
    assert!(
        cfg_prefix(interp, "fn op_call_ext_local<const JIT: bool>(")
            .contains("#[cfg(feature = \"term-heap-kernel-migration\")]")
    );
    assert!(selected.contains("with_canonical_dispatch(ip, fcalls"));
    assert!(selected.contains("s.op_call_ext::<JIT>(arity, dest, module)"));
    for old_authority in [
        "dispatch_append_op_direct",
        "AppendOpDirectResult",
        "self.process.x_regs",
        "InterpError::Exception",
        "Term::",
    ] {
        assert!(!selected.contains(old_authority));
    }

    let canonical = declaration_body(interp, "fn op_call_ext<const JIT: bool>(");
    assert!(canonical.contains("self.dispatch_resolved_mfa("));
    assert!(!canonical.contains("op_call_ext_local"));
    assert!(canonical.contains("self.op_call_ext_user_module_fallback::<JIT>(dest, module)"));
}

#[test]
fn selected_append_reaches_the_live_resident_stateless_bif_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected_marker = "#[cfg(feature = \"term-heap-kernel-migration\")]\n    #[allow(clippy::too_many_arguments)]\n    fn dispatch_static_bif_call(";
    let selected = declaration_body(interp, selected_marker);
    assert!(selected.contains("ResidentStatelessBifSite::CallExt"));
    assert!(selected.contains("prepare_resident_stateless_bif_x_prefix("));
    assert!(selected.contains("self.finish_resident_stateless_bif_replay()"));
    assert!(!selected.contains("dispatch_static_append_call"));
    assert!(!selected.contains("dispatch_append_op_direct"));

    let preemption = declaration_body(interp, "fn static_bif_preempts_intercepts(");
    assert!(preemption.contains("(\"erlang\", \"++\", 2)"));

    let legacy = "fn dispatch_static_append_call(";
    assert!(
        cfg_prefix(interp, legacy)
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    assert!(declaration_body(interp, legacy).contains("dispatch_append_op_direct"));
}

#[test]
fn real_fixture_pins_call_ext_and_every_append_shape() {
    let source = include_str!("../../dreamvm-test-fixtures/sources/call_ext_append_probe.erl");
    assert!(source.contains("Left ++ Right"));
    assert!(source.contains("append([], tail)"));
    assert!(source.contains("append([1, 2], tail)"));
    assert!(source.contains("append_error([1 | tail], [2])"));
    assert!(source.contains("normalize_frame(hd(Stack))"));

    let bytes = dreamvm_test_fixtures::fixture_bytes("call_ext_append_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned append fixture");
    let module = dreamvm_ir::lower(&repr, &dreamvm_bif_erlang::BifTable::new())
        .expect("lower pinned append fixture");
    let append_calls = module
        .instructions
        .iter()
        .filter(|instruction| {
            let dreamvm_ir::Instruction::CallExt { arity, dest } = instruction else {
                return false;
            };
            *arity == 2
                && dest.arity == 2
                && module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "++")
        })
        .count();
    assert_eq!(append_calls, 1, "append/2 must retain one real call_ext");

    let oracle = include_str!("selected_call_ext_append_oracle.rs");
    assert!(oracle.contains("run_pinned_otp"));
    assert!(oracle.contains("[1,2|tail]"));
    assert!(oracle.contains("{erlang,'++',[[1|tail],[2]]}"));
}
