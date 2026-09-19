//! Source laws for selected undefined-call reroutes through error handlers.

fn char_literal_end(source: &str, quote: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let content = quote + 1;
    let closing = if bytes.get(content) == Some(&b'\\') {
        match bytes.get(content + 1) {
            Some(b'x') => content + 4,
            Some(b'u') if bytes.get(content + 2) == Some(&b'{') => source[content + 3..]
                .find('}')
                .map(|offset| content + 4 + offset)?,
            Some(_) => content + 2,
            None => return None,
        }
    } else {
        content + source[content..].chars().next()?.len_utf8()
    };
    (bytes.get(closing) == Some(&b'\'')).then_some(closing + 1)
}

/// Preserve byte offsets while removing Rust comments and literal contents.
/// Structural assertions therefore cannot be satisfied by examples, rustdoc,
/// panic text, or deliberately adversarial raw strings.
fn rust_code(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut code = bytes.to_vec();
    let mut index = 0usize;
    while index < bytes.len() {
        let next = bytes.get(index + 1).copied();
        if bytes[index] == b'/' && next == Some(b'/') {
            let end = bytes[index..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |offset| index + offset);
            code[index..end].fill(b' ');
            index = end;
            continue;
        }
        if bytes[index] == b'/' && next == Some(b'*') {
            let start = index;
            let mut depth = 1usize;
            index += 2;
            while index < bytes.len() && depth != 0 {
                if bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..].starts_with(b"*/") {
                    depth = depth.checked_sub(1).expect("balanced block comments");
                    index += 2;
                } else {
                    index += 1;
                }
            }
            code[start..index].fill(b' ');
            continue;
        }

        let raw_prefix_len = match (bytes[index], next) {
            (b'r', _) => Some(1usize),
            (b'b' | b'c', Some(b'r')) => Some(2usize),
            _ => None,
        };
        if let Some(prefix_len) = raw_prefix_len {
            let prefix_end = index + prefix_len;
            let mut quote = prefix_end;
            while bytes.get(quote) == Some(&b'#') {
                quote += 1;
            }
            if bytes.get(quote) == Some(&b'"') {
                let hashes = quote - prefix_end;
                let terminator = format!("\"{}", "#".repeat(hashes));
                let end = source[quote + 1..]
                    .find(&terminator)
                    .map_or(bytes.len(), |offset| quote + 1 + offset + terminator.len());
                code[index..end].fill(b' ');
                index = end;
                continue;
            }
        }
        if bytes[index] == b'"' {
            let start = index;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            code[start..index].fill(b' ');
            continue;
        }
        if bytes[index] == b'\''
            && let Some(end) = char_literal_end(source, index)
        {
            code[index..end].fill(b' ');
            index = end;
            continue;
        }
        index += 1;
    }
    String::from_utf8(code).expect("lexical Rust source remains UTF-8")
}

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

fn declaration_bodies<'source>(source: &'source str, declaration: &str) -> Vec<&'source str> {
    let mut bodies = Vec::new();
    let mut search_from = 0usize;
    while let Some(relative) = source[search_from..].find(declaration) {
        let start = search_from + relative;
        let body = declaration_body(&source[start..], declaration);
        let end = start + body.len();
        bodies.push(&source[start..end]);
        search_from = end;
    }
    bodies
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

