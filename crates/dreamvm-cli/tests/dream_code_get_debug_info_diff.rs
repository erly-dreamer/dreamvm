//! Differential: `code:get_debug_info/1`, `erl_debugger:instrumentations/0`,
//! `erl_debugger:toggle_instrumentations/1` and the `debugger_support` internal
//! state, DREAM vs pinned OTP 29.
//!
//! The committed `debug_line_compiled` fixture carries `+beam_debug_info`
//! line markers. One probe runs with `+D` (debugger support on): it lists the
//! debug info, toggles line-breakpoint instrumentation off and on, reloads the
//! module after each toggle, and checks the argument errors. A second run
//! without `+D` checks the disabled answers and the late
//! `erts_debug:set_internal_state(debugger_support, true)` path.
//!
//! KNOWN-RED: `code:get_debug_info/1`, the `erl_debugger` module and the
//! `debugger_support` internal state are not implemented on the core runtime.
//! Remove the `ignore`s when the debugger surface is re-hosted (see
//! docs/process/backlog.md).

mod support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_debug_info_probe).
-export([enabled/0, disabled/0]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

guarded(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.

reload(Module) ->
    _ = code:purge(Module),
    _ = code:delete(Module),
    _ = code:purge(Module),
    File = filename:join(filename:dirname(code:which(?MODULE)), atom_to_list(Module) ++ ".beam"),
    {ok, Bin} = file:read_file(File),
    {module, Module} = code:load_binary(Module, File, Bin),
    ok.

common() ->
    _ = erts_debug:set_internal_state(available_internal_state, true),
    {module, factorial} = code:ensure_loaded(factorial),
    {module, debug_line_target} = code:ensure_loaded(debug_line_target),
    line("absent", guarded(fun() -> code:get_debug_info(nonexistent_mod_xyzzy) end)),
    line("non_atom", guarded(fun() -> code:get_debug_info(42) end)),
    line("no_debug_info", code:get_debug_info(factorial)),
    line("debugger_support", erts_debug:get_internal_state(debugger_support)).

enabled() ->
    common(),
    line("debug_line", code:get_debug_info(debug_line_target)),
    line("instrumentations", erl_debugger:instrumentations()),
    line("toggle_off", erl_debugger:toggle_instrumentations(#{line_breakpoint => false})),
    line("instrumentations_off", erl_debugger:instrumentations()),
    ok = reload(debug_line_target),
    line("debug_line_after_toggle", code:get_debug_info(debug_line_target)),
    line("toggle_on", erl_debugger:toggle_instrumentations(#{line_breakpoint => true})),
    line("instrumentations_on", erl_debugger:instrumentations()),
    ok = reload(debug_line_target),
    line("debug_line_after_reenable", code:get_debug_info(debug_line_target)),
    line("toggle_bad_key", guarded(fun() -> erl_debugger:toggle_instrumentations(#{nope => true}) end)),
    line("toggle_bad_value", guarded(fun() -> erl_debugger:toggle_instrumentations(#{line_breakpoint => perhaps}) end)),
    line("toggle_not_map", guarded(fun() -> erl_debugger:toggle_instrumentations(not_a_map) end)),
    halt(0).

disabled() ->
    common(),
    line("debug_line", code:get_debug_info(debug_line_target)),
    line("instrumentations", guarded(fun() -> erl_debugger:instrumentations() end)),
    line("toggle", guarded(fun() -> erl_debugger:toggle_instrumentations(#{line_breakpoint => true}) end)),
    line("enable_support", erts_debug:set_internal_state(debugger_support, true)),
    line("support_after_enable", erts_debug:get_internal_state(debugger_support)),
    line("instrumentations_late", guarded(fun() -> erl_debugger:instrumentations() end)),
    line("disable_support", erts_debug:set_internal_state(debugger_support, false)),
    line("support_after_disable", erts_debug:get_internal_state(debugger_support)),
    halt(0).
"#;

fn compare(label: &str, vm_args: &[&str], entry: &str) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("code-get-debug-info");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_debug_info_probe", PROBE_SRC)],
    );
    for (fixture, module) in [
        ("factorial", "factorial"),
        ("debug_line_compiled", "debug_line_target"),
    ] {
        std::fs::write(
            code_dir.join(format!("{module}.beam")),
            dreamvm_test_fixtures::fixture_bytes(fixture),
        )
        .expect("stage fixture");
    }
    support::assert_erl_eval_matches_otp(
        label,
        &otp_root,
        &code_dir,
        vm_args,
        &format!("dream_debug_info_probe:{entry}()."),
        &[],
        8,
    );
}

#[test]
#[ignore = "KNOWN-RED: code:get_debug_info/1 and erl_debugger instrumentation are not implemented on the core runtime"]
fn debug_info_with_debugger_support_matches_pinned_otp() {
    compare("debug info with +D", &["+D"], "enabled");
}

#[test]
#[ignore = "KNOWN-RED: code:get_debug_info/1 and the debugger_support internal state are not implemented on the core runtime"]
fn debug_info_without_debugger_support_matches_pinned_otp() {
    compare("debug info without +D", &[], "disabled");
}
