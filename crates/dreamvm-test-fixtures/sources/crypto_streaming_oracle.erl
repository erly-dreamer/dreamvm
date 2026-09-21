%% Public-wrapper differential for crypto's four streaming hash operations.
%%
%% Every call uses crypto.erl's public streaming API. The large-input case
%% records observable parity without asserting how either runtime chunks it.
-module(crypto_streaming_oracle).
-export([run/0,
         fixed_overlength_dream_refusal/0,
         fixed_overlength_otp_classification/0]).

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
             fun() -> crypto:hash_final_xof(Shake, bad_length) end),
     observe(xof_negative_length,
             fun() -> crypto:hash_final_xof(Shake, -1) end),
     observe(xof_u32_overflow,
             fun() -> crypto:hash_final_xof(Shake, 16#100000000) end),
     observe(fixed_xof_0,
             fun() -> crypto:hash_final_xof(crypto:hash_init(sha256), 0) end),
     observe(fixed_xof_1,
             fun() -> crypto:hash_final_xof(crypto:hash_init(sha256), 1) end),
     observe(fixed_xof_7,
             fun() -> crypto:hash_final_xof(crypto:hash_init(sha256), 7) end),
     observe(fixed_xof_8,
             fun() -> crypto:hash_final_xof(crypto:hash_init(sha256), 8) end),
     observe(fixed_xof_9,
             fun() -> crypto:hash_final_xof(crypto:hash_init(sha256), 9) end)].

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

fixed_overlength_dream_refusal() ->
    case fixed_width_observation(264) of
        {fixed_xof_refusal,
         error,
         {error,
          Details = #{c_function_arg_num := -1,
                      c_file_name := "hash.c",
                      c_file_line_num := 583},
          "Low-level call EVP_DigestFinalXOF failed"},
         [{crypto, hash_final_xof_nif, [hash_state, 264], []}]}
          when map_size(Details) =:= 3 ->
            safe_fixed_overlength_refusal;
        Other ->
            {unexpected_fixed_overlength_observation, Other}
    end.

fixed_width_observation(Length) ->
    observe(fixed_xof_refusal,
            fun() -> crypto:hash_final_xof(crypto:hash_init(sha256), Length) end).

fixed_overlength_otp_classification() ->
    Digest = crypto:hash(sha256, <<>>),
    Result = crypto:hash_final_xof(crypto:hash_init(sha256), 264),
    case Result of
        <<Digest:32/binary, _UnsafeTail:1/binary>> ->
            unsafe_overlength_33_prefix_matches;
        _ ->
            {unexpected_overlength_shape, byte_size(Result)}
    end.

observe(Label, Fun) ->
    try Fun() of
        Value -> {Label, value, Value}
    catch
        Class:Reason:Stack -> {Label, Class, Reason, normalize_stack(Label, Stack)}
    end.

normalize_stack(update_data_before_state, [First, Second | _]) ->
    [First, Second];
normalize_stack(_Label, [First | _]) ->
    [normalize_top(First)].

normalize_top({crypto, hash_final_xof_nif, [not_a_state, Length], Info}) ->
    {crypto, hash_final_xof_nif, [not_a_state, Length], Info};
normalize_top({crypto, hash_final_xof_nif, [_State, Length], Info}) ->
    {crypto, hash_final_xof_nif, [hash_state, Length], Info};
normalize_top(Frame) ->
    Frame.
