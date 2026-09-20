%% Public-wrapper differential for crypto's four streaming hash operations.
%%
%% Every call uses crypto.erl's public streaming API. The large-input case
%% records observable parity without asserting how either runtime chunks it.
-module(crypto_streaming_oracle).
-export([run/0]).

run() ->
    {fixed(), shake(), copied_updates(), iodata(), errors(), large()}.

fixed() ->
    State = crypto:hash_update(crypto:hash_init(sha256), <<"abc">>),
    {sha256,
     crypto:hash_final(State),
     crypto:hash_final_xof(crypto:hash_init(sha256), 256)}.

shake() ->
    State128 = crypto:hash_update(crypto:hash_init(shake128), <<"abc">>),
    State256 = crypto:hash_update(crypto:hash_init(shake256), <<"abc">>),
    {shake,
     crypto:hash_final(State128),
     crypto:hash_final_xof(State128, 128),
     crypto:hash_final_xof(State128, 0),
     crypto:hash_final_xof(State128, 7),
     crypto:hash_final_xof(State128, 8),
     crypto:hash_final_xof(State128, 9),
     crypto:hash_final(State256),
     crypto:hash_final_xof(State256, 256)}.

copied_updates() ->
    State0 = crypto:hash_init(sha256),
    StateA = crypto:hash_update(State0, <<"a">>),
    StateB = crypto:hash_update(State0, <<"b">>),
    {copied,
     crypto:hash_final(State0),
     crypto:hash_final(StateA),
     crypto:hash_final(StateB)}.

iodata() ->
    Nested = [<<"ab">>, [99, [<<"de">>]] | <<"f">>],
    State = crypto:hash_update(crypto:hash_init(sha256), Nested),
    {iodata, iolist_to_binary(Nested), crypto:hash_final(State)}.

errors() ->
    Shake = crypto:hash_init(shake128),
    [observe(init_unknown,
             fun() -> crypto:hash_init(wat_hash) end),
     observe(update_data_before_state,
             fun() -> crypto:hash_update(not_a_state, [0, 256]) end),
     observe(update_bad_state,
             fun() -> crypto:hash_update(not_a_state, <<>>) end),
     observe(final_bad_state,
             fun() -> crypto:hash_final(not_a_state) end),
     observe(xof_state_before_length,
             fun() -> crypto:hash_final_xof(not_a_state, bad_length) end),
     observe(xof_bad_length,
             fun() -> crypto:hash_final_xof(Shake, bad_length) end)].

large() ->
    %% Keep this above 20,000 bytes as a stable large-input parity case.
    Data = <<0:160008>>,
    <<Head:20000/binary, Tail/binary>> = Data,
    OneState = crypto:hash_update(crypto:hash_init(sha256), Data),
    SplitState0 = crypto:hash_update(crypto:hash_init(sha256), Head),
    SplitState1 = crypto:hash_update(SplitState0, Tail),
    {large,
     crypto:hash_final(OneState),
     crypto:hash_final(SplitState1)}.

observe(Label, Fun) ->
    try Fun() of
        Value -> {Label, value, Value}
    catch
        Class:Reason -> {Label, Class, normalize_reason(Label, Reason)}
    end.

normalize_reason(update_bad_state, badarg) -> bad_state;
normalize_reason(final_bad_state, badarg) -> bad_state;
normalize_reason(xof_state_before_length, badarg) -> bad_state;
normalize_reason(xof_bad_length, badarg) -> bad_length;
normalize_reason(_Label, badarg) -> badarg;
normalize_reason(_Label, {badarg, _Detail}) -> badarg;
normalize_reason(_Label, {badarg, _Details, "Bad state"}) -> bad_state;
normalize_reason(_Label, {badarg, _Details, "Bad len"}) -> bad_length;
normalize_reason(_Label, {badarg, _Details, _Message}) -> badarg;
normalize_reason(_Label, _Reason) -> other.
