//! Structural guard for selected synchronous inline-apply containment.

use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/rust_source.rs"]
mod rust_source;

use rust_source::{item as rust_item, ordered};

fn source(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("guarded Rust source")
}

fn function_body<'a>(source: &'a str, signature: &str, next: &str) -> &'a str {
    source
        .split_once(signature)
        .unwrap_or_else(|| panic!("missing guarded function: {signature}"))
        .1
        .split_once(next)
        .unwrap_or_else(|| panic!("guarded function lost its local boundary: {signature}"))
        .0
}

#[test]
fn inline_apply_containment_is_exhaustive_and_holder_aware() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("interpreter remains below <workspace>/crates");
    let interp = source(manifest.join("src/lib.rs"));
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;
    let containment = function_body(
        production,
        "fn contain_inline_apply_control<P: SchedulingPolicy>(",
        "\n/// The `error:undef`",
    );

    assert!(
        !containment.contains("_ =>"),
        "every InterpError disposition must remain compiler-checked",
    );
    for exact_abort in [
        "abort_resident_operand(request)",
        "abort_resident_select_val(request)",
        "abort_resident_put_record(request)",
        "abort_resident_module_info(request)",
        "abort_resident_exception_materialization(request)",
        "abort_resident_stateless_bif(request)",
        "abort_resident_exception_unwind(request)",
    ] {
        assert!(
            containment.contains(exact_abort),
            "inline containment must retire the exact private request: {exact_abort}",
        );
    }
    for contained_owner in [
        "process.contain_inline_resident_exception();",
        "completion.contain_inline();",
        "process.contain_inline_callable_admission();",
        "process.contain_inline_module_activation_retry();",
        "process.contain_inline_yielding_state();",
        "process.contain_inline_park_hints();",
        "contain_inline_owned_drop(future);",
        "contain_inline_owned_drop(execution);",
        "contain_inline_owned_drop(cont);",
        "contain_inline_owned_drop(terminal);",
        "contain_inline_owned_drop(reason);",
    ] {
        assert!(
            containment.contains(contained_owner),
            "inline containment must retire each owned package: {contained_owner}",
        );
    }
    let rejected_await = function_body(
        production,
        "fn reject_legacy_mailbox_await(",
        "\n    /// `AwaitMailbox` tail-called with an EMPTY call stack",
    );
    assert!(rejected_await.contains("contain_inline_owned_drop(spec);"));
    assert!(containment.contains("ctx.finish_inline_lexical_semantic_instruction();"));
    assert!(containment.contains("panic!(\"inline dispatch reached a postcommit"));
    assert!(containment.contains("panic!(\"inline dispatch reached a post-resident"));

    assert!(
        !production.contains("fn apply_inline_fun("),
        "selected production must not retain the owning-term inline apply bridge",
    );

    let traits = source(root.join("crates/dreamvm-bif-traits/src/lib.rs"));
    assert!(
        !traits.contains("fn apply_inline_fun("),
        "the process trait must not expose a selected owning-term inline apply bridge",
    );
    let env = source(root.join("crates/dreamvm-bif-traits/src/env.rs"));
    let env_apply = function_body(
        &env,
        "    pub fn apply(&mut self, fun_term: &Term, args: &[Term])",
        "\n    // --- cross-process tier",
    );
    assert!(env_apply.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(env_apply.contains("self.proc.apply_fun("));
    assert!(env_apply.contains("#[cfg(feature = \"term-heap-kernel-migration\")]"));
    assert!(env_apply.contains("Err(Exception::system_limit_no_interner())"));

    let imports = source(root.join("crates/dreamvm-nif/src/imports.rs"));
    assert!(imports.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub trait InlineImportHost"
    ));
    assert!(imports.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub fn invoke_inline_and_decode"
    ));
    let messaging = source(root.join("crates/dreamvm-messaging/src/lib.rs"));
    assert!(
        messaging
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nmod env_import;")
    );
    assert!(messaging.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub use env_import::EnvImportHost;"
    ));

    let legacy_apply_offset = production
        .find("    fn apply_fun(\n")
        .expect("default synchronous apply implementation");
    let legacy_prefix = &production[legacy_apply_offset.saturating_sub(96)..legacy_apply_offset];
    assert!(
        legacy_prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
        "selected production must not compile the legacy synchronous BifProcess apply path",
    );
}

