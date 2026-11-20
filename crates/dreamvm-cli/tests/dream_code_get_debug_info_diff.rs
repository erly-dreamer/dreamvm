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
//! Without `+D` (the default), pinned OTP reports `erl_debugger:supported() ==
//! false`, raises `undef` from every other `erl_debugger` BIF
//! (`BIF_UNDEF_IF_NO_DEBUGGER_SUPPORT` in `erts/emulator/beam/erl_debugger.c`),
//! and answers `code:get_debug_info/1` with `none` (no debug table) or `[]` (a
//! debug table whose items are only recorded with debugger support). DREAM
//! supports exactly that configuration and the first test compares it live.
//! The `+D` cases (listing the debug info, toggling instrumentation, enabling
//! support at run time) are a planned capability and stay known-red.

mod support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_debug_info_probe).
-export([unsupported/0, enabled/0, late_enable/0]).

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
    {module, factorial} = code:ensure_loaded(factorial),
    {module, debug_line_target} = code:ensure_loaded(debug_line_target),
    line("absent", guarded(fun() -> code:get_debug_info(nonexistent_mod_xyzzy) end)),
    line("non_atom", guarded(fun() -> code:get_debug_info(42) end)),
    line("no_debug_info", code:get_debug_info(factorial)),
    line("preloaded", code:get_debug_info(erlang)).

%% Without `+D` (debugger support off) every `erl_debugger` BIF but `supported/0`
%% raises `undef` and a module with a debug table reports `[]`.
unsupported() ->
    common(),
    line("supported", erl_debugger:supported()),
    line("debug_line", code:get_debug_info(debug_line_target)),
    line("instrumentations", guarded(fun() -> erl_debugger:instrumentations() end)),
    line("toggle", guarded(fun() -> erl_debugger:toggle_instrumentations(#{line_breakpoint => true}) end)),
    line("register", guarded(fun() -> erl_debugger:register(self()) end)),
    line("unregister", guarded(fun() -> erl_debugger:unregister(self(), 1) end)),
    line("whereis", guarded(fun() -> erl_debugger:whereis() end)),
    line("breakpoint", guarded(fun() -> erl_debugger:breakpoint(debug_line_target, 5, true) end)),
    line("breakpoints_1", guarded(fun() -> erl_debugger:breakpoints(debug_line_target) end)),
    line("breakpoints_3", guarded(fun() -> erl_debugger:breakpoints(debug_line_target, run, 0) end)),
    line("stack_frames", guarded(fun() -> erl_debugger:stack_frames(self(), 0) end)),
    line("peek_stack_frame_slot", guarded(fun() -> erl_debugger:peek_stack_frame_slot(self(), 0, 0, 0) end)),
    line("xregs_count", guarded(fun() -> erl_debugger:xregs_count(self()) end)),
    line("peek_xreg", guarded(fun() -> erl_debugger:peek_xreg(self(), 0, 0) end)),
    halt(0).

%% Planned capability: started with `+D`.
enabled() ->
    _ = erts_debug:set_internal_state(available_internal_state, true),
    common(),
    line("debugger_support", erts_debug:get_internal_state(debugger_support)),
    line("supported", erl_debugger:supported()),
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

%% Planned capability: enabling debugger support at run time.
late_enable() ->
    _ = erts_debug:set_internal_state(available_internal_state, true),
    common(),
    line("debugger_support", erts_debug:get_internal_state(debugger_support)),
    line("enable_support", erts_debug:set_internal_state(debugger_support, true)),
    line("support_after_enable", erts_debug:get_internal_state(debugger_support)),
    line("supported", erl_debugger:supported()),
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
fn debug_info_without_debugger_support_matches_pinned_otp() {
    compare("debug info without +D", &[], "unsupported");
}

#[test]
#[ignore = "PLANNED CAPABILITY: debugger support (+D): code:get_debug_info/1 listing and erl_debugger instrumentation toggles"]
fn planned_debugger_support_debug_info_matches_pinned_otp() {
    compare("debug info with +D", &["+D"], "enabled");
}

#[test]
#[ignore = "PLANNED CAPABILITY: enabling debugger support at run time through erts_debug:set_internal_state(debugger_support, true)"]
fn planned_late_debugger_enable_matches_pinned_otp() {
    compare("late debugger enable", &[], "late_enable");
}
