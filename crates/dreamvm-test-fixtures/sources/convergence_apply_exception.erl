%% Pinned-OTP reference for the "Exception and panic" semantics under the
%% process contract in docs/design/process/rust-beam-process-convergence.md.
%%
%% ADR 0045 requires that an exception raised by an applied target reaches the
%% APPLYING process's exception edge -- one lifecycle terminal, one stack. The
%% decisive observation is not the class/reason pair (a transient helper can
%% forward those); it is that the caller's own frame is present in the
%% stacktrace, which is only true when the raise unwound the caller's stack.
%%
%% Determinism rules for the returned term, so a DREAM/OTP differential
%% compares semantics rather than representation:
%%   - stacktraces are normalised to {Module, Function, Arity} triples;
%%     location metadata is dropped and argument lists are reduced to their
%%     length;
%%   - a reason carrying a fun term (badarity) is reduced to arities, because
%%     a fun encodes a creator pid and a module uniq that differ per VM.
%%
%% OTP 29.0.5 authority:
%%   erts/emulator/beam/beam_common.c   handle_error / build_stacktrace
%%   erts/emulator/beam/erl_bif_op.c    apply/2,3 raise `badarg` on a
%%     malformed MFA and `undef` on a missing target
%%   erts/emulator/beam/beam_emu.c      i_apply_fun / badfun / badarity
-module(convergence_apply_exception).
-export([run/0, raise_error/0, raise_throw/0, raise_exit/0, ok_target/0, dynamic_raise_frame/1]).

run() ->
    Mod = ?MODULE,
    {
        %% (1) Each exception class crosses the apply boundary unchanged and
        %% lands in the CALLER's try, with the caller's frame on the stack.
        {error_via_apply, caught(fun() -> apply(Mod, raise_error, []) end)},
        {throw_via_apply, caught(fun() -> apply(Mod, raise_throw, []) end)},
        {exit_via_apply, caught(fun() -> apply(Mod, raise_exit, []) end)},

        %% (2) The same through a local fun and an external fun.
        {error_via_local_fun, caught(fun() -> (fun() -> error(from_local_fun) end)() end)},
        {error_via_external_fun, caught(fun() -> (fun Mod:raise_error/0)() end)},

        %% (3) `catch` (the one-word form) reports the OTP {'EXIT', Reason}
        %% shape for a non-throw class and the bare value for a throw.
        {catch_error_shape, catch_shape(fun() -> apply(Mod, raise_error, []) end)},
        {catch_throw_shape, catch_shape(fun() -> apply(Mod, raise_throw, []) end)},
        {catch_exit_shape, catch_shape(fun() -> apply(Mod, raise_exit, []) end)},

        %% (4) Structural apply failures.
        {undef_missing_function, caught(fun() -> apply(Mod, no_such_function, []) end)},
        {undef_missing_module, caught(fun() -> apply(no_such_module_9f3a, f, []) end)},
        {badarity_fun, caught(fun() -> apply(fun(_A) -> ok end, []) end)},
        {badfun_not_a_fun, caught(fun() -> apply(not_a_fun, []) end)},
        {badarg_bad_mfa, caught(fun() -> apply(Mod, "not_an_atom", []) end)},

        %% (5) erlang:raise/3 re-raises a captured class/reason/stacktrace
        %% verbatim; the re-raiser does not add a frame.
        {reraise_preserves_stack, reraise_probe()},

        %% (6) exit(normal) raised inside an apply is an ordinary catchable
        %% exit for the caller, not a silent process termination.
        {exit_normal_is_catchable, caught(fun() -> apply(erlang, exit, [normal]) end)},

        %% (7) The control: an uncaught raise in a SEPARATE process produces
        %% an exit signal whose stacktrace does NOT contain this process's
        %% frame. Every row above would also pass on an implementation that
        %% forwarded a helper's exception; this row is what distinguishes
        %% "unwound my stack" from "reported someone else's death".
        {separate_process_exit, separate_process_failure()},

        %% (8) A normal return through the same path, so the rows above
        %% cannot be explained by everything raising.
        {normal_return, caught(fun() -> apply(Mod, ok_target, []) end)}
    }.

