//! Source laws for selected `Apply` and `ApplyLast` badarg publication.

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
fn apply_badarg_reorders_the_complete_live_x_prefix_without_register_writes() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn request_apply_badarg_materialization(");

    assert!(request.contains(".checked_add(2)"));
    assert!(request.contains("ResidentExceptionRootSelection::x_prefix(root_count)"));
    let module = request
        .find(".get(arity)")
        .expect("the module argument remains X[arity]");
    let function = request
        .find(".get(arity + 1)")
        .expect("the function argument remains X[arity + 1]");
    let arguments = request
        .find("for ordinal in (0..arity).rev()")
        .expect("the inner argument list retains X[0..arity]");
    let outer = request
        .find("apply_arguments = builder.cons(module_argument, apply_arguments)")
        .expect("the outer apply/3 list starts with the dynamic module");
    assert!(module < function && function < arguments && arguments < outer);
    for forbidden in [
        "write_process_word",
        "prepared_operand_destination_slot",
        "store_register",
        "x_regs[",
    ] {
        assert!(
            !request.contains(forbidden),
            "the retryable build request must not mutate registers through {forbidden}",
        );
    }
    for required in [
        "Atom::known(\"badarg\")",
        "Atom::known(\"erlang\")",
        "Atom::known(\"apply\")",
        "Atom::known(\"erl_erts_errors\")",
        "ResidentExceptionInstallMetadata::bif_badarg_with_synthetic_frame()",
    ] {
        assert!(request.contains(required), "missing frame role: {required}");
    }
}

#[test]
fn both_apply_opcodes_use_the_resident_request_and_preserve_default_badarg() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    for declaration in ["fn op_apply(", "fn op_apply_last("] {
        let opcode = declaration_body(interp, declaration);
        let selected = opcode
            .find("request_apply_badarg_materialization(arity_usize)")
            .unwrap_or_else(|| panic!("{declaration} must request resident badarg"));
        let default = opcode
            .find("dreamvm_error::Exception::badarg_no_interner()")
            .unwrap_or_else(|| panic!("{declaration} must retain default badarg"));
        assert!(selected < default);
        assert_eq!(
            opcode
                .matches("request_apply_badarg_materialization(arity_usize)")
                .count(),
            1,
        );
        assert_eq!(
            opcode
                .matches("dreamvm_error::Exception::badarg_no_interner()")
                .count(),
            1,
        );
    }
}

#[test]
fn apply_badarg_reaches_the_existing_destination_owned_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn request_resident_exception_materialization(");
    assert!(request.contains("InterpError::ResidentExceptionMaterializationRequested"));

    let run_loop = include_str!("../src/run_loop/mod.rs");
    let consumer = declaration_body(run_loop, "fn run_one_slot(");
    assert!(consumer.contains("ResidentExceptionMaterializationRequested { request }"));
    assert!(consumer.contains("install_running_resident_exception_materialization"));

    let kernel = include_str!("../src/process_kernel.rs");
    let terminal = declaration_body(
        kernel,
        "pub(crate) fn install_running_resident_exception_materialization(",
    );
    let root_map = terminal
        .find("resident_exception_term_build_root_map(&root_selection)")
        .expect("the terminal derives roots from the complete inventory");
    let build = terminal
        .find("heap_scope.prepare_term_build(")
        .expect("the terminal prepares one destination-owned build");
    let finish = terminal
        .find("finish_resident_exception_materialization(request, exception)")
        .expect("the terminal publishes the complete exception once");
    assert!(root_map < build && build < finish);
}
