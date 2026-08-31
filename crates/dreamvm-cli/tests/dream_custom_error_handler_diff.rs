//! Differential test for `process_flag(error_handler, Module)` dispatch to a
//! CUSTOM (non-default) handler when the target M:F/A does not resolve.
//!
//! OTP's `call_error_handler` (`erts/emulator/beam/beam_common.c`) ALWAYS
//! calls `<ErrorHandlerModule>:undefined_function(Mod, Fun, Args)` when a
//! call resolves to nothing dispatchable -- whether the target MODULE is
//! missing entirely, or the module is loaded but the function/arity is not
//! exported. The default `error_handler` module's own body is what runs
//! `code:ensure_loaded/1` and retries the call; a custom handler (installed
//! via `erlang:process_flag(error_handler, Module)`) is free to do anything
//! and its return value becomes the original call's result.
//!
//! This is the primitive Elixir's `Kernel.ErrorHandler` (installed by
//! `Kernel.ParallelCompiler` on every compiler worker process, to coordinate
//! forward references between files compiling in parallel) depends on: see
//! `docs/process/backlog.md` "Process model + signals" / item 39.
//!
//! Pre-fix, DREAM's cross-module dispatch (`op_call_ext` in
//! `dreamvm-interp`) only consulted `process_flag(error_handler, M)` for the
//! "module IS loaded but function/arity missing" case. When the target
//! MODULE itself could not be found on the code path, the D1b autoload hook
//! (`signal_autoload`) raised `undef` directly, never giving a custom
//! handler a chance -- exactly the case a real Kernel.ErrorHandler exists to
//! intercept. This test drives that missing-module case directly against a
//! custom handler module (`custom_eh.beam`, `tests/fixtures/
//! custom_error_handler/custom_eh.erl`, compiled with the `mise.toml`-pinned
//! OTP 29.0.5) and confirms DREAM byte-matches OTP.

mod support;

use std::path::PathBuf;

use support::{
    normalize_escript_module_names, otp_root, run_dream_escript, run_otp_escript, tempdir,
};

fn fixture_dir() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("custom_error_handler")
}

const PROBE_SRC: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main([Dir]) ->\n\
    \x20   code:add_patha(Dir),\n\
    \x20   {module, custom_eh} = code:ensure_loaded(custom_eh),\n\
    \x20   process_flag(error_handler, custom_eh),\n\
    \x20   R1 = (try really_undefined_module_xyz:foo(1,2) catch C1:E1 -> {C1,E1} end),\n\
    \x20   io:format(\"R1=~p~n\", [R1]),\n\
    \x20   R2 = (try lists:nonexistent(1,2) catch C2:E2 -> {C2,E2} end),\n\
    \x20   io:format(\"R2=~p~n\", [R2]),\n\
    \x20   process_flag(error_handler, error_handler),\n\
    \x20   R3 = (try really_undefined_module_xyz:foo(1,2) catch C3:E3 -> {C3,E3} end),\n\
    \x20   io:format(\"R3=~p~n\", [R3]),\n\
    \x20   R4 = (try lists:nonexistent(1,2) catch C4:E4 -> {C4,E4} end),\n\
    \x20   io:format(\"R4=~p~n\", [R4]),\n\
    \x20   halt(0).\n";

#[test]
fn dream_custom_error_handler_dispatches_on_missing_targets_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let fixture = fixture_dir();
    assert!(
        fixture.join("custom_eh.beam").is_file(),
        "missing fixture custom_eh.beam at {fixture:?}"
    );

    let dir = tempdir("custom-eh-test");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE_SRC).expect("write probe escript");
    let fixture_arg = fixture.to_string_lossy().into_owned();

    let otp = run_otp_escript(&otp_root, &script, &[&fixture_arg]);
    let dream = run_dream_escript(&otp_root, &script, &[&fixture_arg]);

    // Bindings-aware compare: escript's own compiled module name embeds a
    // non-deterministic pid/random suffix that differs between the OTP and
    // DREAM run of the SAME source, so a raw diff would spuriously fail on
    // that alone. Normalizing it lets the assertion compare the CONTENT
    // (the {custom_eh_called, ...} shape / undef raise) byte-for-byte.
    let otp_norm = normalize_escript_module_names(&otp);
    let dream_norm = normalize_escript_module_names(&dream);

    // Oracle sanity: a CUSTOM error_handler intercepts both an absent module
    // and a loaded module's absent export, and its return value becomes the
    // call's result. Resetting to the default handler restores the ordinary
    // `undef` raise.
    assert!(
        otp_norm.contains("R1={custom_eh_called,really_undefined_module_xyz,foo,[1,2]}"),
        "OTP oracle drifted: custom error_handler dispatch on a missing module\n\
         OTP output:\n{otp}"
    );
    assert!(
        otp_norm.contains("R2={custom_eh_called,lists,nonexistent,[1,2]}"),
        "OTP oracle drifted: custom error_handler dispatch on a missing export\n\
         OTP output:\n{otp}"
    );
    assert!(
        otp_norm.contains("R3={error,undef}") && otp_norm.contains("R4={error,undef}"),
        "OTP oracle drifted: default error_handler must still raise undef\n\
         OTP output:\n{otp}"
    );

    assert_eq!(
        dream_norm, otp_norm,
        "DREAM's custom error_handler dispatch on missing targets does not byte-match \
         OTP (modulo the escript compiler's non-deterministic module-name suffix).\n\
         DREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
}
