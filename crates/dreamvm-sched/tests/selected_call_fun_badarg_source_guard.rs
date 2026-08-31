//! Source laws for selected CallFun badfun and badarity publication.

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
fn call_fun_selection_reuses_aliases_and_maps_y_from_the_logical_top() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selection = declaration_body(interp, "enum ResidentExceptionRootSelectionKind");
    assert!(selection.contains("CallFun"));
    assert!(selection.contains("argument_count: usize"));
    assert!(selection.contains("fun_register: Option<Register>"));
    for forbidden in ["Term", "ExecutionWord", "ProcessHome"] {
        assert!(!selection.contains(forbidden));
    }

    let inventory = include_str!("../src/root_inventory.rs");
    let mapping = declaration_body(
        inventory,
        "pub(crate) fn resident_exception_term_build_root_map(",
    );
    let prefix = mapping
        .find("ordinals.extend(0..argument_count)")
        .expect("arguments retain X0 through X[arity-1] in order");
    let append = mapping
        .find("ordinals.push(register_ordinal(register)?)")
        .expect("a distinct fun coordinate follows the argument prefix");
    assert!(prefix < append);
    assert!(mapping.contains(
        "matches!(register, dreamvm_ir::Register::X(index)\n                    if usize::from(index) < argument_count)"
    ));
    assert!(mapping.contains("self.y_extent - 1 - logical"));
    assert!(mapping.contains("TermBuildRootMap::from_complete_inventory_ordinals"));
    assert_eq!(
        mapping
            .matches("ordinals.extend(0..argument_count)")
            .count(),
        1,
        "the complete X prefix enters the map once",
    );
}

#[test]
fn call_fun_reason_plan_preserves_alias_nil_and_argument_order() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn request_call_fun_exception_materialization(");
    assert!(request.contains("Some(Register::X(index)) if usize::from(index) < argument_count"));
    assert!(request.contains("Some(_) => Some(argument_count)"));
    assert!(request.contains("None => builder.nil()?"));
    assert!(request.contains("for ordinal in (0..argument_count).rev()"));
    assert!(request.contains("builder.tuple(&[tag, fun])"));
    assert!(request.contains("builder.tuple(&[fun, arguments])"));
    assert!(request.contains("builder.tuple(&[tag, call])"));
    assert!(request.contains("ResidentExceptionInstallMetadata::call_fun_badfun()"));
    assert!(request.contains("ResidentExceptionInstallMetadata::call_fun_badarity()"));
    assert!(request.contains("ResidentExceptionRootSelection::call_fun("));
    for forbidden in ["store_register", "x_regs[", "ProcessHome", "OffHeapTerm"] {
        assert!(!request.contains(forbidden));
    }

    let classify = declaration_body(interp, "fn selected_call_fun_exception(");
    assert!(classify.contains("term.callable_arity()"));
    assert!(classify.contains("ResidentCallFunExceptionKind::BadFun"));
    assert!(classify.contains("ResidentCallFunExceptionKind::BadArity"));
    assert!(
        classify.contains(
            "Register::X(index) if usize::from(index) >= self.process.x_regs.len() => None"
        )
    );
    let lexical = declaration_body(interp, "fn with_lexical_operand<");
    assert!(lexical.contains("index < X_REG_COUNT"));
    assert!(lexical.contains("process.nil_word"));
}

#[test]
fn all_call_fun_opcodes_preflight_before_tail_deallocation() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    for declaration in [
        "fn op_call_fun(",
        "fn op_call_fun_last(",
        "fn op_call_fun2(",
        "fn op_call_fun2_last(",
    ] {
        let opcode = declaration_body(interp, declaration);
        let preflight = opcode
            .find("selected_call_fun_exception(")
            .unwrap_or_else(|| panic!("{declaration} lacks selected lexical preflight"));
        let dispatch = opcode
            .find("dispatch_call_fun_term(")
            .unwrap_or_else(|| panic!("{declaration} no longer preserves normal dispatch"));
        assert!(preflight < dispatch);
        assert_eq!(opcode.matches("selected_call_fun_exception(").count(), 1);
        assert!(!opcode[..preflight].contains("self.process.y_top"));
        assert!(!opcode[..preflight].contains("shrink_stack_words"));
    }

    let dispatch = declaration_body(interp, "fn dispatch_call_fun_term(");
    let badfun_default = dispatch
        .find("dreamvm_error::Exception::badfun_no_interner(fun_term)")
        .expect("default badfun arm remains verbatim");
    let badarity_default = dispatch
        .find("dreamvm_error::Exception::badarity_no_interner(fun_term, args_list)")
        .expect("default badarity arm remains verbatim");
    assert!(
        dispatch[..badfun_default]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    assert!(
        dispatch[..badarity_default]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
}

#[test]
fn call_fun_metadata_keeps_the_live_frame_without_a_synthetic_frame() {
    let error = include_str!("../../dreamvm-error/src/exception.rs");
    let badfun = declaration_body(error, "pub fn call_fun_badfun(");
    let badarity = declaration_body(error, "pub fn call_fun_badarity(");
    let common = declaration_body(error, "fn call_fun_error(");
    assert!(badfun.contains("Self::call_fun_error(10)"));
    assert!(badarity.contains("Self::call_fun_error(11)"));
    assert!(common.contains("class: Class::Error"));
    assert!(common.contains("ExceptionFlags::generic_error().with_reason_code(reason_code)"));
    assert!(common.contains("omit_raise_site_frame: false"));
    assert!(
        common.contains("OwnedExceptionTermLayout::new(false, false, false, false, false, false)")
    );
    for forbidden in ["synthetic", "prebuilt", "omit_raise_site_frame: true"] {
        assert!(!common.contains(forbidden));
    }
}

#[test]
fn call_fun_failures_reuse_the_existing_atomic_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn request_resident_exception_materialization(");
    assert!(request.contains("PendingResidentExceptionMaterialization"));
    assert!(request.contains("generation"));
    assert!(request.contains("resume_ip: self.ip"));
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
    let map = terminal
        .find("resident_exception_term_build_root_map(root_selection)")
        .expect("the terminal derives the complete root map");
    let install = terminal
        .find("heap_scope.prepare_term_build(")
        .expect("the terminal prepares one destination build");
    let finish = terminal
        .find("finish_resident_exception_materialization(request, exception)")
        .expect("the terminal publishes once");
    assert!(map < install && install < finish);
    assert!(terminal.contains("abort_resident_exception_materialization(request)"));
}
