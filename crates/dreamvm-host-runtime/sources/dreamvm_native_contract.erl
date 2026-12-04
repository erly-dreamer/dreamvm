%% Contract probes for `dreamvm_native:get_state/1,2`. The targets speak the
%% `{system, From, get_state}` protocol by hand, so each reply shape is under
%% the probe's control. Every probe returns `ok`, or prints what it found and
%% returns `mismatch`.
-module(dreamvm_native_contract).
-export([replies/0, gone/0, timeout/0, caller_errors/0, mailbox/0]).

%% A target that answers one request with `Reply` and stays alive.
target(Reply) ->
    spawn(fun() ->
        receive
            {system, From, get_state} -> reply(From, Reply), idle()
        end
    end).

%% A target that exits without answering. (A normal exit: the SDK host VM runs
%% without the logger an abnormal exit reports to.)
dying_target() ->
    spawn(fun() ->
        receive
            {system, _From, get_state} -> exit(normal)
        end
    end).

idle() ->
    receive stop -> ok after 300 -> ok end.

reply({Pid, [alias | Alias] = Tag}, Reply) when is_reference(Alias) ->
    Alias ! {Tag, Reply},
    Pid;
reply({Pid, Tag}, Reply) ->
    Pid ! {Tag, Reply}.

check(Got, Expected) when Got =:= Expected -> ok;
check(Got, _) -> erlang:display(Got), mismatch.

replies() ->
    State = #{count => 3, list => [a, b]},
    Ok = dreamvm_native:get_state(target({ok, State})),
    Error = dreamvm_native:get_state(target({error, bad})),
    Infinity = dreamvm_native:get_state(target({ok, up}), infinity),
    Invalid = dreamvm_native:get_state(target(plain), 1000),
    case Invalid of
        {error, {invalid_reply, {[alias | Ref], plain}}} when is_reference(Ref) ->
            check({Ok, Error, Infinity}, {State, {error, bad}, up});
        Other ->
            check(Other, expected_invalid_reply)
    end.

gone() ->
    Dead = spawn(fun() -> ok end),
    Mon = erlang:monitor(process, Dead),
    receive {'DOWN', Mon, process, Dead, _} -> ok end,
    check({dreamvm_native:get_state(Dead),
           dreamvm_native:get_state(dying_target(), 1000)},
          {undefined, undefined}).

timeout() ->
    Silent = spawn(fun() -> receive {system, _, get_state} -> idle() end end),
    Busy = dreamvm_native:get_state(Silent, 20),
    %% The reply that comes too late must not reach the caller's mailbox:
    %% wait until the late target has actually sent its reply before
    %% observing the silence, so the check cannot pass on an unsent reply.
    Probe = self(),
    Late = spawn(fun() ->
        receive
            {system, From, get_state} ->
                receive after 100 -> ok end,
                reply(From, {ok, late}),
                Probe ! late_replied
        end
    end),
    BusyAgain = dreamvm_native:get_state(Late, 10),
    receive late_replied -> ok after 5000 -> erlang:error(late_reply_not_sent) end,
    Leftover = receive Message -> {leftover, Message} after 0 -> none end,
    check({Busy, BusyAgain, Leftover}, {'$busy', '$busy', none}).

caller_errors() ->
    Self = self(),
    Exit1 = catch_exit(fun() -> dreamvm_native:get_state(Self) end),
    Exit2 = catch_exit(fun() -> dreamvm_native:get_state(Self, 7) end),
    Bad = [catch_error(fun() -> dreamvm_native:get_state(Arg) end)
           || Arg <- [not_a_pid, 1, {pid}]]
        ++ [catch_error(fun() -> dreamvm_native:get_state(Self, T) end)
            || T <- [-1, foo, 1.5, "1"]]
        ++ [catch_error(fun() -> dreamvm_native:get_state(not_a_pid, 10) end)],
    check({Exit1, Exit2, Bad},
          {{calling_self, {dreamvm_native, get_state, [Self]}},
           {calling_self, {dreamvm_native, get_state, [Self, 7]}},
           [badarg, badarg, badarg, badarg, badarg, badarg, badarg, badarg]}).

catch_exit(Fun) ->
    try Fun() of Value -> {returned, Value} catch exit:Reason -> Reason end.

catch_error(Fun) ->
    try Fun() of Value -> {returned, Value} catch error:Reason -> Reason end.

%% Messages unrelated to the request keep their order around the call.
mailbox() ->
    self() ! {unrelated, before},
    Result = dreamvm_native:get_state(target({ok, state})),
    self() ! {unrelated, 'after'},
    First = receive {unrelated, _} = One -> One end,
    Second = receive {unrelated, _} = Two -> Two end,
    check({Result, First, Second}, {state, {unrelated, before}, {unrelated, 'after'}}).
