%% Remote pids, ports and references seen through compiled code.
%%
%% A remote identity is a different term representation from a local one, so
%% each probe runs in compiled guards (`is_pid`/`is_port`/`is_reference` test
%% instructions) and in compiled bodies (the BIFs). The classification repeats
%% enough times for a tiered VM to execute it both before and after
%% compilation to native code; every round must agree with the first.
%%
%% The textual forms come from `erl_printf_term.c`: `<Channel.Number.Serial>`,
%% `#Port<Channel.Number>` and `#Ref<Channel.N2.N1.N0>`, where `Channel` is the
%% remote node's channel number. That number is VM-local (OTP uses the
%% node-name atom index), so only its being non-zero is compared.
-module(remote_identity_probe).
-export([run/1]).

-define(ROUNDS, 5000).

run(Peer) ->
    Pid = rpc:call(Peer, erlang, whereis, [init]),
    Port = hd(rpc:call(Peer, erlang, ports, [])),
    Ref = rpc:call(Peer, erlang, make_ref, []),
    Ids = [Pid, Port, Ref],
    First = classify(Ids),
    First = repeat(?ROUNDS, Ids, First),
    [{classified, First},
     {nodes, [node(X) =:= Peer || X <- Ids]},
     {equal, [X =:= X || X <- Ids]},
     {text, [pid_shape(pid_to_list(Pid)),
             port_shape(port_to_list(Port)),
             ref_shape(ref_to_list(Ref))]}].

repeat(0, _, Result) ->
    Result;
repeat(N, Ids, Result) ->
    Result = classify(Ids),
    repeat(N - 1, Ids, Result).

classify(Ids) ->
    [{guard_kind(X), is_pid(X), is_port(X), is_reference(X)} || X <- Ids].

guard_kind(X) when is_pid(X) -> pid;
guard_kind(X) when is_port(X) -> port;
guard_kind(X) when is_reference(X) -> reference;
guard_kind(_) -> other.

pid_shape("<" ++ Rest) ->
    [Channel, Number, Serial] = string:split(lists:droplast(Rest), ".", all),
    {pid, Channel =/= "0", Number, Serial}.

port_shape("#Port<" ++ Rest) ->
    [Channel, _Number] = string:split(lists:droplast(Rest), ".", all),
    {port, Channel =/= "0"}.

ref_shape("#Ref<" ++ Rest) ->
    [Channel | Numbers] = string:split(lists:droplast(Rest), ".", all),
    {reference, Channel =/= "0", length(Numbers)}.
