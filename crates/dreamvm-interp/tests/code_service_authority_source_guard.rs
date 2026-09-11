//! Structural guard for scheduler-owned code mutation authority.

use std::fs;
use std::path::Path;

#[path = "support/rust_source.rs"]
mod rust_source;

fn declaration_body<'a>(source: &'a str, declaration: &str) -> &'a str {
    let start = source.find(declaration).expect("guarded declaration");
    let open = start + source[start..].find('{').expect("declaration opens");
    let mut depth = 0_usize;
    for (offset, byte) in source[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("guarded declaration closes")
}

#[test]
fn interpreter_has_no_synchronous_module_mutation_path() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let production = source
        .split_once("mod tests {")
        .expect("interpreter unit tests remain in one trailing module")
        .0;
    let runtime = fs::read_to_string(manifest.join("src/dispatch/runtime_code_loading.rs"))
        .expect("runtime code-loading source");

    for forbidden in [
        "fn inline_load_module(",
        ".ensure_loaded(",
        ".load_module(",
        ".lookup_current(",
        ".delete_current(",
        ".stick_module(",
        ".unstick_module(",
        ".add_patha(",
        ".add_pathz(",
        ".add_paths(",
        ".replace_path(",
        ".del_path(",
        ".set_path(",
        "entry.curr",
        "load_preloaded_module_transient",
        "prepare_resolved_module(",
    ] {
        assert!(
            !production.contains(forbidden) && !runtime.contains(forbidden),
            "interpreter production code must not recover code mutation authority: {forbidden}"
        );
    }

    assert!(
        !source.contains(".load_module("),
        "interpreter unit tests must activate modules through TestCodeActivation"
    );
    assert!(production.contains(".current_module("));
    assert!(production.contains(".acquire_current_for_dispatch("));
    assert_eq!(
        production.matches(".admit_current_module(").count(),
        1,
        "only external-fun dispatch may acquire a callable generation"
    );
    let callable = declaration_body(production, "fn acquire_external_fun_generation(");
    assert!(callable.contains(".admit_current_module(module.atom())"));
    assert!(runtime.contains(".current_module("));
    assert!(runtime.contains(".acquire_current_for_dispatch("));
    assert!(runtime.contains("RuntimeBifResult::ModuleNotLoaded"));
}

#[test]
fn valid_code_mutations_submit_and_dynamic_misses_escape() {
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains("service.submit_load_binary("));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    for operation in [
        "CodeServiceOperation::EnsureLoaded(",
        "CodeServiceOperation::EnsureModulesLoaded(",
        "CodeServiceOperation::LoadFile(",
        "CodeServiceOperation::LoadAbs {",
        "CodeServiceOperation::LoadBinary {",
        "CodeServiceOperation::AtomicLoad(",
        "CodeServiceOperation::StickDir {",
        "CodeServiceOperation::StickModule {",
        "CodeServiceOperation::AddPath {",
        "CodeServiceOperation::AddPaths {",
        "CodeServiceOperation::ReplacePath {",
        "CodeServiceOperation::DelPath(",
        "CodeServiceOperation::SetPath(",
        "CodeServiceOperation::Delete {",
    ] {
        assert!(
            normalized.contains(operation),
            "missing normalized {operation}"
        );
    }
    assert!(funnel.contains("raw: true"));

    assert!(source.contains("Err(InterpError::ModuleNotLoaded {"));
    assert!(source.contains("self.save_dispatch_module();"));
}

