//! Differential contract for `erlang:garbage_collect/1` on a parked process.
//!
//! OTP implements `/1` in the preloaded `erlang` module as a synchronous
//! wrapper over `garbage_collect(Pid, [])`. The `/2` body queues a system task
//! and waits for `{garbage_collect, Ref, Result}`. It is not an ERTS BIF.
//!
//! This distinction matters in DREAM: a native `/1` intercept used to set the
//! target's deferred-GC flag and return `true` immediately. A target parked in
//! `receive` might never reach the slot boundary that consumed the flag. The
//! probe below checks that `/1` is an exported, non-builtin preloaded wrapper
//! and that its target collection is reflected in VM accounting before the
//! call returns. The export row also guards native BIFs, an ordinary loaded
//! module, and missing functions and modules.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript, tempfile};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    io:format("exports|~p~n", [{
        erlang:function_exported(erlang, garbage_collect, 1),
        erlang:is_builtin(erlang, garbage_collect, 1),
        erlang:function_exported(erlang, dream_missing_function, 0),
        erlang:function_exported(dream_missing_module, run, 0),
        erlang:function_exported(erlang, phash2, 1),
        erlang:function_exported(?MODULE, main, 1)
    }]),
    Parent = self(),
    Target = spawn(fun() ->
        %% Keep enough live data to make this a real target-owned collection,
        %% then park before the parent issues the request.
        Live = lists:seq(1, 10000),
        Parent ! {ready, self()},
        receive stop -> length(Live) end
    end),
    receive {ready, Target} -> ok end,
    {Before, _, _} = erlang:statistics(garbage_collection),
    Result = erlang:garbage_collect(Target),
    {After, _, _} = erlang:statistics(garbage_collection),
    io:format("remote_gc|~p~n", [{Result, After > Before}]),
    Target ! stop,
    {Dead, Monitor} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Monitor, process, Dead, _} -> ok end,
    io:format("dead_gc|~p~n", [erlang:garbage_collect(Dead)]).
"#;

#[test]
fn remote_gc_waits_for_the_parked_targets_collection_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = tempfile("remote-gc", ".escript", PROBE);

    let otp_output = run_otp_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_output);
    assert_eq!(
        otp,
        [
            "exports|{true,false,false,false,true,true}",
            "remote_gc|{true,true}",
            "dead_gc|false",
        ],
        "unexpected pinned-OTP contract:\n{otp_output}"
    );

    let dream_output = run_dream_escript(&otp_root, &script, &[]);
    let dream = result_lines(&dream_output);
    assert_eq!(
        dream, otp,
        "DREAM erlang:garbage_collect/1 diverged from pinned OTP.\n\
         --- OTP ---\n{otp_output}\
         --- DREAM ---\n{dream_output}"
    );
}