fn cfg_block_ranges(source: &str, cfg: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut search_from = 0usize;
    while let Some(relative) = source[search_from..].find(cfg) {
        let start = search_from + relative;
        let after_cfg = start + cfg.len();
        let Some(body_relative) = source[after_cfg..].find(|value: char| !value.is_whitespace())
        else {
            break;
        };
        let body_start = after_cfg + body_relative;
        if source.as_bytes()[body_start] != b'{' {
            search_from = after_cfg;
            continue;
        }
        let mut depth = 0usize;
        let mut end = None;
        for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
            match *byte {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(body_start + offset + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end.expect("cfg block must close");
        ranges.push((body_start, end));
        search_from = end;
    }
    ranges
}

fn call_arguments<'source>(source: &'source str, call: &str) -> Vec<&'source str> {
    let mut calls = Vec::new();
    let mut search_from = 0usize;
    while let Some(relative) = source[search_from..].find(call) {
        let args_start = search_from + relative + call.len();
        let mut depth = 1usize;
        for (offset, byte) in source.as_bytes()[args_start..].iter().enumerate() {
            match *byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        let end = args_start + offset;
                        calls.push(&source[args_start..end]);
                        search_from = end + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        assert!(search_from > args_start, "call must close: {call}");
    }
    calls
}

fn top_level_argument_count(arguments: &str) -> usize {
    let mut delimiters = Vec::new();
    let mut commas = 0usize;
    for byte in arguments.bytes() {
        match byte {
            b'(' | b'[' | b'{' => delimiters.push(byte),
            b')' | b']' | b'}' => {
                delimiters.pop().expect("nested call delimiter must pair");
            }
            b',' if delimiters.is_empty() => commas += 1,
            _ => {}
        }
    }
    assert!(delimiters.is_empty(), "nested call delimiters must close");
    commas + usize::from(!arguments.trim_end().ends_with(','))
}

fn selected_undef_branches(source: &str) -> Vec<&str> {
    const SELECTED: &str = "#[cfg(feature = \"term-heap-kernel-migration\")]";
    const DEFAULT: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    const REQUEST: &str = "request_synthetic_undef_materialization(";

    let mut branches = Vec::new();
    let mut search_from = 0usize;
    while let Some(relative) = source[search_from..].find(SELECTED) {
        let start = search_from + relative;
        let after_selected = start + SELECTED.len();
        let Some(default_relative) = source[after_selected..].find(DEFAULT) else {
            break;
        };
        let end = after_selected + default_relative;
        let branch = &source[start..end];
        if branch.contains(REQUEST) {
            branches.push(branch);
        }
        search_from = end + DEFAULT.len();
    }
    branches
}

#[test]
fn selected_error_handler_reroutes_snapshot_before_mutation() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let custom = declaration_body(interp, "fn try_dispatch_error_handler_with_entry(");
    let custom_selected = cfg_block(custom, "#[cfg(feature = \"term-heap-kernel-migration\")]");
    for required in [
        "replay_selected_error_handler_reroute_args(Register::X(2)",
        ".atom_word(target_module)",
        ".atom_word(target_function)",
        "finish_selected_erl_debugger_reroute_args(Register::X(2))",
        "self.process.x_regs[0] = target_module",
        "self.process.x_regs[1] = target_function",
    ] {
        assert!(
            custom_selected.contains(required),
            "selected custom handler lost {required}"
        );
    }

    let module = declaration_body(
        interp,
        "fn try_dispatch_module_undefined_handler_with_entry(",
    );
    let module_selected = cfg_block(module, "#[cfg(feature = \"term-heap-kernel-migration\")]");
    for required in [
        "replay_selected_error_handler_reroute_args(Register::X(1)",
        ".atom_word(target_function)",
        "finish_selected_erl_debugger_reroute_args(Register::X(1))",
        "self.process.x_regs[0] = target_function",
    ] {
        assert!(
            module_selected.contains(required),
            "selected module handler lost {required}"
        );
    }

    for selected in [custom_selected, module_selected] {
        for old_authority in ["args_list_for_undef", "Term::", ".view()", "Vec<Term>"] {
            assert!(
                !selected.contains(old_authority),
                "selected error-handler reroute retains old authority: {old_authority}"
            );
        }
        let reserve = selected
            .find("replay_selected_error_handler_reroute_args")
            .expect("the reroute must reserve and replay its argument list");
        let atom = selected
            .find(".atom_word")
            .expect("the reroute must prepare its lexical atom words");
        let publish = selected
            .find("finish_selected_erl_debugger_reroute_args")
            .expect("the reroute must publish its built list once");
        let module_switch = selected
            .find("if is_tail")
            .expect("the reroute must select its exact handler entry mode");
        assert!(reserve < atom);
        assert!(atom < publish);
        assert!(publish < module_switch);
        assert!(selected.contains("if is_tail"));
        assert!(selected.contains("self.enter_tail_module("));
        assert!(selected.contains("self.process.call_stack.push(ReturnFrame"));
    }
    assert!(module.contains("admitted_target_owner.or_else(||"));
    assert!(module.contains(".map(ExecutionModuleOwner::activated)"));

    let custom_default = cfg_block(
        custom,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(custom_default.contains("self.args_list_for_undef(arity)"));
    assert!(custom_default.contains("Term::atom_indexed(target_module.clone())"));
    assert!(custom_default.contains("self.process.x_regs[2] = args_list"));
    assert!(custom_default.contains("if is_tail"));
    assert!(custom_default.contains("self.enter_tail_module("));
    assert!(custom_default.contains("self.process.call_stack.push(ReturnFrame"));

    let module_default = cfg_block(
        module,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(module_default.contains("self.args_list_for_undef(arity)"));
    assert!(module_default.contains("Term::atom_indexed(target_function.clone())"));
    assert!(module_default.contains("self.process.x_regs[1] = args_list"));
    assert!(module_default.contains("if is_tail"));
    assert!(module_default.contains("self.enter_tail_module("));
    assert!(module_default.contains("self.process.call_stack.push(ReturnFrame"));
}

#[test]
fn undefined_function_handler_disposition_is_exhaustive_and_stock_only() {
    let raw_interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let lexical = rust_code(raw_interp);
    let interp = lexical.as_str();
    let disposition = declaration_body(interp, "enum UndefinedFunctionHandlerDisposition {");
    for variant in ["StockDefault", "CustomDispatched", "CustomMissingTerminal"] {
        assert_eq!(
            disposition.matches(variant).count(),
            1,
            "undefined-function handler disposition changed for {variant}"
        );
    }

    let custom = declaration_body(interp, "fn try_dispatch_error_handler_with_entry(");
    assert!(custom.contains("Result<UndefinedFunctionHandlerDisposition, InterpError>"));
    assert!(custom.contains("UndefinedFunctionHandlerDisposition::StockDefault"));
    assert!(custom.contains("UndefinedFunctionHandlerDisposition::CustomDispatched"));
    assert!(custom.contains("UndefinedFunctionHandlerDisposition::CustomMissingTerminal"));
    assert!(
        custom.contains(".resolve_exported_function(undefined_function_atom_index().atom(), 3)")
    );
    assert!(
        !custom.contains(".functions"),
        "a private undefined_function/3 definition must not be callable"
    );

    let autoload = declaration_body(interp, "fn signal_autoload(");
    let custom_first = autoload
        .find("match self.try_dispatch_error_handler(")
        .expect("autoload first classifies the configured process handler");
    let stock_autoload = autoload
        .find("if !autoload_possible || self.process.autoload_already_failed")
        .expect("only the stock handler reaches target autoload");
    assert!(custom_first < stock_autoload);
    assert!(autoload.contains("UndefinedFunctionHandlerDisposition::CustomMissingTerminal =>"));

    let consumers = [
        "fn signal_autoload(",
        "fn dispatch_selected_apply_mfa(",
        "fn op_call_ext_user_module_fallback<const JIT: bool>(",
        "fn op_call_ext_only_user_module_fallback(",
        "fn dispatch_selected_call_fun(",
        "fn dispatch_external_fun_after_mfa_fallthrough(",
        "fn op_apply(",
        "fn op_apply_last(",
    ];
    for declaration in consumers {
        let body = declaration_body(interp, declaration);
        assert!(
            body.contains("UndefinedFunctionHandlerDisposition::StockDefault"),
            "handler disposition is not explicit in {declaration}"
        );
        assert!(
            body.contains("UndefinedFunctionHandlerDisposition::CustomDispatched"),
            "custom dispatch is not explicit in {declaration}"
        );
        assert!(
            body.contains("UndefinedFunctionHandlerDisposition::CustomMissingTerminal"),
            "custom missing terminal is not explicit in {declaration}"
        );
    }

    let selected_apply = declaration_body(interp, "fn dispatch_selected_apply_mfa(");
    assert!(selected_apply.contains("DirectMfaTargetResolution::CurrentMissingExport { owner }"));
    assert!(selected_apply.contains("try_dispatch_module_undefined_handler_with_entry("));
    assert!(selected_apply.contains("Some(owner)"));

    let setup = declaration_bodies(interp, "fn setup_closure_entry(")
        .into_iter()
        .find(|body| body.contains("resolve_wire_decoded_local_fun("))
        .expect("inherent setup_closure_entry body");
    let external_gate = setup
        .find("if closure.fun_label == u32::MAX && closure.kind == dreamvm_term::FunKind::External")
        .expect("native higher-order external dispatch is kind-gated");
    let local_admission = setup
        .find("let generation = acquire_local_fun_generation(")
        .expect("a MAX-labelled local fun still reaches local-generation admission");
    setup[local_admission..]
        .find("Exception::undef_with_lambda_frame(")
        .expect("an absent local generation retains the lambda undef terminal");
    assert!(external_gate < local_admission);
    assert_eq!(
        setup
            .matches("ApplyFunExecution::ExternalMfaPending {")
            .count(),
        1,
        "one rooted external-MFA carrier owns non-static native higher-order dispatch"
    );
    let carrier = setup
        .find("return Ok(Some(ApplyFunExecution::ExternalMfaPending {")
        .expect("native higher-order setup stages the external MFA carrier");
    let context_free = setup
        .find("if ctx.is_none()")
        .expect("context-free native callers retain synchronous fallback");
    let context_free_none = setup[context_free..carrier]
        .find("return Ok(None)")
        .map(|offset| context_free + offset)
        .expect("context-free native callers return the established None terminal");
    assert!(context_free < context_free_none && context_free_none < carrier);
    let fields = &setup[carrier..local_admission];
    for required in [
        "module: closure.module.clone()",
        "function: closure.function.clone()",
        "fun_term: fun_term.clone()",
        "args: args.to_vec()",
    ] {
        assert!(
            fields.contains(required),
            "external MFA carrier lost {required}"
        );
    }
    for forbidden in [
        "try_dispatch_error_handler",
        "ExternalAutoloadPending",
        "APPLY_FUN_RETURN_SENTINEL",
        "self.x_regs[",
        "acquire_external_fun_generation",
    ] {
        assert!(
            !fields.contains(forbidden),
            "native higher-order setup claimed slot-entry authority: {forbidden}"
        );
    }

    let staged = declaration_body(interp, "fn dispatch_pending_external_mfa_apply_fun(");
    let staged_start = interp
        .find("fn dispatch_pending_external_mfa_apply_fun(")
        .expect("external MFA slot-entry driver");
    assert!(
        raw_interp[..staged_start]
            .trim_end()
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "the owning-term carrier driver must be cfg-default"
    );
    let take = staged
        .find("std::mem::replace(&mut pending.execution, ApplyFunExecution::NativeInFlight)")
        .expect("slot entry consumes the exact carrier into NativeInFlight");
    let install_args = staged
        .find("for (index, arg) in args.iter().enumerate()")
        .expect("slot entry installs ordered callback arguments");
    let sentinel = staged
        .find("return_ip: APPLY_FUN_RETURN_SENTINEL")
        .expect("slot entry installs one callback sentinel");
    let shared = staged
        .find("DispatchSite::CallFunLast")
        .expect("slot entry uses the shared tail CallFun funnel");
    let retained_omission = staged
        .find("pending.omit_raise_site_frame")
        .expect("slot entry retains the outer tail-frame fact");
    let fallthrough = staged
        .find("self.dispatch_external_fun_after_mfa_fallthrough(")
        .expect("MFA FallThrough enters the extracted user-module tail");
    let explicit_mode = staged
        .find("ExternalFunEntryMode::ExistingApplySentinel {")
        .expect("native callback reuses the already-installed sentinel explicitly");
    let omission_argument = staged[explicit_mode..]
        .find("omit_raise_site_frame,")
        .map(|offset| explicit_mode + offset)
        .expect("the explicit entry mode carries the retained omission fact");
    assert!(take < retained_omission);
    assert!(take < install_args && install_args < sentinel && sentinel < shared);
    assert!(shared < fallthrough);
    assert!(fallthrough < explicit_mode && explicit_mode < omission_argument);
    assert!(
        !staged.contains("Some(0)"),
        "native slot entry must not impersonate opcode deallocation"
    );
    assert_eq!(
        staged
            .matches("return_ip: APPLY_FUN_RETURN_SENTINEL")
            .count(),
        1,
        "external MFA slot entry installs one sentinel"
    );
    assert!(staged.contains(
        "InterpError::ModuleNotLoaded { .. } | InterpError::ModuleActivationPending { .. }"
    ));
    assert_eq!(
        staged.matches("let sentinel = self").count(),
        2,
        "autoload and retry are the only sentinel rollback branches"
    );
    let autoload_pop = staged
        .find("let sentinel = self")
        .expect("autoload conversion removes the staged sentinel");
    let autoload_carrier = staged
        .find(".execution = ApplyFunExecution::ExternalAutoloadPending {")
        .expect("autoload conversion restores an unentered rooted carrier");
    let autoload_signal = staged
        .find("return self.signal_stock_autoload(")
        .expect("autoload conversion publishes through stock policy");
    assert!(autoload_pop < autoload_carrier && autoload_carrier < autoload_signal);
    let retry_pop = staged
        .rfind("let sentinel = self")
        .expect("wrapper and activation retry remove their sentinel");
    let retry_carrier = staged
        .rfind(".execution = ApplyFunExecution::ExternalMfaPending {")
        .expect("wrapper and activation retry restore the exact carrier");
    assert!(retry_pop < retry_carrier);

    let fallthrough = declaration_body(interp, "fn dispatch_external_fun_after_mfa_fallthrough(");
    assert!(!fallthrough.contains("setup_closure_entry"));
    assert!(fallthrough.contains("resolve_exported_function(function.atom(), arity)"));
    assert!(fallthrough.contains("ExternalFunFallthrough::Autoload"));
    assert!(fallthrough.contains("Exception::undef_with_mfa_no_interner("));
    assert!(fallthrough.contains("tail_call: entry_mode.is_tail()"));
    assert!(fallthrough.contains("entry_mode.physical_dealloc()"));
    assert!(fallthrough.contains("entry_mode.omit_raise_site_frame()"));
    assert!(fallthrough.contains("try_dispatch_error_handler_with_entry("));
    assert!(fallthrough.contains("try_dispatch_module_undefined_handler_with_entry("));
    let reuse_user = fallthrough
        .find("ExternalFunEntryMode::ExistingApplySentinel { .. } =>")
        .expect("user export has an explicit existing-sentinel entry arm");
    let handler_policy = fallthrough
        .find("let handler_entry =")
        .expect("undefined handlers receive the explicit entry policy");
    let reuse_user = &fallthrough[reuse_user..handler_policy];
    assert!(reuse_user.contains("drop(self.cur_module.replace(target_owner))"));
    for forbidden in ["call_stack.push", "y_top", "shrink_stack_words"] {
        assert!(
            !reuse_user.contains(forbidden),
            "existing-sentinel user entry must not mutate {forbidden}"
        );
    }

    let entry_mode = declaration_body(interp, "enum ExternalFunEntryMode {");
    assert!(entry_mode.contains("Opcode { dealloc: Option<u16> }"));
    assert!(entry_mode.contains("Apply2Opcode { is_tail: bool }"));
    assert!(entry_mode.contains("ExistingApplySentinel { omit_raise_site_frame: bool }"));
    let entry_methods = declaration_body(interp, "impl ExternalFunEntryMode {");
    assert!(entry_methods.contains("Self::ExistingApplySentinel { .. } => None"));
    assert!(entry_methods.contains("Self::Apply2Opcode { .. } => None"));
    let omission = declaration_body(entry_methods, "fn omit_raise_site_frame(");
    assert!(omission.contains("Self::ExistingApplySentinel {"));
    assert!(omission.contains("Self::Apply2Opcode { is_tail } => is_tail"));
    assert!(entry_methods.contains("matches!(self, Self::ExistingApplySentinel { .. })"));

    for handler in [
        declaration_body(interp, "fn try_dispatch_error_handler_with_entry("),
        declaration_body(
            interp,
            "fn try_dispatch_module_undefined_handler_with_entry(",
        ),
    ] {
        assert!(handler.contains("else if entry_mode.reuses_apply_sentinel()"));
        let reuse = handler
            .find("else if entry_mode.reuses_apply_sentinel()")
            .expect("handler reuses the installed sentinel");
        let fresh = handler[reuse..]
            .find("else {")
            .map(|offset| reuse + offset)
            .expect("ordinary non-tail handler retains fresh-frame entry");
        let reuse = &handler[reuse..fresh];
        assert!(reuse.contains("self.cur_module"));
        assert!(!reuse.contains("call_stack.push"));
    }

    let selected = declaration_body(interp, "fn dispatch_selected_call_fun(");
    assert!(!selected.contains("ExternalMfaPending"));
    assert!(!selected.contains("ExternalAutoloadPending"));

    let raw_error = include_str!("../../dreamvm-error/src/lib.rs");
    let error = rust_code(raw_error);
    let carrier_start = error
        .find("ExternalMfaPending {")
        .expect("error protocol declares the rooted default carrier");
    assert!(
        raw_error[..carrier_start]
            .trim_end()
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "ExternalMfaPending must not enter the selected protocol"
    );
    let carrier = declaration_body(&error, "ExternalMfaPending {");
    for required in [
        "module: dreamvm_term::AtomIndex",
        "function: dreamvm_term::AtomIndex",
        "fun_term: dreamvm_term::Term",
        "args: Vec<dreamvm_term::Term>",
    ] {
        assert!(carrier.contains(required), "carrier schema lost {required}");
    }
    let visitor = declaration_bodies(&error, "pub fn visit_term_roots_mut<'a>(")
        .into_iter()
        .find(|body| body.contains("Self::ExternalMfaPending"))
        .expect("ApplyFunExecution root visitor must retain the external MFA carrier");
    assert!(visitor.contains("Self::ExternalMfaPending { fun_term, args, .. }"));
    let visit_fun = visitor
        .find("visit(fun_term)")
        .expect("the original fun is the first external MFA root");
    let visit_args = visitor
        .find("for arg in args")
        .expect("the ordered callback arguments remain roots");
    assert!(visit_fun < visit_args);

    let resume = declaration_body(interp, "fn resume_pending_external_fun_autoload(");
    assert!(resume.contains("ApplyFunExecution::ExternalAutoloadPending {"));
    assert!(resume.contains("ApplyFunExecution::ExternalMfaPending {"));
    assert!(!resume.contains("setup_closure_entry("));
    for retained in ["fun_term,", "args,", "function,"] {
        assert!(
            resume.contains(retained),
            "autoload completion lost the exact callback field {retained}"
        );
    }

    let retain = declaration_body(interp, "fn retain_higher_order_caller(");
    assert!(retain.contains("ApplyFunExecution::ExternalMfaPending { .. }"));
    let tail = declaration_body(interp, "fn ho_tail_apply_fun_call(");
    let pending = tail
        .find("ApplyFunExecution::ExternalMfaPending { .. }")
        .expect("tail dispatch classifies the unentered external MFA carrier");
    let pop = tail
        .find(".call_stack")
        .expect("entered tail callbacks consume their sentinel");
    assert!(pending < pop);

    let process = rust_code(include_str!("../../dreamvm-process/src/process.rs"));
    let root_count = declaration_body(&process, "pub fn term_root_count(&self)");
    assert!(root_count.contains("ApplyFunExecution::ExternalMfaPending { args, .. }"));
    assert!(root_count.contains("1 + args.len()"));

    let scheduler = rust_code(include_str!("../src/run_loop/mod.rs"));
    assert!(
        !scheduler.contains("ExternalMfaPending"),
        "selected-free ExternalMfaPending must ride the generic ApplyFunRequested arm"
    );
    let raw_autoload_oracle = include_str!("autoload_code_path.rs");
    let autoload_oracle = rust_code(raw_autoload_oracle);
    let selected_control = declaration_body(
        &autoload_oracle,
        "fn external_fun_comparator_autoload_parks_then_resumes_once(",
    );
    assert!(selected_control.contains("drive_observing_waits(&mut sched, &entry)"));
    assert!(selected_control.contains("EXTERNAL_COMPARATOR_TRANSCRIPT"));
    let selected_control_start = autoload_oracle
        .find("fn external_fun_comparator_autoload_parks_then_resumes_once(")
        .expect("selected real-lists external-fun control");
    let selected_control_prefix = &autoload_oracle[..selected_control_start];
    let selected_control_attrs = &selected_control_prefix[selected_control_prefix
        .rfind('}')
        .map_or(0, |prior_item| prior_item + 1)..];
    assert!(
        !selected_control_attrs.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "the real-lists external-fun control must execute in selected mode"
    );
    let ho_frame = declaration_body(interp, "fn stamp_ho_bif_frame(");
    let preserve = ho_frame
        .find("exc.synthetic_top_frame.is_some() || exc.prebuilt_top_frame.is_some()")
        .expect("native higher-order dispatch preserves a deeper exact terminal");
    let stamp = ho_frame
        .find("exc.with_synthetic_top_frame(")
        .expect("a bare higher-order BIF fault still names the BIF");
    assert!(preserve < stamp);

    let local_autoload = declaration_body(interp, "fn signal_local_fun_autoload(");
    assert!(local_autoload.contains("DispatchOutcome::Autoload"));
    assert!(local_autoload.contains("InterpError::ModuleNotLoaded"));
    assert!(!local_autoload.contains("try_dispatch_error_handler"));
    for declaration in [
        "fn dispatch_selected_call_fun(",
        "fn dispatch_call_fun_term(",
    ] {
        let body = declaration_body(interp, declaration);
        let no_module = body
            .find("LocalFunGeneration::NoModule =>")
            .map(|start| &body[start..])
            .expect("local-fun NoModule arm");
        assert!(
            no_module.contains("self.signal_local_fun_autoload("),
            "local fun must preserve undefined_lambda autoload in {declaration}"
        );
    }
    let default_call_fun = declaration_body(interp, "fn dispatch_call_fun_term(");
    assert!(default_call_fun.contains(
        "if closure.fun_label == u32::MAX && closure.kind == dreamvm_term::FunKind::External"
    ));

    let apply2 = declaration_bodies(interp, "fn try_intercept_apply2(")
        .into_iter()
        .find(|body| body.contains("prepare_apply2_dispatch("))
        .expect("cfg-default apply/2 intercept body");
    let selected_apply2 = declaration_bodies(interp, "fn try_intercept_apply2(")
        .into_iter()
        .find(|body| body.contains("dispatch_selected_apply_mfa("))
        .expect("selected apply/2 intercept body");
    let external = selected_apply2
        .find("if metadata.kind == dreamvm_term::FunKind::External")
        .expect("selected apply/2 classifies its projected fun metadata");
    let shared_mfa = selected_apply2
        .find("self.dispatch_selected_apply_mfa(")
        .expect("selected external apply/2 enters the shared MFA disposition");
    let local_fun = selected_apply2
        .find("self.dispatch_selected_call_fun(")
        .expect("selected local apply/2 retains the CallFun disposition");
    assert!(external < shared_mfa && shared_mfa < local_fun);
    let retry_classification = selected_apply2
        .find("let retry_same_instruction = selected_dynamic_mfa_requires_register_restore(&step);")
        .expect("selected apply/2 uses the shared dynamic-MFA replay classifier");
    let restore = selected_apply2
        .find("if retry_same_instruction {")
        .expect("selected apply/2 restores its original inputs before replay");
    let retry_window = &selected_apply2[retry_classification..restore];
    assert!(selected_apply2.contains("Err(InterpError::CallablePurgePending { .. })"));
    assert!(retry_window.contains("rebase_direct_callable_admission_retry_x0(apply_fun)"));
    assert!(
        !retry_window.contains("ResidentExceptionMaterializationRequested"),
        "a committed resident exception must not replay apply/2"
    );
    let restore_body = &selected_apply2[restore..];
    assert!(restore_body.contains("self.process.x_regs[0] = apply_fun"));
    assert!(restore_body.contains("self.process.x_regs[1] = apply_arguments"));
    assert_eq!(
        apply2
            .matches("f.kind == dreamvm_term::FunKind::External")
            .count(),
        2,
        "apply/2 runtime preflight and autoload consumption both reject MAX-labelled local funs"
    );
    let prepare_apply2 = declaration_body(interp, "fn prepare_apply2_dispatch<");
    assert_eq!(
        prepare_apply2
            .matches("closure.kind == dreamvm_term::FunKind::External")
            .count(),
        1,
        "apply/2 preparation has one exact external-fun MFA resolution gate"
    );
    assert!(!prepare_apply2.contains("dispatch_bif("));
    assert!(!prepare_apply2.contains("BifResult"));
    assert!(
        !prepare_apply2.contains("target_loaded"),
        "default apply/2 must not restore the retired snapshot visibility gate"
    );
    let external = prepare_apply2
        .find("if closure.fun_label == u32::MAX && closure.kind == dreamvm_term::FunKind::External")
        .expect("apply/2 preparation classifies an external fun");
    let admission = prepare_apply2[external..]
        .find("let Some(owner) = acquire_external_fun_generation(")
        .map(|offset| external + offset)
        .expect("external apply/2 admits the exact current generation");
    assert!(
        !prepare_apply2[external..admission].contains("module_table"),
        "a process module-table snapshot must not gate exact-current apply/2 admission"
    );
    let miss = prepare_apply2
        .find("return Ok(Apply2Setup::ExternalExportMiss {")
        .expect("loaded apply/2 export miss retains a typed carrier");
    let miss = &prepare_apply2[miss..];
    for field in [
        "target_module: closure.module.clone()",
        "target_function: closure.function.clone()",
        "eff_arity",
        "target_owner: owner",
        "expanded",
    ] {
        assert!(miss.contains(field), "apply/2 miss carrier lost {field}");
    }
    assert!(!miss.contains("Exception::undef_with_mfa_no_interner("));
    let miss_consumer = apply2
        .find("Ok(Apply2Setup::ExternalExportMiss {")
        .map(|start| &apply2[start..])
        .expect("default apply/2 consumes the loaded-export carrier");
    let install = miss_consumer
        .find("self.install_dynamic_apply_args(&expanded)")
        .expect("apply/2 installs retained arguments after accepting the carrier");
    let shared = miss_consumer
        .find("self.dispatch_external_fun_after_mfa_fallthrough(")
        .expect("apply/2 miss enters the canonical external-fun disposition");
    let mode = miss_consumer
        .find("ExternalFunEntryMode::Apply2Opcode { is_tail }")
        .expect("apply/2 pins its ordinary-or-tail entry mode");
    let owner = miss_consumer
        .find("Some(target_owner)")
        .expect("apply/2 forwards its exact admitted target generation");
    assert!(install < shared && shared < mode && mode < owner);
    let autoload_arm = apply2
        .find("Ok(Apply2Setup::AutoloadNeeded {")
        .map(|start| &apply2[start..])
        .expect("apply/2 shared autoload arm");
    let classify = autoload_arm
        .find("let is_external = matches!(")
        .expect("apply/2 classifies its rooted fun before selecting autoload policy");
    let external = autoload_arm
        .find("if is_external {")
        .expect("apply/2 retains a distinct external-fun path");
    assert!(autoload_arm[classify..external].contains("f.kind == dreamvm_term::FunKind::External"));
    let external_autoload = autoload_arm
        .find("Some(self.signal_autoload(")
        .expect("only the external apply/2 fun reaches undefined_function policy");
    let local_autoload = autoload_arm
        .find("Some(self.signal_local_fun_autoload(")
        .expect("the local apply/2 fun retains undefined_lambda policy");
    assert!(
        classify < external && external < external_autoload && external_autoload < local_autoload
    );
}

#[test]
fn every_live_undefined_call_producer_propagates_the_holder_request() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let autoload = declaration_body(interp, "fn signal_autoload(");
    assert!(autoload.contains("try_dispatch_error_handler("));
    assert!(autoload.contains("arity, is_tail)?"));

    let call_ext = declaration_body(
        interp,
        "fn op_call_ext_user_module_fallback<const JIT: bool>(",
    );
    assert!(call_ext.contains("try_dispatch_error_handler("));
    assert!(call_ext.contains("try_dispatch_module_undefined_handler_with_entry("));
    assert!(call_ext.contains("current_owner_for_handler"));
    assert!(call_ext.contains("dest_arity,"));
    assert!(call_ext.contains("false,"));

    let call_ext_only = declaration_body(interp, "fn op_call_ext_only_user_module_fallback(");
    assert!(call_ext_only.contains("try_dispatch_error_handler("));
    assert!(call_ext_only.contains("try_dispatch_module_undefined_handler("));
    assert!(call_ext_only.contains("dest_arity,"));
    assert!(call_ext_only.contains("true,"));

    let selected_call_fun = declaration_body(interp, "fn dispatch_selected_call_fun(");
    assert!(selected_call_fun.contains("try_dispatch_error_handler("));
    assert!(selected_call_fun.contains("try_dispatch_module_undefined_handler("));
    assert!(selected_call_fun.contains("arity,"));
    assert!(selected_call_fun.contains("site.is_tail(),"));

    let default_call_fun = declaration_body(interp, "fn dispatch_call_fun_term(");
    assert!(default_call_fun.contains("dispatch_external_fun_after_mfa_fallthrough("));
    assert!(default_call_fun.contains("arity,"));
    assert!(default_call_fun.contains("ExternalFunEntryMode::Opcode { dealloc }"));
    assert_eq!(
        interp
            .matches("self.dispatch_external_fun_after_mfa_fallthrough(")
            .count(),
        3,
        "default CallFun, apply/2, and staged higher-order dispatch share one external-fun tail"
    );
    let default_fallthrough =
        declaration_body(interp, "fn dispatch_external_fun_after_mfa_fallthrough(");
    assert!(default_fallthrough.contains("try_dispatch_error_handler_with_entry("));
    assert!(default_fallthrough.contains("try_dispatch_module_undefined_handler_with_entry("));
    assert!(default_fallthrough.contains("entry_mode.is_tail()"));

    let replay = declaration_body(interp, "fn replay_selected_error_handler_reroute_args(");
    for required in [
        "selected_erl_debugger_reroute_args_replay_ready",
        "reserve_selected_erl_debugger_reroute_args",
        "destination",
        "arity as usize",
        "if !replay_ready",
    ] {
        assert!(replay.contains(required), "selected replay lost {required}");
    }

    let holder = declaration_body(interp, "fn reserve_selected_erl_debugger_reroute_args(");
    assert!(holder.contains("arguments.extend_from_slice(&self.x_regs[..arity])"));
    assert!(holder.contains("ResidentBifTarget::ErlDebuggerRerouteArgs"));
    assert!(holder.contains("destination,"));

    let invoke = declaration_body(interp, "pub fn invoke_resident_stateless_bif(");
    assert!(invoke.contains("ResidentBifTarget::ErlDebuggerRerouteArgs"));
    assert!(invoke.contains("PreparedTermBuildPlan::build(root_count"));
    assert!(invoke.contains("list = builder.cons(value, list)"));
    assert!(invoke.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));
}