#[test]
fn selected_code_ensure_loaded_uses_lexical_admission_and_the_code_service_terminal() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_ensure_loaded_operation =")
        .expect("selected ensure_loaded admission remains present")
        .1
        .split_once("let selected_ensure_loaded =")
        .expect("selected ensure_loaded admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"ensure_loaded\"",
        "arity == 1",
        "with_selected_resident_term(",
        "self.process.x_regs[0]",
        "value.as_atom()",
        ".ok()?",
        "CodeServiceOperation::EnsureLoaded(module)",
    ] {
        assert!(
            admission.contains(required),
            "selected code:ensure_loaded/1 lost admission law: {required}"
        );
    }
    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"ensure_loaded\"",
        )
        .expect("default invalid ensure_loaded escape remains cfg-bounded")
        .1
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"which\"",
        )
        .expect("default invalid ensure_loaded escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("ReprView::Atom(_)"));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(
        funnel.contains(
            "if selected_ensure_loaded {\n            // Keep an unavailable selected load"
        )
    );

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"ensure_loaded\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::EnsureLoaded(module) =>")
        .expect("ensure_loaded preparation remains present")
        .1
        .split_once("CodeServiceOperation::LoadFile(module) =>")
        .expect("ensure_loaded preparation remains bounded")
        .0;
    for required in [
        ".is_loaded(&module)",
        "module_success(module)",
        "resolved_candidate(module.clone()",
        "code_error(reason)",
        "PreparedCodeOperation::Single",
        "PreparedCodeOperation::Reply",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost frozen code:ensure_loaded/1 transaction law: {required}"
        );
    }

    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_code_ensure_modules_loaded_uses_one_frozen_atom_list_transaction() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let decoder = source
        .split_once("fn decode_selected_atom_list(")
        .expect("selected atom-list decoder remains present")
        .1
        .split_once("fn selected_resident_pid(")
        .expect("selected atom-list decoder remains bounded")
        .0;
    for required in [
        "with_selected_resident_term(context, word",
        "visit_list(usize::MAX",
        "RegionSetListItem::Element(module)",
        "RegionSetListItem::ImproperTail(_)",
        "module.as_atom()",
        "RegionSetListVisit::Proper { elements }",
        "try_reserve_exact(elements)",
        "modules.push(module)",
    ] {
        assert!(
            decoder.contains(required),
            "selected atom-list decoder lost law: {required}"
        );
    }
    assert!(!decoder.contains(".view()"));

    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_ensure_modules_loaded_operation =")
        .expect("selected ensure_modules_loaded admission remains present")
        .1
        .split_once("let selected_ensure_modules_loaded =")
        .expect("selected ensure_modules_loaded admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"ensure_modules_loaded\"",
        "arity == 1",
        "decode_selected_atom_list(terms, self.process.x_regs[0])",
        "CodeServiceOperation::EnsureModulesLoaded(modules)",
    ] {
        assert!(
            admission.contains(required),
            "selected code:ensure_modules_loaded/1 lost admission law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !admission.contains(forbidden),
            "selected code:ensure_modules_loaded/1 recovered raw authority: {forbidden}"
        );
    }
    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"ensure_modules_loaded\"",
        )
        .expect("default invalid ensure_modules_loaded escape remains cfg-bounded")
        .1
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"load_file\"",
        )
        .expect("default invalid ensure_modules_loaded escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("term_to_module_list"));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains(
        "if selected_ensure_modules_loaded {\n            // Keep an unavailable selected load"
    ));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"ensure_modules_loaded\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::EnsureModulesLoaded(modules) =>")
        .expect("ensure-many preparation remains present")
        .1
        .split_once("CodeServiceOperation::AtomicLoad(inputs) =>")
        .expect("ensure-many preparation remains bounded")
        .0;
    for required in [
        "modules.sort_by",
        "modules.dedup()",
        ".is_loaded(&module)",
        "resolved_candidate(module.clone()",
        "PreparedCodeOperation::EnsureMany",
        "candidates",
        "errors",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost ensure-many preparation law: {required}"
        );
    }
    let install = declaration_body(&scheduler, "fn install_ensure_many(");
    for required in [
        "candidate.info.on_load.is_some()",
        "activate_code_candidate_batch(&normal)",
        "server.module_activation_retry(&candidate.module)",
        "PendingActivation::EnsureMany",
        "continue_ensure_hooks(on_load, errors, reductions)",
    ] {
        assert!(
            install.contains(required),
            "scheduler lost ensure-many install law: {required}"
        );
    }
    let hooks = declaration_body(&scheduler, "fn continue_ensure_hooks(");
    assert!(hooks.contains("error_list(errors)"));
    assert!(hooks.contains("finish_code_operation"));
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_code_module_status_preserves_scalar_and_ordered_list_shapes() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_module_status_operation =")
        .expect("selected module_status admission remains present")
        .1
        .split_once("let selected_module_status =")
        .expect("selected module_status admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"module_status\"",
        "arity == 1",
        "with_selected_resident_term(",
        "self.process.x_regs[0]",
        "value.as_atom()",
        "ModuleStatusRequest::One(module)",
        "decode_selected_atom_list(terms, self.process.x_regs[0])",
        "ModuleStatusRequest::Many(",
        "CodeServiceOperation::ModuleStatus(request)",
    ] {
        assert!(
            admission.contains(required),
            "selected code:module_status/1 lost admission law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !admission.contains(forbidden),
            "selected code:module_status/1 recovered raw authority: {forbidden}"
        );
    }
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains(
        "if selected_module_status {\n            // Keep an unavailable selected query"
    ));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"module_status\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::ModuleStatus(request) =>")
        .expect("module-status query remains present")
        .1
        .split_once("CodeServiceOperation::ModifiedModules =>")
        .expect("module-status query remains bounded")
        .0;
    for required in [
        "status_records(&server)",
        "ModuleStatusRequest::One(module)",
        "ModuleStatusRequest::Many(modules)",
        ".into_iter()",
        "module_statuses_value(",
        "code_reply(",
        "Ok(result)",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost module-status query law: {required}"
        );
    }
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));

    let snapshot = declaration_body(&scheduler, "fn status_records(");
    for required in [
        ".iter()",
        "entry.current_module().is_some()",
        "server.preloaded_names()",
        ".entry(module.clone())",
        ".or_insert_with(|| StatusRecord",
        "LoadedFilename::Atom(\"preloaded\".to_owned())",
        "md5: None",
    ] {
        assert!(
            snapshot.contains(required),
            "scheduler lost module-status snapshot law: {required}"
        );
    }
    assert!(
        snapshot.find(".iter()").expect("real-record snapshot")
            < snapshot
                .find("server.preloaded_names()")
                .expect("preloaded overlay"),
        "real current records must take precedence over preloaded status entries"
    );
}

