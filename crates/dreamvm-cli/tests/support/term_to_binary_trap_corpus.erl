%% The functions a process is in while term_to_binary/1,2 and term_to_iovec/1
%% of a large term trap, as a `running` trace reports them.
%%
%% OTP's erts_term_to_binary_int traps to erts_internal:term_to_binary_trap/1
%% when its budget runs out, and term_to_binary_trap_1 returns through
%% erlang:bif_return_trap/2 when a collection is due after it: here the result
%% overruns the binary virtual heap. That collection runs as the process is
%% next scheduled in, and its cost ends that slice too, so the process leaves
%% bif_return_trap twice. The probe prints the distinct {Event, MFA} pairs,
%% whether every out has its in, and how many outs are in bif_return_trap.
-module(term_to_binary_trap_corpus).
-export([main/0]).

main() ->
    Big = lists:seq(1, 1000000),
    lists:foreach(
      fun({Name, F}) ->
              Events = run(F),
              Outs = [M || {out, M} <- Events],
              Ins = [M || {in, M} <- Events],
              Returns = [M || {erlang, bif_return_trap, 2} = M <- Outs],
              io:format("T2BTRAP ~w ~w ~w ~w~n",
                        [Name, lists:usort(Events), Outs =:= Ins, length(Returns)])
      end,
      [{term_to_binary, fun() -> term_to_binary(Big) end},
       {term_to_binary_opts, fun() -> term_to_binary(Big, [{minor_version, 1}]) end},
       {term_to_iovec, fun() -> term_to_iovec(Big) end}]).

run(F) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        receive go -> ok end,
                        erlang:trace(self(), true, [running, {tracer, Parent}]),
                        Parent ! {done, self(), byte_size(iolist_to_binary(F()))}
                end),
    Pid ! go,
    collect(Pid, []).

collect(Pid, Acc) ->
    receive
        {trace, Pid, Event, MFA} when Event =:= out; Event =:= in ->
            collect(Pid, [{Event, MFA} | Acc]);
        {done, Pid, _Size} ->
            Ref = erlang:trace_delivered(Pid),
            finish(Pid, Ref, Acc)
    end.

finish(Pid, Ref, Acc) ->
    receive
        {trace, Pid, Event, MFA} when Event =:= out; Event =:= in ->
            finish(Pid, Ref, [{Event, MFA} | Acc]);
        {trace, Pid, _, _} -> finish(Pid, Ref, Acc);
        {trace_delivered, Pid, Ref} -> lists:reverse(Acc)
    end.