#[test]
fn selected_external_fun_export_misses_use_the_resident_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = declaration_body(interp, "fn dispatch_selected_call_fun(");
    for required in [
        "request_synthetic_undef_materialization(",
        "metadata.module.atom().clone()",
        "metadata.function.atom().clone()",
        "arity_usize",
        "site.is_tail()",
        "InterpError::ResidentExceptionMaterializationFailed",
    ] {
        assert!(
            selected.contains(required),
            "selected external-fun miss lost {required}"
        );
    }
    for old_authority in [
        "Term::",
        "args_list_for_undef",
        "Exception::",
        "InterpError::Exception",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected external-fun miss retains {old_authority}"
        );
    }
    for required in [
        "let module_present = target_owner.is_some();",
        "let already_failed = self.process.autoload_already_failed(&metadata.module);",
        "if !module_present && self.proc_ctx.is_some() && !already_failed",
        "try_dispatch_error_handler(",
        "try_dispatch_module_undefined_handler(",
        "site.is_tail()",
    ] {
        assert!(
            selected.contains(required),
            "selected external-fun reroute lost {required}"
        );
    }
    let reroute = selected
        .find("let dispatched_to_handler = match self.try_dispatch_error_handler(")
        .expect("selected external-fun reroute");
    let deallocate = selected[reroute..]
        .find("if let Some(words) = dealloc")
        .map(|offset| reroute + offset)
        .expect("tail deallocation follows successful selected reroute");
    assert!(reroute < deallocate);

    let default = declaration_body(interp, "fn dispatch_external_fun_after_mfa_fallthrough(");
    assert!(default.contains("try_dispatch_error_handler_with_entry("));
    assert!(default.contains("try_dispatch_module_undefined_handler_with_entry("));
    assert!(default.contains("entry_mode.is_tail()"));
    assert!(!default.contains("Some(0)"));
    let default_reroute = default
        .find(".try_dispatch_error_handler_with_entry(")
        .expect("default external-fun handler classification");
    let default_deallocate = default[default_reroute..]
        .find("if let Some(d) = entry_mode.physical_dealloc()")
        .map(|offset| default_reroute + offset)
        .expect("tail deallocation follows successful default reroute");
    assert!(default_reroute < default_deallocate);
    assert_eq!(
        default
            .matches("Exception::undef_with_mfa_no_interner(")
            .count(),
        1,
        "only the cfg-default external-fun miss retains the raw exception"
    );
}

