%% Differential probe: the 2-arg `raise` instruction OTP emits at a
%% `try ... after ... end` handler (`{bif,raise,...,[Trace,Value],_}`,
%% opcode `i_raise`) must RE-RAISE THE IN-FLIGHT EXCEPTION'S CLASS, not the
%% atom that happens to sit in X[0]. When the `after` block does real work
%% (a `send`, not a trivial `ok`), the compiler reuses X[0] as a scratch
%% register for the `after` body, clobbering the class atom that `try_case`
%% parked there. OTP's `i_raise` recovers the class from the in-flight
%% exception (`erts_sanitize_freason`, `beam_common.c:1089`), NOT from X[0].
%%
%% A VM that reads the (clobbered) X[0] mis-classifies an `exit` or `throw`
%% re-raise as `error`, which turns the error-class exit-reason shape
%% `{Reason, Stacktrace}` loose -- exactly the corruption that turned
%% `gen_server`'s `{stop, normal, Reply, State}` exit into a spurious
%% `{normal, Stacktrace}` crash + linked-caller kill.
%%
%% OTP 29.0.1 oracle (verified live, `erlc` + `escript`):
%%   exit_normal/0    -> {exit, normal}
%%   exit_reason/0    -> {exit, my_reason}
%%   throw_reason/0   -> {throw, my_thrown}
%%   error_reason/0   -> {error, my_error}
-module(try_after_reraise_class).
-export([
    exit_normal/0,
    exit_reason/0,
    throw_reason/0,
    error_reason/0,
    nested_try/1,
    nested_try_shallow_control/0,
    repeat_nested_try/2,
    stacktrace_capture_fixed_work/2,
    stacktrace_capture_worker/5,
    stacktrace_capture_chain/3,
    stacktrace_capture_chain_alternate/3
]).

-define(STACKTRACE_CAPTURE_REPEATS, 1024).

%% Each variant runs `raise_X/0` inside a `try ... after Side end` whose
%% `after` body has a real side effect (a self-send), forcing the compiler
%% to clobber X[0] before the re-raise, then catches the propagated
%% exception and reports its {Class, Reason}.

exit_normal() ->
    catch_class(fun raise_exit_normal/0).

exit_reason() ->
    catch_class(fun raise_exit_reason/0).

throw_reason() ->
    catch_class(fun raise_throw/0).

error_reason() ->
    catch_class(fun raise_error/0).

%% Each recursive call retains its try continuation while the child runs.
%% Normal return then removes one continuation before the parent returns,
%% producing the deep catch-stack return path used by the interpreter fixture.
nested_try(Depth) ->
    nested_try(Depth, 0).

nested_try(0, Count) ->
    Count;
nested_try(Depth, Count) when Depth > 0 ->
    try nested_try(Depth - 1, Count + 1) of
        Result -> Result
    catch
        Class:Reason -> {caught, Class, Reason}
    end.

%% Small same-bytecode control for the nested-try normal-return path.
nested_try_shallow_control() ->
    nested_try(1).

%% Keep a tail-recursive consumer for repeated real-BEAM execution without
%% turning the fixture into a synthetic interpreter-algorithm benchmark. The
%% returned requested count is observable only after every iteration reaches
%% the zero-count clause.
repeat_nested_try(Count, Depth) when Count >= 0 ->
    repeat_nested_try(Count, Count, Depth).

repeat_nested_try(Requested, 0, Depth) ->
    {done, Depth, Requested};
repeat_nested_try(Requested, Remaining, Depth) when Remaining > 0 ->
    Depth = nested_try(Depth),
    repeat_nested_try(Requested, Remaining - 1, Depth).

%% Fixed real-BEAM consumer for the private interpreter stacktrace-cap peer.
%% A child worker keeps the captured trace independent of its Harness/escript
%% caller frames; each row performs the same number of locally caught BIF
%% failures while retaining the selected non-tail caller chain.
stacktrace_capture_fixed_work(Row, BadArg) ->
    {ChainDepth, BacktraceDepth} = stacktrace_capture_row(Row),
    Previous = erlang:system_flag(backtrace_depth, BacktraceDepth),
    try
        {Pid, Monitor} = spawn_monitor(
            ?MODULE,
            stacktrace_capture_worker,
            [self(), Row, ChainDepth, BacktraceDepth, BadArg]
        ),
        receive
            {f19_stacktrace_capture_result, Pid, Result} ->
                erlang:demonitor(Monitor, [flush]),
                Result;
            {'DOWN', Monitor, process, Pid, Reason} ->
                erlang:error({f19_stacktrace_capture_worker_failed, Reason})
        after 120000 ->
            exit(Pid, kill),
            receive
                {'DOWN', Monitor, process, Pid, _} -> ok
            after 5000 -> ok
            end,
            erlang:error(f19_stacktrace_capture_timeout)
        end
    after
        erlang:system_flag(backtrace_depth, Previous)
    end.

