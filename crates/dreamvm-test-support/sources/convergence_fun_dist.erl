%% Pinned-OTP reference for the DISTRIBUTION half of the "Local fun" and
%% "External fun" semantics under the process contract in
%% docs/design/process/rust-beam-process-convergence.md.
%%
%% convergence_fun_lifecycle.erl pins what a fun means to the VM that created
%% it. This fixture pins what a fun means to a DIFFERENT VM: which node's code
%% a received fun resolves against, what happens when the receiver does not
%% have that code, and whose process `erlang:fun_info(Fun, pid)` names once the
%% fun has crossed a wire. None of the three is expressible in-process, which
%% is why they need a two-node topology of their own.
%%
%% The three facts, and why each is easy to get wrong:
%%
%%   1. A received LOCAL fun runs the RECEIVER's copy of the generation that
%%      created it. The wire form carries the defining module's MD5 (`Uniq`),
%%      so it resolves only against a receiver-side generation with the same
%%      MD5 -- it does not fall back to whatever generation the receiver
%%      happens to have current.
%%   2. A received local fun whose defining generation the receiver has NEVER
%%      loaded is refused, not silently re-resolved. This is the cross-VM
%%      statement of the same rule ADR 0045's R5 package has to implement
%%      in-process, and the receiver refuses it even though it holds a
%%      perfectly good different generation of the same module.
%%   3. `erlang:fun_info(Fun, pid)` is answered by the READER, not by the
%%      creator. Since OTP 27 a fun thing carries no creator at all: the BIF
%%      returns the reading node's own init process for any local fun. So the
%%      same fun reports a different pid on each node that looks at it, and
%%      that pid is always alive.
%%
%% An EXTERNAL `fun M:F/A` rides alongside as the control that proves the fun
%% really executed on the peer: it is invoked once the two nodes' current
%% generations DISAGREE, so its result names the node that ran it.
%%
%% OTP 29.0.5 authority:
%%   erts/emulator/beam/erl_bif_info.c:3944 fun_info_2 -- `case am_pid` is
%%     `is_local_fun(funp) ? erts_init_process_id : am_undefined`, read from
%%     the node running the BIF. There is no creator field to consult.
%%   erts/emulator/beam/external.c:3974 -- the encoder writes
%%     `erts_init_process_id` into the fun's wire pid slot, and the decoder
%%     builds the fun thing without it, which is why the value cannot travel.
%%   erts/emulator/beam/erl_fun.c erts_put_fun_entry -- a decoded fun is keyed
%%     by module, index and MD5 uniq; an entry with no matching loaded
%%     generation dispatches to `beam_unloaded_fun`.
%%   erts/emulator/beam/beam_common.c:1629 call_fun -- the `beam_unloaded_fun`
%%     arm raises EXC_BADFUN when a current module exists but does not define
%%     the fun, and otherwise reaches `error_handler:undefined_lambda/3`.
-module(convergence_fun_dist).
-export([relay/1, print_dist/3]).

-define(MOD, convergence_fun_gen).
-define(RELAY, convergence_fun_dist_relay).
-define(TIMEOUT, 5000).

%% ---------------------------------------------------------------------------
%% Peer side
%% ---------------------------------------------------------------------------

%% The constant peer's whole program: load generation 1, register, and answer.
%%
%% The peer loads generation 1 and NOTHING else for the life of the run. That
%% is what makes the refusal row a clean "the receiver has never seen this
%% code" rather than "the receiver purged it", and it keeps the peer's current
%% generation a fixed 1 while the node under test moves on to 2.
relay(Gen1Path) ->
    register(?RELAY, self()),
    loaded = load_generation(Gen1Path),
    relay_loop().

relay_loop() ->
    receive
        {invoke, From, Ref, Fun} ->
            From ! {relay_result, Ref, safe(Fun)},
            relay_loop();
        {fun_info_pid, From, Ref, Fun} ->
            From ! {relay_result, Ref, local_fun_creator(Fun)},
            relay_loop();
        {make_local_fun, From, Ref} ->
            From ! {relay_result, Ref, ?MOD:make_local()},
            relay_loop();
        {generation, From, Ref} ->
            From ! {relay_result, Ref, safe(fun() -> ?MOD:generation() end)},
            relay_loop();
        {stop, From, Ref} ->
            From ! {relay_result, Ref, stopped}
    end.