#[test]
fn selected_apply_last_export_miss_uses_the_resident_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let apply_last = declaration_body(interp, "fn op_apply_last(");
    let selected = selected_undef_branches(apply_last);
    assert_eq!(
        selected.len(),
        1,
        "ApplyLast has one selected loaded-module export-miss terminal"
    );
    for required in [
        "try_dispatch_error_handler(",
        "try_dispatch_module_undefined_handler_with_entry(",
        "if !committed",
        "request_synthetic_undef_materialization(",
        "mod_idx.atom().clone()",
        "fun_idx.atom().clone()",
        "*arity as usize",
        "true",
        "InterpError::ResidentExceptionMaterializationFailed",
    ] {
        assert!(
            selected[0].contains(required),
            "selected ApplyLast export miss lost {required}"
        );
    }
    for old_authority in [
        "Term::",
        "args_list_for_undef",
        "Exception::",
        "InterpError::Exception",
    ] {
        assert!(
            !selected[0].contains(old_authority),
            "selected ApplyLast export miss retains {old_authority}"
        );
    }
    let handler = selected[0]
        .find("try_dispatch_error_handler(")
        .expect("selected ApplyLast checks the custom handler");
    let request = selected[0]
        .find("request_synthetic_undef_materialization(")
        .expect("selected ApplyLast requests the undef terminal");
    let deallocate = apply_last
        .find("shrink_stack_words((*dealloc as usize).saturating_add(1))")
        .expect("only committed ApplyLast dispatch deallocates");
    assert!(handler < request);
    assert!(request < deallocate);

    assert_eq!(
        apply_last
            .matches("Exception::undef_with_mfa_no_interner(")
            .count(),
        1,
        "only cfg-default ApplyLast retains the raw undef exception"
    );
    assert_eq!(
        apply_last
            .matches("self.args_list_for_undef(*arity)")
            .count(),
        1,
        "only cfg-default ApplyLast retains the raw argument-list authority"
    );
    let resolve = apply_last
        .find("resolve_dynamic_mfa_target(")
        .expect("ApplyLast export lookup");
    assert!(resolve < deallocate);
}