#[test]
fn inline_receive_and_lifecycle_preflight_before_mutation() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let interp = source(manifest.join("src/lib.rs"));
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;

    for (signature, next) in [
        ("    fn op_loop_rec(\n", "\n    /// loop_rec_end"),
        ("    fn op_wait(\n", "\n    /// Return true when"),
        (
            "    fn op_wait_timeout(\n",
            "\n    /// timeout -- receive-timeout expiry marker.",
        ),
    ] {
        let body = function_body(production, signature, next);
        let body_code = rust_source::code(body);
        let preflight = body_code
            .find("if self.inline_apply_active()")
            .expect("inline receive preflight");
        let first_signal_or_mailbox = body_code
            .find("drain_signals(")
            .or_else(|| body_code.find("peek_current_message("))
            .expect("receive signal or mailbox access");
        assert!(
            preflight < first_signal_or_mailbox,
            "inline receive must refuse before signal or mailbox mutation: {signature}",
        );
        assert!(body.contains("InterpError::InlineApplyContinuationRequired"));
    }

    let slot = function_body(
        production,
        "    fn run_slot<const JIT: bool>(",
        "\n    /// Dispatch one staged native apply-fun callback exactly once.",
    );
    assert!(slot.contains("if !inline_apply"));
    assert!(slot.contains("let deferred_message = deferred_message && !inline_apply;"));

    let hibernate = function_body(
        production,
        "    fn try_intercept_hibernate(\n",
        "\n    /// Stamp a faulting BIF / process-BIF exception's top stacktrace frame.",
    );
    assert!(hibernate.contains("if self.inline_apply_active()"));
    assert!(hibernate.contains("InterpError::InlineApplyContinuationRequired"));

    let runtime = rust_item(production, "fn try_intercept_runtime_bif(");
    ordered(
        runtime,
        &[
            "if self.inline_apply_active() && module_name == \"erlang\" && func_name == \"halt\"",
            "dispatch_runtime_bif(",
        ],
    );
}

#[test]
fn selected_higher_order_callbacks_have_no_synchronous_fallback() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let interp = source(manifest.join("src/lib.rs"));
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;

    for signature in [
        "    fn setup_closure_entry(\n",
        "    fn finish_ho_bif_step(\n",
        "    fn stamp_ho_bif_frame(\n",
    ] {
        for (offset, _) in production.match_indices(signature) {
            let prefix = &production[offset.saturating_sub(96)..offset];
            assert!(
                prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
                "legacy owning-term HO function must remain default-only: {signature}",
            );
        }
    }

    let funnel = function_body(
        production,
        "    fn dispatch_resolved_mfa_after_preflight(\n",
        "\n    #[cfg(feature = \"term-heap-kernel-migration\")]\n    #[allow(clippy::too_many_arguments)]",
    );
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
        let prefix = &funnel[offset.saturating_sub(96)..offset];
        assert!(
            prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected dispatch must bypass the legacy HO table: {branch}",
        );
    }
    assert!(funnel.contains(
        "Selected production falls through to the\n        // loaded OTP maps.beam body"
    ));

    for relative in [
        "../dreamvm-bif-lists/src/higher_order.rs",
        "../dreamvm-bif-maps/src/higher_order.rs",
        "../dreamvm-bif-ssl/src/tls.rs",
        "../dreamvm-ets/src/registry.rs",
    ] {
        let source = source(manifest.join(relative));
        assert!(
            source.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "legacy synchronous callback must remain default-only: {relative}",
        );
    }
}

#[test]
fn selected_make_fun_uses_the_resident_stateless_build_transaction() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("interpreter remains below <workspace>/crates");
    let interp = source(manifest.join("src/lib.rs"));
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;

    let opcode = function_body(
        production,
        "    fn op_make_fun3(\n",
        "\n    /// Classify one call-fun source",
    );
    let selected = opcode
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected make_fun3 branch")
        .1
        .split_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("default make_fun3 branch boundary")
        .0;
    assert!(selected.contains("ResidentMakeFun3Answer"));
    assert!(selected.contains("prepare_resident_make_fun3("));
    assert!(selected.contains("finish_resident_stateless_bif_replay()"));
    assert!(!selected.contains("Term::fun("));

    let admission = function_body(
        production,
        "    fn prepare_resident_make_fun3(\n",
        "\n    #[cfg(feature = \"term-heap-kernel-migration\")]\n    #[allow(clippy::too_many_arguments)]\n    fn prepare_resident_stateless_bif_x_prefix",
    );
    assert!(admission.contains("ResidentBifTarget::MakeFun3"));
    assert!(admission.contains("ResidentStatelessBifSite::Bif"));
    assert!(admission.contains("Label::NO_FAIL"));
    assert!(admission.contains("make_fun3 = Some(answer)"));

    let storage = source(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let builder = function_body(
        &storage,
        "    pub fn loaded_local_fun(\n",
        "\n    #[allow(clippy::too_many_arguments)]\n    fn stage_fun(",
    );
    assert!(builder.contains("arity > u32::from(u8::MAX)"));
    assert!(builder.contains("env.len() > usize::from(u8::MAX)"));
    assert!(builder.contains("self.stage_fun("));
    assert!(builder.contains("let function = self.atom(function)?;"));
    assert!(builder.contains("fun_label,"));
    assert!(builder.contains("new_uniq,"));
}