#[test]
fn selected_code_load_file_uses_lexical_admission_and_the_code_service_terminal() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_load_file_operation =")
        .expect("selected load_file admission remains present")
        .1
        .split_once("let selected_load_file =")
        .expect("selected load_file admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"load_file\"",
        "arity == 1",
        "with_selected_resident_term(",
        "self.process.x_regs[0]",
        "value.as_atom()",
        ".ok()?",
        "CodeServiceOperation::LoadFile(module)",
    ] {
        assert!(
            admission.contains(required),
            "selected code:load_file/1 lost admission law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !admission.contains(forbidden),
            "selected code:load_file/1 recovered raw-term authority: {forbidden}"
        );
    }
    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"load_file\"",
        )
        .expect("default invalid load_file escape remains cfg-bounded")
        .1
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"which\"",
        )
        .expect("default invalid load_file escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("ReprView::Atom(_)"));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(
        funnel
            .contains("if selected_load_file {\n            // Keep an unavailable selected load")
    );

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"load_file\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::LoadFile(module) =>")
        .expect("load_file preparation remains present")
        .1
        .split_once("CodeServiceOperation::LoadAbs")
        .expect("load_file preparation remains bounded")
        .0;
    for required in [
        "resolved_candidate(module, &path, &atom_table, &bif_table)",
        "kind: SingleLoadKind::Load",
        "code_error(reason)",
        "PreparedCodeOperation::Single",
        "PreparedCodeOperation::Reply",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost frozen code:load_file/1 transaction law: {required}"
        );
    }
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_code_stick_module_uses_lexical_admission_and_the_code_service_terminal() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_stick_module_operation =")
        .expect("selected stick-module admission remains present")
        .1
        .split_once("let selected_stick_module =")
        .expect("selected stick-module admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "matches!(func_name, \"stick_mod\" | \"unstick_mod\")",
        "arity == 1",
        "with_selected_resident_term(",
        "self.process.x_regs[0]",
        "value.as_atom()",
        ".ok()?",
        "CodeServiceOperation::StickModule",
        "stick: func_name == \"stick_mod\"",
    ] {
        assert!(
            admission.contains(required),
            "selected code sticky-module admission lost law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !admission.contains(forbidden),
            "selected code sticky-module admission recovered raw authority: {forbidden}"
        );
    }
    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && matches!(func_name, \"stick_mod\" | \"unstick_mod\")",
        )
        .expect("default invalid sticky-module escape remains cfg-bounded")
        .1
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"which\"",
        )
        .expect("default invalid sticky-module escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("ReprView::Atom(_)"));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains(
        "if selected_stick_module {\n            // Keep an unavailable selected mutation"
    ));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"stick_mod\", 1) | (\"unstick_mod\", 1)"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::StickModule { module, stick } =>")
        .expect("stick-module preparation remains present")
        .1
        .split_once("CodeServiceOperation::AddPath")
        .expect("stick-module preparation remains bounded")
        .0;
    for required in [
        "PreparedCodeOperation::StickModule",
        "module",
        "stick",
        "reductions: 1",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost frozen stick-module preparation law: {required}"
        );
    }
    let apply = declaration_body(&scheduler, "fn apply_stick_module(");
    for required in [
        "server.module_activation_retry(&module)",
        "PendingActivation::StickModule",
        "server.stick_module(module)",
        "server.unstick_module(&module)",
        "finish_code_operation(code_reply(Ok(atom(\"true\")), reductions))",
    ] {
        assert!(
            apply.contains(required),
            "scheduler lost sticky-module apply law: {required}"
        );
    }
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_code_delete_uses_lexical_admission_and_the_code_service_terminal() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_delete_operation =")
        .expect("selected code:delete admission remains present")
        .1
        .split_once("let selected_delete =")
        .expect("selected code:delete admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"delete\"",
        "arity == 1",
        "with_selected_resident_term(",
        "self.process.x_regs[0]",
        "value.as_atom()",
        ".ok()?",
        "CodeServiceOperation::Delete { module, raw: false }",
    ] {
        assert!(
            admission.contains(required),
            "selected code:delete/1 admission lost law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !admission.contains(forbidden),
            "selected code:delete/1 recovered raw authority: {forbidden}"
        );
    }
    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"delete\"",
        )
        .expect("default invalid code:delete escape remains cfg-bounded")
        .1
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"which\"",
        )
        .expect("default invalid code:delete escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("ReprView::Atom(_)"));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(
        funnel
            .contains("if selected_delete {\n            // Keep an unavailable selected mutation")
    );

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"delete\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::Delete { module, raw } =>")
        .expect("delete preparation remains present")
        .1
        .split_once("CodeServiceOperation::Which")
        .expect("delete preparation remains bounded")
        .0;
    for required in [
        "PreparedCodeOperation::Delete",
        "module",
        "raw",
        "reductions: 1",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost frozen code:delete/1 preparation law: {required}"
        );
    }
    let apply = declaration_body(&scheduler, "fn apply_delete(");
    for required in [
        "server.module_activation_retry(&module)",
        "PendingActivation::Delete",
        "server.delete_current(&module)",
        "DeleteResult::Deleted",
        "self.env.modules.remove(&module_index)",
        "DeleteResult::NotLoaded | DeleteResult::OldOccupied | DeleteResult::NifLoadInFlight",
        "Ok(atom(\"false\"))",
        "finish_code_operation(code_reply(result, reductions))",
    ] {
        assert!(
            apply.contains(required),
            "scheduler lost code:delete/1 apply law: {required}"
        );
    }
    let module_registry = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/module_registry.rs"),
    )
    .expect("scheduler module-registry source");
    let remove = rust_source::item(&module_registry, "pub(crate) fn remove(");
    let remove_code = rust_source::code(remove);
    rust_source::ordered(
        &remove_code,
        &[
            "if !current.dispatch.contains_key(module)",
            "return false;",
            "let mut next = (*current).clone();",
            "next.etf_active.extend(next.etf_staged.drain());",
            "dispatch.remove(module);",
            "next.exports.retain",
            "next.all_functions",
            "self.owner.publish_code(next);",
        ],
    );
    assert_eq!(
        remove_code
            .matches("next.etf_active.extend(next.etf_staged.drain());")
            .count(),
        1,
        "one successful delete owns exactly one ETF staging promotion",
    );
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_code_which_uses_lexical_admission_and_the_code_service_terminal() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_which_operation =")
        .expect("selected which admission remains present")
        .1
        .split_once("let selected_which =")
        .expect("selected which admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"which\"",
        "arity == 1",
        "with_selected_resident_term(",
        "self.process.x_regs[0]",
        "value.as_atom()",
        ".ok()?",
        "CodeServiceOperation::Which(module)",
    ] {
        assert!(
            admission.contains(required),
            "selected code:which/1 lost lexical admission law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !admission.contains(forbidden),
            "selected code:which/1 recovered raw-term authority: {forbidden}"
        );
    }
    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"",
        )
        .expect("default invalid which escape remains cfg-bounded")
        .1
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n        let selected_which_operation")
        .expect("default invalid which escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("func_name == \"which\""));
    assert!(default_invalid_escape.contains("ReprView::Atom(_)"));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains(
        "if selected_which {\n            // A selected process without a live code-service admission"
    ));
    assert!(funnel.contains("return None;"));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"which\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::Which(module) =>")
        .expect("which query preparation remains present")
        .1
        .split_once("CodeServiceOperation::WhereIsFile(filename) =>")
        .expect("which query preparation remains bounded")
        .0;
    for required in [
        "server.is_loaded(&module)",
        ".source_path(&module)",
        "LoadedFilename::Atom(\"preloaded\".to_owned())",
        ".which(&module)",
        "atom(\"non_existing\")",
        "PreparedCodeOperation::Reply(code_reply(Ok(result), 1))",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost frozen code:which/1 result law: {required}"
        );
    }
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_code_where_is_file_uses_a_frozen_charlist_query() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let decoder = declaration_body(&source, "fn decode_selected_charlist(");
    for required in [
        "with_selected_resident_term(",
        ".visit_list(usize::MAX",
        "RegionSetListItem::Element(character)",
        ".as_small()",
        "char::from_u32",
        "RegionSetListItem::ImproperTail(_)",
        "RegionSetListVisit::Proper { .. }",
    ] {
        assert!(
            decoder.contains(required),
            "selected charlist decoder lost lexical law: {required}"
        );
    }
    for forbidden in [".as_atom()", ".as_binary_bytes()", "Term::", ".view()"] {
        assert!(
            !decoder.contains(forbidden),
            "selected charlist decoder accepted a non-list or raw term: {forbidden}"
        );
    }

    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let admission = funnel
        .split_once("let selected_where_is_file_operation =")
        .expect("selected where_is_file admission remains present")
        .1
        .split_once("let selected_where_is_file =")
        .expect("selected where_is_file admission remains bounded")
        .0;
    for required in [
        "module_name == \"code\"",
        "func_name == \"where_is_file\"",
        "arity == 1",
        "decode_selected_charlist(terms, self.process.x_regs[0])",
        ".ok()?",
        "CodeServiceOperation::WhereIsFile(filename)",
    ] {
        assert!(
            admission.contains(required),
            "selected code:where_is_file/1 lost admission law: {required}"
        );
    }

    let default_invalid_escape = funnel
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if module_name == \"code\"\n            && func_name == \"where_is_file\"",
        )
        .expect("default invalid where_is_file escape remains cfg-bounded")
        .1
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n        let selected_which_operation")
        .expect("default invalid where_is_file escape remains bounded")
        .0;
    assert!(default_invalid_escape.contains("term_to_charlist_string("));
    assert!(default_invalid_escape.contains("return None;"));
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains(
        "if selected_where_is_file {\n            // Keep an unavailable selected query"
    ));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    assert!(normalized.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            (\"where_is_file\", 1) =>"
    ));

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let prepare = scheduler
        .split_once("CodeServiceOperation::WhereIsFile(filename) =>")
        .expect("where_is_file query preparation remains present")
        .1
        .split_once("CodeServiceOperation::ReleaseInstallCheck")
        .expect("where_is_file query preparation remains bounded")
        .0;
    for required in [
        ".where_is_file(&filename)",
        "charlist(&path.to_string_lossy())",
        "atom(\"non_existing\")",
        "PreparedCodeOperation::Reply(code_reply(Ok(result), 1))",
    ] {
        assert!(
            prepare.contains(required),
            "scheduler lost frozen code:where_is_file/1 result law: {required}"
        );
    }
    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("builder.select_result(value)"));
}

