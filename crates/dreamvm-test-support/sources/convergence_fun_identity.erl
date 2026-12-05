%% Pinned-OTP reference for the "Local fun" and "External fun" identity halves
%% under the process contract in
%% docs/reference/rust-sdk/process-homes.md (ADR 0045), and for its
%% "Higher-order provenance" rule: a fun sent from Q to P executes as P, and
%% its captured creator pid is ordinary data that grants no execution identity.
%%
%% The decisive OTP 29 fact this pins is the LOCAL-fun CREATOR normalisation.
%% Since OTP 27, `erlang:fun_info(Fun, pid)` on a LOCAL fun always reports the
%% local `init` process, regardless of which process or node created the fun;
%% an EXTERNAL fun (`M:F/A`) reports `{pid, undefined}` instead:
%%
%%   erts/preloaded/src/erlang.erl:11716 (fun_info/1 doc)
%%     "Starting in Erlang/OTP 27, Pid always points to the local init
%%      process, regardless of which process or node the fun was originally
%%      created on."
%%   erts/emulator/beam/erl_bif_info.c fun_info_2, case am_pid
%%     `is_local_fun(funp) ? erts_init_process_id : am_undefined`
%%
%% Raw pids are not comparable across a DREAM/OTP differential, so the creator
%% is reported through `process_info(Pid, registered_name)` and through
%% relations against `self()` and `whereis(init)`.
%%
%% `uniq`, `new_uniq`, `index` and `new_index` ARE compared directly: both VMs
%% read the same committed `.beam` FunT/Literal chunks, so a difference is a
%% loader or fun-representation bug, not environmental noise.
%%
%% OTP 29.0.5 authority:
%%   erts/preloaded/src/erlang.erl:11740          fun_info/1 key order
%%   erts/emulator/beam/erl_bif_info.c fun_info_2 -- per-item values
%%   erts/emulator/beam/erl_fun.c                 -- ErlFunEntry identity
-module(convergence_fun_identity).
-export([run/0, exported/1, make_local/1, make_received_fun/1, metadata_probe/2, stable_init_identity/0,
         store_preinit_fun/0, stored_init_identity/0]).

run() ->
    Captured = {captured, 7},
    Local = make_local(Captured),
    External = fun ?MODULE:exported/1,
    Received = received_fun(),

    {
        {local_info, describe(Local)},
        {external_info, describe(External)},
        {received_info, describe(Received)},

        %% Invocation results: a local fun closes over its environment, an
        %% external fun does not, and a received fun still carries its
        %% creator's captured VALUE while running as the receiver.
        {local_call, Local(2)},
        {external_call, External(2)},
        {received_call, Received(2)},

        %% Creator provenance. OTP 29 normalises the local-fun creator to the
        %% node's init process, so neither a locally created fun nor one
        %% received from a child reports its actual creator.
        {local_creator, creator(Local)},
        {received_creator, creator(Received)},
        {creators_agree, creator(Local) =:= creator(Received)},

        %% Arity and callability checks used by an apply admission path.
        {fun_info_mfa_local, erlang:fun_info_mfa(Local)},
        {fun_info_mfa_external, erlang:fun_info_mfa(External)},
        {is_function_local, {erlang:is_function(Local), erlang:is_function(Local, 1),
            erlang:is_function(Local, 2)}},
        {is_function_external, {erlang:is_function(External), erlang:is_function(External, 1),
            erlang:is_function(External, 2)}},

        %% An external fun may name a module that is not loaded; creating it
        %% succeeds and only the CALL fails.
        {external_to_missing_module_creates, erlang:is_function(fun no_such_module_7c1e:f/0, 0)},
        {external_to_missing_module_calls, call_result(fun no_such_module_7c1e:f/0, [])},

        %% Arity mismatch is a badarity on both fun kinds.
        {local_badarity, call_result(Local, [1, 2])},
        {external_badarity, call_result(External, [1, 2])}
    }.

exported(N) ->
    {external_result, N}.

%% Build a local closure over `Captured`. Exported so a child process can
%% build one with the identical code path.
make_local(Captured) ->
    fun(N) -> {local_result, Captured, N} end.

%% Observe imported fun metadata through the ordinary BIF and BEAM wrapper.
%% Keep /1 order and normalize only its node-specific init pid.
metadata_probe({wire, Binary}, Item) ->
    metadata_probe(binary_to_term(Binary), Item);
