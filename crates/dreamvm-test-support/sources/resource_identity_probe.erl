%% BEAM-side contract for native resource term identity.
%%
%% erl_nif `enif_make_resource`: two resource terms compare equal if and only
%% if they name the same resource object, and binary_to_term of a serialized
%% resource term recreates it while the object lives, including while only
%% native code holds it. Once the object is gone the bytes decode to a plain
%% reference that the native side rejects. The Rust test serves resources
%% through stock `gen_server:call/2`; every check reports a boolean so a
%% failure names the broken property. A resource term sent to the service
%% lives until the service collects that message, so the release check never
%% sends its resource to the service.
-module(resource_identity_probe).
-export([check/3, check_revival/2, check_close/1, check_release/1, keep/1]).

-compile({no_inline, [id/1]}).

id(X) -> X.

%% Server answers FirstReq with one resource and SecondReq with another.
check(Server, FirstReq, SecondReq) ->
    A1 = gen_server:call(Server, FirstReq),
    A2 = gen_server:call(Server, FirstReq),
    B = gen_server:call(Server, SecondReq),
    Self = self(),
    spawn(fun() -> Self ! {echo, A1} end),
    Echoed = receive {echo, E} -> E after 5000 -> timeout end,
    Map = #{id(A1) => first, id(B) => second},
    [{is_reference, is_reference(A1) andalso is_reference(B)},
     {same_exact, id(A1) =:= id(A2)},
     {same_equal, id(A1) == id(A2)},
     {same_compare, id(A1) =< id(A2) andalso id(A2) =< id(A1)},
     {distinct, id(A1) =/= id(B)},
     {distinct_order, (id(A1) < id(B)) =:= (id(A2) < id(B))},
     {map_key, maps:get(id(A2), Map, missing) =:= first},
     {map_other_key, maps:get(id(B), Map, missing) =:= second},
     {map_dedup, map_size(#{id(A1) => 1, id(A2) => 2}) =:= 1},
     {phash2, erlang:phash2(id(A1)) =:= erlang:phash2(id(A2))},
     {etf_round_trip, binary_to_term(term_to_binary(id(A1))) =:= id(A2)},
     {etf_bytes, term_to_binary(id(A1)) =:= term_to_binary(id(A2))},
     {message_copy, Echoed =:= id(A2)}].

%% While only the server's Rust handle holds the resource, its bytes decode
%% to the same term, and the server reads the same value through it.
check_revival(Server, Req) ->
    Bin = bytes_only(Server, Req),
    true = erlang:garbage_collect(),
    Back = binary_to_term(Bin),
    Read = gen_server:call(Server, {read, Back}),
    Again = gen_server:call(Server, Req),
    [{etf_after_gc, id(Back) =:= id(Again)},
     {etf_after_gc_bytes, term_to_binary(id(Again)) =:= Bin},
     {read_after_gc, is_tuple(Read) andalso element(1, Read) =:= value andalso
                     Read =:= gen_server:call(Server, {read, Again})}].

%% Closing the value keeps the resource's identity: the next reply is the
%% same term, and the service decodes the old bytes to the closed resource.
check_close(Server) ->
    Bin = bytes_only(Server, fifth),
    true = gen_server:call(Server, close_fifth),
    [{closed_same_bytes, bytes_only(Server, fifth) =:= Bin},
     {closed_read, gen_server:call(Server, {read, binary_to_term(Bin)}) =:= closed}].

%% Releasing the last holder ends the resource's identity, even while its
%% destructor may still be queued: the bytes decode to a plain reference that
%% the service no longer accepts as the resource.
check_release(Server) ->
    Bin = bytes_only(Server, fourth),
    true = gen_server:call(Server, release_fourth),
    true = erlang:garbage_collect(),
    Stale = binary_to_term(Bin),
    [{released_is_reference, is_reference(Stale)},
     {released_read, gen_server:call(Server, {read, Stale}) =:= stale}].

%% Keeps a resource term in a persistent term, which lives until the VM stops.
keep(Resource) ->
    persistent_term:put({?MODULE, kept}, Resource),
    true.

%% A short-lived process fetches the reply and hands back only its bytes, so
%% no BEAM copy of the resource outlives it.
bytes_only(Server, Req) ->
    in_process(fun() -> term_to_binary(gen_server:call(Server, Req)) end).

in_process(Fun) ->
    Self = self(),
    {Pid, Mon} = spawn_monitor(fun() -> Self ! {self(), Fun()} end),
    Result = receive {Pid, R} -> R after 5000 -> timeout end,
    receive {'DOWN', Mon, process, Pid, normal} -> ok after 5000 -> exit(no_down) end,
    Result.