#[test]
fn selected_load_nif_does_not_compile_the_owning_term_callback_adapter() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let runtime = source(manifest.join("src/dispatch/runtime_code_loading.rs"));

    for declaration in [
        "struct RuntimeNifLoadProcess<'env, 'ctx>",
        "impl dreamvm_bif_traits::NifReferenceMint for RuntimeNifLoadProcess<'_, '_>",
        "impl dreamvm_bif_traits::NifExternalTermDecoder for RuntimeNifLoadProcess<'_, '_>",
        "impl dreamvm_bif_traits::NifLoadProcessEnv for RuntimeNifLoadProcess<'_, '_>",
    ] {
        let offset = runtime
            .find(declaration)
            .unwrap_or_else(|| panic!("missing guarded NIF load declaration: {declaration}"));
        let prefix = &runtime[offset.saturating_sub(96)..offset];
        assert!(
            prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected production must not compile the Term callback adapter: {declaration}",
        );
    }

    let callback_arm = runtime
        .find("ModuleNifLoadResult::Started(attempt) =>")
        .expect("default module NIF callback arm");
    let callback_prefix = &runtime[callback_arm.saturating_sub(96)..callback_arm];
    assert!(callback_prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));

    let selected_arm = runtime
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n                    ModuleNifLoadResult::Started(_)")
        .expect("selected unreachable Started arm")
        .1
        .split_once("other => module_nif_load_response")
        .expect("module NIF lifecycle fallback")
        .0;
    assert!(selected_arm.contains("unreachable!("));
    assert!(!selected_arm.contains("load_callback"));
    assert!(!selected_arm.contains("RuntimeNifLoadProcess"));
}

#[test]
fn selected_load_nif_intercepts_before_the_unconditional_static_stub() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let interp = source(manifest.join("src/lib.rs"));
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;
    let runtime = function_body(
        production,
        "    fn try_intercept_runtime_bif(\n",
        "\n    /// Try the `erlang:hibernate",
    );
    let selected = runtime
        .split_once(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erlang\" && func_name == \"load_nif\" && arity == 2",
        )
        .expect("selected load_nif intercept")
        .1
        .split_once(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n        if module_name == \"erts_internal\" && func_name == \"erase_persistent_terms\"",
        )
        .expect("selected load_nif local boundary")
        .0;

    for required in [
        "if !site.is_direct()",
        "ResidentLoadNifErrorDetail::Text(",
        "decode_selected_charlist(terms, self.process.x_regs[0])",
        "request_bif_badarg_materialization(\"erlang\", \"load_nif\", 2)",
        "dispatch::runtime_code_loading::nif_basename(&path)",
        "FakeLoad::AlreadyLoaded",
        "FakeLoad::Reload",
        "erly_symbols::Atom::known(\"load_failed\")",
        "ResidentLoadNifErrorDetail::Text(format!(",
        "prepare_selected_compatibility_build(",
        "finish_resident_stateless_bif_replay()",
    ] {
        assert!(
            selected.contains(required),
            "selected load_nif must retain its typed route step: {required}",
        );
    }
    assert!(!selected.contains("dispatch_code_loading_bif("));
    assert!(selected.contains(".begin_module_nif_load(self.cur_module.activated_module())"));
    for lifecycle in [
        "ModuleNifLoadResult::Started(attempt)",
        "ModuleNifLoadResult::ActivationReserved(retry)",
        "ModuleNifLoadResult::Reload",
        "ModuleNifLoadResult::Upgrade",
        "ModuleNifLoadResult::OldCode",
        "ModuleNifLoadResult::UnknownGeneration",
        "ModuleNifLoadResult::NotIntercepted",
        "ModuleNifLoadResult::UnsupportedEmptyRegistration",
    ] {
        assert!(
            selected.contains(lifecycle),
            "selected load_nif lost its code-server lifecycle arm: {lifecycle}"
        );
    }
    ordered(
        selected,
        &[
            ".begin_module_nif_load(self.cur_module.activated_module())",
            "ModuleNifLoadResult::Started(attempt)",
            "ModuleNifLoadResult::ActivationReserved(retry)",
            "self.process.park_module_activation_retry(",
            "self.save_dispatch_module();",
        ],
    );

    let funnel = function_body(
        production,
        "    fn dispatch_resolved_mfa_after_preflight(\n",
        "\n    fn static_bif_preempts_intercepts(",
    );
    let intercept_chain = funnel
        .find("self.run_intercept_chain(")
        .expect("ordered intercept chain remains in the shared MFA funnel");
    assert!(
        funnel[intercept_chain..].contains("self.dispatch_static_bif_call("),
        "selected load_nif must preempt the unconditional off-slot BIF stub",
    );
    let chain = function_body(
        production,
        "    fn run_intercept_chain(\n",
        "\n    fn dispatch_resolved_mfa(",
    );
    assert!(chain.contains("self.try_intercept_runtime_bif("));
}