#[test]
fn selected_apply_export_misses_use_the_resident_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let apply = declaration_body(interp, "fn op_apply(");
    let selected = selected_undef_branches(apply);
    assert_eq!(
        selected.len(),
        1,
        "Apply has one typed loaded-module export-miss terminal"
    );
    for branch in &selected {
        for required in [
            "request_synthetic_undef_materialization(",
            "mod_idx.atom().clone()",
            "fun_idx.atom().clone()",
            "*arity as usize",
            "false",
            "InterpError::ResidentExceptionMaterializationFailed",
        ] {
            assert!(
                branch.contains(required),
                "selected Apply export miss lost {required}"
            );
        }
        for old_authority in [
            "Term::",
            "args.iter()",
            "Exception::",
            "InterpError::Exception",
        ] {
            assert!(
                !branch.contains(old_authority),
                "selected Apply export miss retains {old_authority}"
            );
        }
    }

    let first_selected = selected[0];
    assert!(first_selected.contains("try_dispatch_error_handler("));
    assert!(first_selected.contains("try_dispatch_module_undefined_handler_with_entry("));
    assert!(first_selected.contains("Some(owner)"));
    assert_eq!(
        apply
            .matches("Exception::undef_with_mfa_no_interner(")
            .count(),
        1,
        "only the cfg-default Apply branch retains a raw undef exception"
    );
    let raw_args = apply
        .find("let args: Vec<Term>")
        .expect("cfg-default Apply retains its raw argument snapshot");
    let raw_args_cfg = apply[..raw_args]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("raw Apply argument snapshot is cfg-default");
    assert!(raw_args - raw_args_cfg < 100);
}