metadata_probe(Fun, {purge, Module, Replacement}) ->
    Before = metadata_probe(Fun, all),
    {module, Module} = code:load_binary(Module, "metadata_generation.beam", Replacement),
    Old = metadata_probe(Fun, all),
    Purged = code:purge(Module),
    {Before, Old, Purged, metadata_probe(Fun, all)};
metadata_probe(Fun, all) ->
    try
        Info = [case Pair of {pid, Pid} when is_pid(Pid) -> {pid, init_pid};
                             _ -> Pair end || Pair <- erlang:fun_info(Fun)],
        {Info, erlang:fun_info(Fun, refc), erlang:fun_info_mfa(Fun)}
    catch Class:Reason -> {Class, Reason}
    end;
metadata_probe(Fun, Item) ->
    try {erlang:fun_info(Fun, Item), erlang:fun_info_mfa(Fun)}
    catch Class:Reason -> {Class, Reason}
    end.

make_received_fun(To) ->
    To ! {received_fun, make_local({captured_in_child, 7})}.

received_fun() ->
    Parent = self(),
    _ = spawn(?MODULE, make_received_fun, [Parent]),
    receive
        {received_fun, F} -> F
    after 5000 ->
        timeout
    end.

%% Full fun_info/1 with the key list sorted (OTP documents the tuple order as
%% undefined). The creator pid is deliberately elided here and reported by
%% creator/1 instead: one fact per row, so a creator divergence cannot mask
%% the uniq/index/env/arity comparison that shares this list.
describe(Fun) ->
    Info = erlang:fun_info(Fun),
    lists:sort([describe_item(Item) || Item <- Info]).

describe_item({pid, _Pid}) ->
    {pid, reported_by_the_creator_row};
describe_item(Other) ->
    Other.

creator(Fun) ->
    case erlang:fun_info(Fun, pid) of
        {pid, Pid} ->
            {describe_pid(Pid), {is_self, Pid =:= self()}, {is_init, Pid =:= whereis(init)}};
        Other ->
            {no_pid_item, Other}
    end.

describe_pid(Pid) when is_pid(Pid) ->
    case erlang:process_info(Pid, registered_name) of
        {registered_name, Name} -> {registered, Name};
        [] -> unregistered;
        undefined -> dead
    end;
describe_pid(Other) ->
    {not_a_pid, Other}.

call_result(Fun, Args) ->
    try apply(Fun, Args) of
        Value -> {value, Value}
    catch
        Class:Reason -> {Class, normalise_reason(Reason)}
    end.

normalise_reason({badarity, {Fun, Args}}) when is_function(Fun), is_list(Args) ->
    {arity, FunArity} = erlang:fun_info(Fun, arity),
    {badarity, {{fun_arity, FunArity}, {given, length(Args)}}};
normalise_reason(Reason) ->
    Reason.

%% OTP uses one VM-global init identity for both metadata and NEW_FUN_EXT.
%% Removing its registered name cannot change that identity or its liveness.
stable_init_identity() ->
    check_init_identity(make_local(init_identity)).

%% The ordinary embedding control runs this before explicit OTP bring-up.
store_preinit_fun() ->
    undefined = whereis(init),
    persistent_term:put({?MODULE, preinit_fun}, make_local(preinit)),
    ok.

stored_init_identity() ->
    Fun = persistent_term:get({?MODULE, preinit_fun}),
    try
        {true,true,true,true,true,true,true} = check_init_identity(Fun),
        ok
    after
        persistent_term:erase({?MODULE, preinit_fun})
    end.

check_init_identity(Fun) ->
    Init = whereis(init),
    {pid, Before} = erlang:fun_info(Fun, pid),
    WireBefore = wire_creator(Fun),
    true = unregister(init),
    try
        {pid, After} = erlang:fun_info(Fun, pid),
        {Before =:= Init, is_process_alive(Before), WireBefore =:= Init,
         whereis(init) =:= undefined, After =:= Before,
         is_process_alive(After), wire_creator(Fun) =:= Init}
    after
        true = register(init, Init)
    end.

wire_creator(Fun) ->
    <<131,112,_Size:32,_Arity:8,_Uniq:16/binary,_Index:32,
      _Free:32,Fields/binary>> = term_to_binary(Fun),
    wire_creator_fields(3, Fields).

wire_creator_fields(0, Fields) ->
    {Pid, _Used} = binary_to_term(<<131,Fields/binary>>, [used]),
    Pid;
wire_creator_fields(N, Fields) ->
    {_Value, Used} = binary_to_term(<<131,Fields/binary>>, [used]),
    <<_Field:(Used-1)/binary,Rest/binary>> = Fields,
    wire_creator_fields(N-1, Rest).