raise_error() ->
    error(boom).

raise_throw() ->
    throw(thrown).

raise_exit() ->
    exit(exited).

ok_target() ->
    fine.

%% Run `Thunk` and report class, normalised reason, the top normalised frame,
%% and whether run/0's frame is present in the stacktrace.
caught(Thunk) ->
    try Thunk() of
        Value -> {value, Value}
    catch
        Class:Reason:Stack ->
            Frames = normalise_stack(Stack),
            {
                Class,
                normalise_reason(Reason),
                {top_frame, top(Frames)},
                {caller_frame_present, lists:member({?MODULE, run, 0}, Frames)}
            }
    end.

catch_shape(Thunk) ->
    case catch Thunk() of
        {'EXIT', {Reason, Stack}} when is_list(Stack) ->
            {'EXIT', {normalise_reason(Reason), {top_frame, top(normalise_stack(Stack))}}};
        {'EXIT', Reason} ->
            {'EXIT', normalise_reason(Reason)};
        Other ->
            {value, normalise_reason(Other)}
    end.

reraise_probe() ->
    Synthetic = [{?MODULE, synthetic_frame, 1, []}],
    try
        erlang:raise(error, synthetic_reason, Synthetic)
    catch
        Class:Reason:Stack -> {Class, Reason, normalise_stack(Stack)}
    end.

separate_process_failure() ->
    Old = process_flag(trap_exit, true),
    Pid = spawn_link(fun() -> error(in_child) end),
    Result =
        receive
            {'EXIT', Pid, {Reason, Stack}} when is_list(Stack) ->
                {
                    normalise_reason(Reason),
                    {caller_frame_present,
                        lists:member({?MODULE, run, 0}, normalise_stack(Stack))}
                };
            {'EXIT', Pid, Other} ->
                {other_reason_shape, Other}
        after 5000 ->
            timeout
        end,
    _ = process_flag(trap_exit, Old),
    Result.

%% A reason holding a fun term is not comparable across VMs (a fun encodes a
%% creator pid and a module uniq), so reduce it to arities.
normalise_reason({badarity, {Fun, Args}}) when is_function(Fun), is_list(Args) ->
    {arity, FunArity} = erlang:fun_info(Fun, arity),
    {badarity, {{fun_arity, FunArity}, {given, length(Args)}}};
normalise_reason(Reason) ->
    Reason.

normalise_stack(Stack) ->
    [normalise_frame(F) || F <- Stack].

normalise_frame({M, F, A, _Location}) when is_integer(A) ->
    {M, F, A};
normalise_frame({M, F, A, _Location}) when is_list(A) ->
    {M, F, length(A)};
normalise_frame(Other) ->
    {unexpected_frame_shape, Other}.

top([]) ->
    empty_stack;
top([Frame | _]) ->
    Frame.

%% A real surviving caller receives error/2,3 Args and EEP-54 information
%% after the dynamic tail entry discards its own frame.
dynamic_raise_frame(Arity) ->
    try dynamic_raise_tail(Arity)
    catch error:boom:Stack ->
        [{Module, Function, Args, Location} | _] = Stack,
        {Module, Function, Args, find_error_info(Location)}
    end.

dynamic_raise_tail(Arity) ->
    {Fun, Args} = case Arity of
        2 -> {fun erlang:error/2, [boom, [shown]]};
        3 -> {fun erlang:error/3,
            [boom, [shown], [{error_info, #{cause => tail_cause}}]]}
    end,
    erlang:apply(Fun, Args).

find_error_info([{error_info, #{cause := Cause}} | _]) -> Cause;
find_error_info([_ | Rest]) -> find_error_info(Rest);
find_error_info([]) -> none.