#[test]
fn raw_undef_argument_builder_has_no_selected_callers() {
    const DEFAULT: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    const SELECTED: &str = "#[cfg(feature = \"term-heap-kernel-migration\")]";
    const CALL: &str = "self.args_list_for_undef(";

    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    assert!(interp.contains(&format!("{DEFAULT}\n    fn args_list_for_undef(")));
    let autoload = declaration_body(interp, "fn signal_autoload(");
    let custom_missing = autoload
        .find("UndefinedFunctionHandlerDisposition::CustomMissingTerminal =>")
        .expect("custom-handler terminal is explicit");
    let custom_missing_default = autoload[custom_missing..]
        .find(DEFAULT)
        .expect("custom-handler raw undef arguments remain cfg-default");
    assert!(
        autoload[custom_missing + custom_missing_default..]
            .contains("self.args_list_for_undef(arity)")
    );
    let default_ranges = cfg_block_ranges(interp, DEFAULT);
    let selected_ranges = cfg_block_ranges(interp, SELECTED);
    let mut calls = 0usize;
    let mut search_from = 0usize;
    while let Some(relative) = interp[search_from..].find(CALL) {
        let call = search_from + relative;
        let last_semicolon = interp[..call].rfind(';').unwrap_or(0);
        let default_statement = interp[..call]
            .rfind(DEFAULT)
            .is_some_and(|cfg| cfg > last_semicolon);
        let selected_statement = interp[..call]
            .rfind(SELECTED)
            .is_some_and(|cfg| cfg > last_semicolon);
        assert!(
            default_ranges
                .iter()
                .any(|(start, end)| *start < call && call < *end)
                || default_statement,
            "raw undef argument caller at byte {call} is not cfg-default"
        );
        assert!(
            !selected_ranges
                .iter()
                .any(|(start, end)| *start < call && call < *end)
                && !selected_statement,
            "raw undef argument caller at byte {call} remains selected"
        );
        calls += 1;
        search_from = call + CALL.len();
    }
    assert_eq!(
        calls, 11,
        "every raw undef argument caller, including the custom-handler terminal, is inventoried"
    );
}