#[test]
fn selected_raw_delete_uses_lexical_admission_and_the_code_service_terminal() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    let raw_delete = funnel
        .split_once("func_name == \"delete_module\" && arity == 1")
        .expect("raw delete admission remains in the code-service funnel")
        .1;
    let raw_delete = raw_delete
        .split_once("} else {")
        .expect("raw delete admission remains bounded")
        .0;
    let selected = raw_delete
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("raw delete has a selected admission")
        .1;

    for required in [
        "with_selected_resident_term(",
        "value.as_atom()",
        "request_bif_badarg_materialization(\"erlang\", \"delete_module\", 1)",
        "CodeServiceOperation::Delete { module, raw: true }",
    ] {
        assert!(
            selected.contains(required),
            "selected raw delete lost lexical/code-service law: {required}"
        );
    }
    for forbidden in [".view()", "Term::", "Exception::", "NativeOutcome"] {
        assert!(
            !selected.contains(forbidden),
            "selected raw delete recovered legacy authority: {forbidden}"
        );
    }

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    let delete = declaration_body(&scheduler, "fn apply_delete(");
    assert!(delete.contains("DeleteResult::Deleted"));
    assert!(delete.contains("DeleteResult::NotLoaded if raw"));
    assert!(delete.contains("DeleteResult::OldOccupied | DeleteResult::NifLoadInFlight if raw"));
    assert!(delete.contains("self.finish_code_operation(code_reply(result, reductions));"));

    let completion = declaration_body(&scheduler, "fn selected_code_completion(");
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("dreamvm_error::resume::raise_build"));
}