stacktrace_capture_row(deep_default) ->
    {256, 8};
stacktrace_capture_row(deep_cap_one) ->
    {256, 1};
stacktrace_capture_row(full_depth) ->
    {32, 64};
stacktrace_capture_row(shallow_default) ->
    {1, 8}.

stacktrace_capture_worker(Parent, Row, ChainDepth, BacktraceDepth, BadArg) ->
    {badarg, Completed, Sample} = stacktrace_capture_chain(
        ChainDepth,
        BadArg,
        ?STACKTRACE_CAPTURE_REPEATS
    ),
    SampleFrames = length(Sample),
    true = SampleFrames > 0,
    true = SampleFrames =< BacktraceDepth,
    ok = stacktrace_capture_check_row(Row, ChainDepth, BacktraceDepth, SampleFrames),
    SampleEtf = term_to_binary(Sample),
    Parent ! {
        f19_stacktrace_capture_result,
        self(),
        {
            f19_stacktrace_capture,
            Row,
            ChainDepth,
            BacktraceDepth,
            ?STACKTRACE_CAPTURE_REPEATS,
            Completed,
            SampleFrames,
            SampleEtf
        }
    }.

stacktrace_capture_check_row(deep_default, 256, 8, 8) ->
    ok;
stacktrace_capture_check_row(deep_cap_one, 256, 1, 1) ->
    ok;
stacktrace_capture_check_row(full_depth, ChainDepth, 64, SampleFrames)
  when ChainDepth =:= 32, SampleFrames > ChainDepth ->
    ok;
stacktrace_capture_check_row(shallow_default, 1, 8, SampleFrames)
  when SampleFrames < 8 ->
    ok.

stacktrace_capture_leaf(_BadArg, 0, Completed, Sample) ->
    {badarg, Completed, Sample};
stacktrace_capture_leaf(BadArg, Remaining, Completed, Sample) ->
    try erlang:abs(BadArg) of
        _ -> erlang:error(f19_abs_unexpectedly_succeeded)
    catch
        error:badarg:Stack ->
            [{erlang, abs, [BadArg], _} | _] = Stack,
            FirstSample = case Sample of
                undefined -> Stack;
                _ -> Sample
            end,
            stacktrace_capture_leaf(
                BadArg,
                Remaining - 1,
                Completed + 1,
                FirstSample
            )
    end.

%% Alternate two remote callsites and match the child's result after each call.
%% This retains a non-tail frame at every level and gives OTP distinct adjacent
%% continuation pointers, which its stacktrace builder otherwise coalesces.
stacktrace_capture_chain(0, BadArg, Repeats) ->
    stacktrace_capture_leaf(BadArg, Repeats, 0, undefined);
stacktrace_capture_chain(Depth, BadArg, Repeats) when Depth > 0 ->
    Result = ?MODULE:stacktrace_capture_chain_alternate(Depth - 1, BadArg, Repeats),
    {badarg, _, _} = Result,
    Result.

stacktrace_capture_chain_alternate(0, BadArg, Repeats) ->
    stacktrace_capture_leaf(BadArg, Repeats, 0, undefined);
stacktrace_capture_chain_alternate(Depth, BadArg, Repeats) when Depth > 0 ->
    Result = ?MODULE:stacktrace_capture_chain(Depth - 1, BadArg, Repeats),
    {badarg, _, _} = Result,
    Result.

catch_class(Fun) ->
    try guard(Fun)
    catch Class:Reason -> {Class, Reason}
    end.

%% `try ... after Side end` with a non-trivial `after` body. The called
%% `Fun()` raises; the `after` self-send clobbers X[0]; the re-raise must
%% preserve the original class.
guard(Fun) ->
    try Fun()
    after
        self() ! after_ran
    end.

raise_exit_normal() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(exit, normal, ST).

raise_exit_reason() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(exit, my_reason, ST).

raise_throw() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(throw, my_thrown, ST).

raise_error() ->
    ST = element(2, erlang:process_info(self(), current_stacktrace)),
    erlang:raise(error, my_error, ST).
