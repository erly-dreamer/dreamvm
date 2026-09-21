%% Minimal real-BEAM owner for the selected streaming-hash private-NIF
%% composition test. This deliberately keeps OTP crypto.beam's unrelated BIF
%% imports out of the test while retaining the compiler-emitted nif_start
%% markers and the public-to-private call shape.
-module(crypto).

-export([init_bad_digest/0,
         update_bad_state/0,
         final_bad_state/0,
         xof_bad_state/0,
         xof_bad_length/0,
         xof_fixed_underlength/0,
         xof_fixed_overlength/0]).

-nifs([hash_init_nif/1,
       hash_update_nif/2,
       hash_final_nif/1,
       hash_final_xof_nif/2]).

init_bad_digest() ->
    capture(fun() -> hash_init(wat_hash) end).

update_bad_state() ->
    capture(fun() -> hash_update(not_a_state, <<>>) end).

final_bad_state() ->
    capture(fun() -> hash_final(not_a_state) end).

xof_bad_state() ->
    capture(fun() -> hash_final_xof(not_a_state, bad_length) end).

xof_bad_length() ->
    State = hash_init(sha256),
    capture(fun() -> hash_final_xof(State, bad_length) end).

xof_fixed_underlength() ->
    State = hash_init(sha256),
    capture(fun() -> hash_final_xof(State, 8) end).

xof_fixed_overlength() ->
    State = hash_init(sha256),
    capture(fun() -> hash_final_xof(State, 264) end).

hash_init(Type) -> hash_init_nif(Type).
hash_update(State, Data) -> hash_update_nif(State, Data).
hash_final(State) -> hash_final_nif(State).
hash_final_xof(State, Length) -> hash_final_xof_nif(State, Length).

capture(Fun) ->
    try Fun() of
        Value -> {returned, Value}
    catch
        Class:Reason:Stack ->
            [Top | _] = Stack,
            {Class, Reason, normalize_top(Top)}
    end.

normalize_top({crypto, hash_final_xof_nif, [not_a_state, Length], Info}) ->
    {crypto, hash_final_xof_nif, [not_a_state, Length], Info};
normalize_top({crypto, hash_final_xof_nif, [_State, Length], Info}) ->
    {crypto, hash_final_xof_nif, [hash_state, Length], Info};
normalize_top(Top) ->
    Top.

hash_init_nif(_Type) -> erlang:nif_error(nif_not_loaded).
hash_update_nif(_State, _Data) -> erlang:nif_error(nif_not_loaded).
hash_final_nif(_State) -> erlang:nif_error(nif_not_loaded).
hash_final_xof_nif(_State, _Length) -> erlang:nif_error(nif_not_loaded).
