//! Structural guard for selected synchronous inline-apply containment.

use std::fs;
use std::path::{Path, PathBuf};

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

    let selected_apply = function_body(
        production,
        "fn apply_inline_fun(",
        "\n    fn apply_fun_requested_halt",
    );
    assert!(selected_apply.contains("ctx.with_inline_apply("));
    assert!(selected_apply.contains("catch_unwind"));
    assert!(
        selected_apply.contains("self.apply_fun_depth = self.apply_fun_depth.saturating_sub(1)")
    );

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
        let preflight = body
            .find("if self.inline_apply_active()")
            .expect("inline receive preflight");
        let first_signal_or_mailbox = body
            .find("drain_signals(")
            .or_else(|| body.find("peek_current_message("))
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

    let runtime = function_body(
        production,
        "    fn try_intercept_runtime_bif(\n",
        "\n    /// Try the `erlang:hibernate",
    );
    let halt_preflight = runtime
        .find("if self.inline_apply_active() && module_name == \"erlang\" && func_name == \"halt\"")
        .expect("inline halt preflight");
    let halt_mutation = runtime
        .find("dispatch_runtime_bif(")
        .expect("halt dispatch remains in the runtime intercept");
    assert!(halt_preflight < halt_mutation);
}

#[test]
fn selected_higher_order_callbacks_have_no_synchronous_fallback() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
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
        assert!(
            source.contains("selected") && source.contains("ApplyFunCall continuation"),
            "selected callback must use the scheduler continuation: {relative}",
        );
    }
}