%% ---------------------------------------------------------------------------
%% Node under test
%% ---------------------------------------------------------------------------

%% `tag|value` transcript form, matching convergence_fun_lifecycle: `~w` is the
%% canonical writer, so each row is exactly one line on both VMs and the shared
%% support::result_lines projection compares them row by row.
print_dist(Peer, Gen1Path, Gen2Path) ->
    print_rows(run_dist(Peer, Gen1Path, Gen2Path)).

run_dist(Peer, Gen1Path, Gen2Path) ->
    %% Both nodes start on generation 1, so a local fun made here has a
    %% counterpart over there.
    loaded = load_generation(Gen1Path),
    Gen1Local = ?MOD:make_local(),
    External = ?MOD:make_external(),
    PeerGeneration = ask(Peer, generation, []),
    SameGeneration = ask(Peer, invoke, [Gen1Local]),

    %% Move THIS node to generation 2 and leave the peer on 1. From here the
    %% two nodes disagree about what `convergence_fun_gen` means, which is what
    %% makes the next two rows readable.
    loaded = load_generation(Gen2Path),
    Gen2Local = ?MOD:make_local(),

    %% The control: an external fun resolves against the CURRENT generation of
    %% whichever node runs it. A `1` here proves the peer ran it; a `2` would
    %% mean the call never left this node.
    ExternalOnPeer = ask(Peer, invoke, [External]),

    %% The cross-VM refusal: the peer has never loaded generation 2, and does
    %% not substitute the generation 1 it does have.
    UnknownGeneration = ask(Peer, invoke, [Gen2Local]),

    %% Whose init process does a fun name? Asked in both directions, because
    %% the answer is a property of the READER and the two directions therefore
    %% have to agree without either value crossing the wire.
    CreatorOnPeer = ask(Peer, fun_info_pid, [Gen1Local]),
    PeerFun = ask(Peer, make_local_fun, []),
    CreatorHere = local_fun_creator(PeerFun),

    {
        {peer_generation, PeerGeneration},
        {peer_invokes_same_generation, SameGeneration},
        {peer_invokes_external, ExternalOnPeer},
        {peer_invokes_unknown_generation, UnknownGeneration},
        {creator_read_on_peer, CreatorOnPeer},
        {creator_read_on_node_under_test, CreatorHere}
    }.

%% ---------------------------------------------------------------------------
%% Shared
%% ---------------------------------------------------------------------------

%% What `fun_info(Fun, pid)` means, expressed so it can be compared across
%% nodes and VMs: a raw pid cannot be, since the reading node's init process
%% has a different number on each node and prints differently once it has been
%% routed through a distribution channel.
local_fun_creator(Fun) when is_function(Fun) ->
    {pid, Pid} = erlang:fun_info(Fun, pid),
    {
        {is_reading_nodes_init, Pid =:= whereis(init)},
        {alive, erlang:is_process_alive(Pid)}
    };
local_fun_creator(Other) ->
    {not_a_fun, Other}.

print_rows(Rows) ->
    _ = [io:format("~s|~w~n", [Label, Value]) || {Label, Value} <- tuple_to_list(Rows)],
    ok.

load_generation(Path) ->
    {ok, Bin} = file:read_file(Path),
    case code:load_binary(?MOD, "convergence_fun_gen.beam", Bin) of
        {module, ?MOD} -> loaded;
        Other -> {load_failed, Other}
    end.

ask(Peer, Verb, Args) ->
    Ref = make_ref(),
    {?RELAY, Peer} ! list_to_tuple([Verb, self(), Ref | Args]),
    receive
        {relay_result, Ref, Value} -> Value
    after ?TIMEOUT ->
        {relay_timeout, Verb}
    end.

safe(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        Class:Reason -> {Class, normalise_reason(Reason)}
    end.

%% Drop stacktraces and fun terms: neither is comparable across VMs.
normalise_reason({undef, Stack}) when is_list(Stack) ->
    undef;
normalise_reason({badfun, Fun}) when is_function(Fun) ->
    {badfun, fun_term};
normalise_reason({Reason, Stack}) when is_list(Stack) ->
    {Reason, stacktrace_dropped};
normalise_reason(Reason) ->
    Reason.
