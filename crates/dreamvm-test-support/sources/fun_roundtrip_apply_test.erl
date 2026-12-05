%% Exercises applying a WIRE-DECODED fun: a closure round-tripped through
%% `term_to_binary` / `binary_to_term` (the external NEW_FUN_EXT / EXPORT_EXT
%% encoding) then applied. This is the in-VM minimal reproduction of the
%% distributed `erpc:call(Peer, Fun)` divergence -- a fun decoded off the wire
%% must resolve to its loaded module's lambda and run, not raise `badarg`.
%%
%% A locally-minted closure names its lambda by its own generation's entry; a
%% wire-decoded one arrives as the NEW_FUN_EXT wire identity (module +
%% lambda index + arity + MD5 uniq) and the ETF decoder resolves it at
%% decode time against the loaded generations (the `LocalFunDecoder` hook),
%% with term order, `=:=` and the map hash reading the same published
%% identity from `dreamvm-core-word`'s fun-identity table.
%%
%% OTP 29.0.5 oracle (verified live):
%%   observe_first_closure/0 -> observation tuple for the first FunT entry
%%   roundtrip_closure/0     -> 43        (the captured X = 42, body X + 1)
%%   roundtrip_zero_arity/0  -> wire_fun_ran
%%   roundtrip_call_arg/0    -> 49        (a 1-arg closure applied to 7)
%%   roundtrip_external/0    -> 30        (external `fun M:F/A`, here add/2)
-module(fun_roundtrip_apply_test).
-export([observe_first_closure/0, roundtrip_closure/0,
         roundtrip_zero_arity/0, roundtrip_call_arg/0,
         roundtrip_external/0, add/2]).

%% Helper exported so an external `fun ?MODULE:add/2` has a real target.
add(A, B) -> A + B.

%% Keep this as the first closure expression in the module. A differential
%% test patches the first FunT entry's compiler Index while its table position
%% remains zero, then observes both values through the ordinary VM surfaces.
observe_first_closure() ->
    F = fun() -> observed_fun_ran end,
    Wire = term_to_binary(F),
    G = binary_to_term(Wire),
    {index, OldIndex} = erlang:fun_info(G, index),
    {new_index, NewIndex} = erlang:fun_info(G, new_index),
    {G(), OldIndex, NewIndex, erlang:fun_to_list(G), term_to_binary(G)}.

%% Round-trip a 0-arity closure that captures a variable, then apply it.
%% Encodes as NEW_FUN_EXT (a local closure with one free var).
roundtrip_closure() ->
    X = 42,
    F = fun() -> X + 1 end,
    G = binary_to_term(term_to_binary(F)),
    G().

%% Round-trip a 0-arity closure with NO captured vars, then apply it.
roundtrip_zero_arity() ->
    F = fun() -> wire_fun_ran end,
    G = binary_to_term(term_to_binary(F)),
    G().

%% Round-trip a 1-arity closure, then apply it to an argument. Exercises the
%% wire-decoded fun's callable arity + the call-arg layout.
roundtrip_call_arg() ->
    F = fun(N) -> N * 7 end,
    G = binary_to_term(term_to_binary(F)),
    G(7).

%% Round-trip an external `fun M:F/A` (EXPORT_EXT), then apply it. This path
%% already worked (MFA dispatch) but is pinned so the fix does not regress it.
roundtrip_external() ->
    F = fun ?MODULE:add/2,
    G = binary_to_term(term_to_binary(F)),
    G(10, 20).