#[test]
fn scheduler_code_service_owns_each_normalized_mutation() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");

    for operation in [
        "PreparedCodeOperation::StickModule",
        "PreparedCodeOperation::AddPaths",
        "PreparedCodeOperation::DelPath",
        "PreparedCodeOperation::SetPath",
        "PreparedCodeOperation::Delete",
    ] {
        assert!(
            scheduler.contains(operation),
            "scheduler is missing serialized apply ownership for {operation}"
        );
    }
    assert!(scheduler.contains("PendingActivation::StickModule"));
}

#[test]
fn selected_load_binary_completion_retains_one_destination_recipe() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/code_service.rs"))
        .expect("interpreter code-service source");

    assert!(source.contains("type LoadBinaryPurgeCompletion = TrapCompletion;"));
    assert!(source.contains("pub fn complete(&self, outcome: TrapCompletion, reductions: u32)"));

    let selected = source
        .split_once(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn load_binary_trap_completion",
        )
        .expect("selected completion adapter")
        .1;
    let selected = declaration_body(selected, "(outcome: LoadBinaryPurgeCompletion)");
    assert!(selected.contains("outcome"));
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains("Term::"));
    assert!(!selected.contains("into_term"));
    assert!(!selected.contains("into_exception"));

    let marker = source
        .split_once(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn load_binary_purge_required_completion",
        )
        .expect("selected retry-marker adapter")
        .1;
    let marker = declaration_body(marker, "()");
    assert!(marker.contains("dreamvm_error::resume::return_build"));
    assert!(marker.contains("builder.atom(marker)?"));
    assert!(marker.contains("builder.select_result(marker)"));
    assert!(!marker.contains("Term::atom"));

    assert_eq!(
        source
            .matches("load_binary_trap_completion(outcome)")
            .count(),
        2,
        "both retained completion futures use the typed adapter"
    );

    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");
    assert!(scheduler.contains(
        "pub(super) type CodeServiceOutcome = Result<CodeServiceValue, CodeServiceFailure>;"
    ));
    assert!(scheduler.contains("pub(super) fn code_value_is_true("));
    let selected_reply = scheduler
        .split_once(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\npub(crate) struct CodeServiceReply",
        )
        .expect("selected reply remains cfg-distinct")
        .1;
    let selected_reply = declaration_body(selected_reply, "{");
    assert!(selected_reply.contains("completion: TrapCompletion"));
    assert!(!selected_reply.contains("Term"));
    assert!(!selected_reply.contains("OffHeap"));

    let completion = declaration_body(
        scheduler
            .split_once("fn selected_code_completion(")
            .expect("scheduler selected completion adapter")
            .1,
        "outcome: CodeServiceOutcome",
    );
    assert!(completion.contains("dreamvm_error::resume::return_build"));
    assert!(completion.contains("dreamvm_error::resume::raise_build"));
    assert!(!completion.contains("OffHeapTerm"));
    assert!(!completion.contains("Term::"));

    for purpose in [
        "Atom(Atom)",
        "Charlist(Vec<u32>)",
        "Tuple2Atoms {",
        "AllAvailable(Vec<CodeAvailableEntry>)",
        "ModuleStatuses(Vec<(Atom, Atom)>)",
        "AtomList(Vec<Atom>)",
        "ReleaseInstallCheck {",
        "ErrorList(Vec<(Atom, Atom)>)",
        "ModuleException {",
        "NativeImports(Vec<NativeImportMfa>)",
    ] {
        assert!(
            scheduler.contains(purpose),
            "selected code-service DTO is missing {purpose}"
        );
    }
    for builder_arm in [
        "Self::Atom(atom) =>",
        "Self::Charlist(codepoints) =>",
        "Self::Tuple2Atoms { first, second } =>",
        "Self::AllAvailable(entries) =>",
        "Self::ModuleStatuses(statuses) =>",
        "Self::AtomList(atoms) =>",
        "Self::ReleaseInstallCheck { decision, vsn } =>",
        "Self::ErrorList(errors) =>",
        "Self::ModuleException { tag, modules } =>",
        "Self::NativeImports(imports) =>",
    ] {
        assert!(
            scheduler.contains(builder_arm),
            "selected code-service DTO lacks a destination builder: {builder_arm}"
        );
    }
    for forbidden in [
        "Vec<CodeServiceValue>",
        "Box<CodeServiceValue>",
        "Result<OwnedTerm, OwnedException>",
        "CodeServiceValue::Unsupported",
    ] {
        assert!(
            !scheduler.contains(forbidden),
            "selected code-service completion recovered a generic or legacy carrier: {forbidden}"
        );
    }
    assert!(scheduler.contains("control.complete(reply.completion, reply.reductions);"));
    assert!(scheduler.contains("reply.completion"));
    assert!(scheduler.contains("charge_extra_reductions(reply.reductions)"));
    assert!(scheduler.contains("code_service_exception(\"cancelled\")"));
    assert!(scheduler.contains("code_service_exception(\"code query worker panicked\")"));
    assert!(scheduler.contains("CodeServiceValue::NativeImports("));
    assert!(scheduler.contains("CodeServiceValue::AllAvailable("));
    assert!(source.contains("assert!(replaced.is_none(), \"load-binary completion is one-shot\")"));
    assert!(source.contains(".completion\n                    .lock()"));
    assert!(source.contains(".take()"));

    let module_load = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/run_loop/module_load.rs"),
    )
    .expect("scheduler module-load source");
    let publication = module_load
        .split_once("match self.publish_pending_on_load(module.clone())")
        .expect("autoload publication consumer")
        .1
        .split_once("dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed")
        .expect("autoload publication consumer remains bounded")
        .0;
    assert!(publication.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                            {\n                                crate::code_service::code_value_is_true(&result)"
    ));
    assert!(publication.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n                            {\n                                matches!("
    ));
}