#[test]
fn selected_present_module_export_misses_use_the_resident_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let functions = [
        (
            declaration_body(
                interp,
                "fn op_call_ext_user_module_fallback<const JIT: bool>(",
            ),
            "false",
            false,
        ),
        (
            declaration_body(interp, "fn op_call_ext_only_user_module_fallback("),
            "true",
            true,
        ),
    ];

    for (function, tail, reroutes) in functions {
        let selected = selected_undef_branches(function);
        assert_eq!(
            selected.len(),
            2,
            "both context-bearing and recursive selected misses need one terminal"
        );
        for branch in selected {
            for required in [
                "request_synthetic_undef_materialization(",
                "target_module.atom().clone()",
                "target_function.atom().clone()",
                "dest_arity as usize",
                tail,
                "InterpError::ResidentExceptionMaterializationFailed",
            ] {
                assert!(
                    branch.contains(required),
                    "selected export miss lost {required}"
                );
            }
            for old_authority in [
                "Term::",
                "args_list_for_undef",
                "Exception::",
                "InterpError::Exception",
            ] {
                assert!(
                    !branch.contains(old_authority),
                    "selected export miss retains {old_authority}"
                );
            }
            if reroutes {
                assert!(branch.contains("try_dispatch_error_handler("));
                assert!(
                    branch.contains("try_dispatch_module_undefined_handler(")
                        || branch.contains("try_dispatch_module_undefined_handler_with_entry(")
                );
            }
        }

        assert_eq!(
            function
                .matches("Exception::undef_with_mfa_no_interner(")
                .count(),
            2,
            "cfg-default context-bearing and recursive misses retain their raw exception"
        );
        assert_eq!(
            function
                .matches("self.args_list_for_undef(dest_arity)")
                .count(),
            2,
            "cfg-default misses retain exact argument-list frames"
        );
    }
}

#[test]
fn selected_autoload_undef_uses_the_resident_exception_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let autoload = declaration_body(interp, "fn signal_autoload(");
    assert!(!autoload.contains("args_or_arity"));

    let selected_start = autoload
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected undef statement");
    let selected_end = autoload[selected_start..]
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .map(|offset| selected_start + offset)
        .expect("default undef block follows selected statement");
    let selected = &autoload[selected_start..selected_end];
    for required in [
        "request_synthetic_undef_materialization(",
        "target_module.atom().clone()",
        "function_atom.atom().clone()",
        "arity as usize",
        "is_tail",
    ] {
        assert!(
            selected.contains(required),
            "selected undef lost {required}"
        );
    }
    for old_authority in [
        "Term::",
        "args_list_for_undef",
        "Exception::",
        "InterpError::Exception",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected autoload undef retains {old_authority}"
        );
    }

    let default = cfg_block(
        autoload,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(default.contains("Exception::undef_with_mfa_no_interner"));
    assert!(default.contains("self.args_list_for_undef(arity)"));
    assert!(default.contains("InterpError::Exception(exc)"));

    // Name every external-MFA producer so adding a call requires a semantic
    // classification instead of changing one aggregate number. Local-fun
    // loading has its own lambda-only carrier below.
    let lexical = rust_code(interp);
    let code = lexical.as_str();
    let calls = call_arguments(code, ".signal_autoload(");
    assert!(
        !calls.is_empty(),
        "the shared autoload policy retains live callers"
    );
    for arguments in calls {
        assert_eq!(
            top_level_argument_count(arguments),
            6,
            "autoload callers pass only site, MFA, admission, and tail state"
        );
        for removed in ["Term::", "args_list", "x_regs"] {
            assert!(
                !arguments.contains(removed),
                "autoload caller retains removed raw argument authority: {removed}"
            );
        }
    }
    let stock_calls = call_arguments(code, ".signal_stock_autoload(");
    assert!(
        !stock_calls.is_empty(),
        "stock autoload retains live policy owners"
    );
    for arguments in stock_calls {
        assert_eq!(
            top_level_argument_count(arguments),
            4,
            "stock autoload carries only its trace identity"
        );
    }
    let local_calls = call_arguments(interp, ".signal_local_fun_autoload(");
    assert!(
        !local_calls.is_empty(),
        "local-fun autoload retains live callers"
    );
    for arguments in local_calls {
        assert_eq!(
            top_level_argument_count(arguments),
            4,
            "local-fun autoload carries only its trace identity"
        );
    }

    let request = declaration_body(interp, "fn request_synthetic_undef_materialization(");
    assert!(request.contains("ResidentExceptionRootSelection::x_prefix(arity)"));
    assert!(request.contains("PreparedTermBuildPlan::build(arity"));
    assert!(request.contains("undef_with_synthetic_frame_omitting_raise_site"));
    assert!(request.contains("undef_with_synthetic_frame()"));
}

#[test]
fn real_beam_and_pinned_otp_pin_both_error_handler_consumers() {
    let custom = include_str!("../../dreamvm-cli/tests/dream_custom_error_handler_diff.rs");
    for required in [
        "OTP 29.0.5",
        "dream_custom_error_handler_dispatches_on_missing_targets_like_otp",
        "R0={custom_eh_called,custom_target,available,[7]}",
        "L0=false",
        "{custom_eh_called,really_undefined_module_xyz,foo,[1,2]}",
        "{custom_eh_called,lists,nonexistent,[1,2]}",
        "R5=exact_target_undef",
        "L5=true",
        "R3={error,undef}",
        "R4={error,undef}",
    ] {
        assert!(
            custom.contains(required),
            "custom-handler oracle lost {required}"
        );
    }
    assert!(
        include_bytes!("../../dreamvm-cli/tests/fixtures/custom_error_handler/custom_eh.beam")
            .starts_with(b"FOR1")
    );
    assert!(
        include_bytes!("../../dreamvm-cli/tests/fixtures/custom_error_handler/custom_target.beam")
            .starts_with(b"FOR1")
    );
    assert!(
        include_bytes!("../../dreamvm-cli/tests/fixtures/custom_error_handler/missing_eh.beam")
            .starts_with(b"FOR1")
    );

    let autoload = include_str!("autoload_code_path.rs");
    for required in [
        "external_fun_tail_miss_preserves_custom_error_handler_tail_position",
        "external_fun_tail_miss_preserves_module_handler_tail_position",
        "{true, false, true}",
        "d1b_tail_custom_handler",
        "'$handle_undefined_function'",
    ] {
        assert!(
            autoload.contains(required),
            "tail-handler execution oracle lost {required}"
        );
    }

    let external = include_str!("../../dreamvm-cli/tests/dream_external_fun_undef_diff.rs");
    for required in [
        "pinned OTP 29",
        "dream_external_fun_misses_match_otp",
        "'$handle_undefined_function'/2",
        "no_function",
        "no_module",
        "private",
        "handler",
        "tail_frame -> {undef,[{lists,'__info__',[[a,b]]},{dream_extfun_probe,frame_probe,1},{dream_extfun_probe,main,0}]}",
        "nontail_frame-> {undef,[{lists,'__info__',[[a,b]]},{dream_extfun_probe,nontail_probe,2},{dream_extfun_probe,frame_probe,1},{dream_extfun_probe,main,0}]}",
    ] {
        assert!(
            external.contains(required),
            "external-fun oracle lost {required}"
        );
    }

    let frames = include_str!("../../dreamvm-cli/tests/dream_escript_run.rs");
    for required in [
        "dream_escript_undef_stacktrace_matches_otp",
        "mise OTP 29.0.5",
        "{nomod,nofun,[],[]}",
        "{lists,nonexistent,[1,2],[]}",
        "!otp.stdout.contains(\"{tu,tcaller\")",
        "!otp.stdout.contains(\"{tu,apply2_tcaller\")",
        "!otp.stdout.contains(\"{tu,apply3_tcaller\")",
        "otp.stdout.contains(\"{tu,ncaller,0,\")",
        "otp.stdout.contains(\"{tu,apply2_ncaller,2,\")",
        "otp.stdout.contains(\"{tu,apply3_ncaller,2,\")",
    ] {
        assert!(
            frames.contains(required),
            "undef frame oracle lost {required}"
        );
    }
}
