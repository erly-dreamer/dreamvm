%% Public-MFA differential oracle for crypto wrapper exception taxonomy.
%%
%% The native leaves do not own every public error.  crypto.erl aliases and
%% clause heads produce function_clause and two-tuple badarg reasons, while
%% OpenSSL-backed leaves use OTP's structured {Id,{File,Line},Message} reasons.
%% Capture the normalized reason and top stack MFA so DREAM cannot collapse
%% these distinctions to bare badarg/notsup while preserving the right class.
%%
%% OTP 29.0.5 sources:
%%   lib/crypto/src/crypto.erl
%%   lib/crypto/c_src/{api_ng.c,aead.c,ec.c,evp.c,pkey.c,rand.c}
-module(crypto_wrapper_taxonomy).
-export([run_without_rand/0, observations/0, rand_bound/0, emit/0]).

emit() ->
    io:format("WRAPPERS|~s~n", [binary:encode_hex(term_to_binary(run_without_rand()))]),
    io:format("RAND|~s~n", [binary:encode_hex(term_to_binary(rand_bound()))]),
    ok.

run_without_rand() ->
    observations() =:= expected_without_rand().

observations() ->
    Key16 = <<0:128>>,
    IV16 = <<0:128>>,
    IV12 = <<0:96>>,
    [
     observe(ot4_unknown,
             fun() -> crypto:crypto_one_time(wat_cipher, Key16, <<>>, true) end),
     observe(ot5_unknown,
             fun() -> crypto:crypto_one_time(wat_cipher, Key16, IV16, <<>>, true) end),
     observe(aead6_unknown,
             fun() -> crypto:crypto_one_time_aead(
                        wat_cipher, Key16, IV12, <<>>, <<>>, true)
             end),
     observe(aead7_unknown,
             fun() -> crypto:crypto_one_time_aead(
                        wat_cipher, Key16, IV12, <<>>, <<>>, 16, true)
             end),

     observe(generate_unknown_wrapper,
             fun() -> crypto:generate_key(wat_key, wat_params) end),
     observe(generate_unknown_provider,
             fun() -> crypto:generate_key(wat_key, []) end),
     observe(generate_eddh_curve,
             fun() -> crypto:generate_key(eddh, wat_curve) end),
     observe(generate_eddsa_curve,
             fun() -> crypto:generate_key(eddsa, wat_curve) end),
     observe(generate_ecdh_curve,
             fun() -> crypto:generate_key(ecdh, wat_curve) end),
     observe(compute_unknown_type,
             fun() -> crypto:compute_key(wat_key, <<1>>, <<2>>, wat_curve) end),
     observe(compute_eddh_curve,
             fun() -> crypto:compute_key(eddh, <<1>>, <<2>>, wat_curve) end),
     observe(compute_ecdh_curve,
             fun() -> crypto:compute_key(ecdh, <<1>>, <<2>>, wat_curve) end),

     observe(sign_unknown_algorithm,
             fun() -> crypto:sign(wat_algorithm, sha256, <<>>, []) end),
     observe(verify_unknown_algorithm,
             fun() -> crypto:verify(wat_algorithm, sha256, <<>>, <<>>, []) end),
     observe(sign_unknown_digest,
             fun() -> crypto:sign(rsa, wat_digest, <<>>, []) end),
     observe(verify_unknown_digest,
             fun() -> crypto:verify(rsa, wat_digest, <<>>, <<>>, []) end),
     observe_prehashed_size(sign_prehashed_size,
             fun() -> crypto:sign(rsa, sha256, {digest, <<0>>}, []) end),
     observe_prehashed_size(verify_prehashed_size,
             fun() -> crypto:verify(rsa, sha256, {digest, <<0>>}, <<>>, []) end),

     observe(public_encrypt_unknown_algorithm,
             fun() -> crypto:public_encrypt(wat_algorithm, <<>>, [], []) end),
     observe(private_decrypt_unknown_algorithm,
             fun() -> crypto:private_decrypt(wat_algorithm, <<>>, [], []) end),
     observe(private_encrypt_unknown_algorithm,
             fun() -> crypto:private_encrypt(wat_algorithm, <<>>, [], []) end),
     observe(public_decrypt_unknown_algorithm,
             fun() -> crypto:public_decrypt(wat_algorithm, <<>>, [], []) end),

     observe(bytes_to_integer_shape,
             fun() -> crypto:bytes_to_integer(42) end),
     observe(supports_unknown_shape,
             fun() -> crypto:supports(wat_category) end),
     observe(supports_nonatom_shape,
             fun() -> crypto:supports(42) end)
    ].

%% This call is safe in OTP because rand.c rejects values above INT_MAX before
%% attempting binary allocation.  Keep it separate so a pre-fix DREAM run can
%% exercise every other taxonomy case without attempting a 2 GiB allocation.
rand_bound() ->
    observe(strong_rand_bytes_int_max,
            fun() -> crypto:strong_rand_bytes(2147483648) end)
        =:= {strong_rand_bytes_int_max, error, badarg,
             {crypto, strong_rand_bytes_nif, 1}}.

expected_without_rand() ->
    [
     structured(ot4_unknown, badarg, "api_ng.c", 244, "Unknown cipher",
                crypto_one_time, 4),
     structured(ot5_unknown, badarg, "api_ng.c", 244, "Unknown cipher",
                crypto_one_time, 5),
     {aead6_unknown, error, {badarg, "Not an AEAD cipher"},
      {crypto, aead_tag_len, 1}},
     structured(aead7_unknown, badarg, "aead.c", 218,
                "Unknown cipher or invalid key size", crypto_one_time_aead, 7),

     function_clause(generate_unknown_wrapper, generate_key, 3),
     structured(generate_unknown_provider, badarg, "evp.c", 259, "Bad key type",
                generate_key, 2),
     function_clause(generate_eddh_curve, generate_key, 3),
     function_clause(generate_eddsa_curve, generate_key, 3),
     structured(generate_ecdh_curve, badarg, "ec.c", 391,
                "Couldn't get Curve definition", generate_key, 2),
     function_clause(compute_unknown_type, compute_key, 4),
     function_clause(compute_eddh_curve, compute_key, 4),
     structured(compute_ecdh_curve, error, "ec.c", 84,
                "Bad curve def. Expect 5-tuple.", compute_key, 4),

     structured(sign_unknown_algorithm, error, "pkey.c", 616,
                "Can't create PKEY_CTX from name", sign, 5),
     structured(verify_unknown_algorithm, error, "pkey.c", 616,
                "Can't create PKEY_CTX from name", verify, 6),
     structured(sign_unknown_digest, badarg, "pkey.c", 278,
                "Bad digest type", sign, 5),
     structured(verify_unknown_digest, badarg, "pkey.c", 278,
                "Bad digest type", verify, 6),
     structured_prehashed_size(sign_prehashed_size, sign, 5),
     structured_prehashed_size(verify_prehashed_size, verify, 6),

     structured(public_encrypt_unknown_algorithm, badarg, "pkey.c", 244,
                "Bad algorithm", pkey_crypt, 6),
     structured(private_decrypt_unknown_algorithm, badarg, "pkey.c", 244,
                "Bad algorithm", pkey_crypt, 6),
     structured(private_encrypt_unknown_algorithm, badarg, "pkey.c", 244,
                "Bad algorithm", pkey_crypt, 6),
     structured(public_decrypt_unknown_algorithm, badarg, "pkey.c", 244,
                "Bad algorithm", pkey_crypt, 6),

     function_clause(bytes_to_integer_shape, bin_to_int, 1),
     function_clause(supports_unknown_shape, supports, 1),
     function_clause(supports_nonatom_shape, supports, 1)
    ].

structured(Label, Id, File, Line, Message, Function, Arity) ->
    {Label, error, {Id, {File, Line}, Message}, {crypto, Function, Arity}}.

structured_prehashed_size(Label, Function, Arity) ->
    {Label, error, {badarg, {"pkey.c", 338},
                    "Bad binary size for the algorithm"},
     {crypto, Function, Arity}, 3}.

observe_prehashed_size(Label, Fun) ->
    try Fun() of
        Value -> {Label, value, Value}
    catch
        Class:Reason:Stack ->
            [{Module, Function, ArgsOrArity, Location} | _] = Stack,
            ErrorInfo = proplists:get_value(error_info, Location),
            Arity = case ArgsOrArity of
                        Value when is_integer(Value) -> Value;
                        Values -> length(Values)
                    end,
            {Label, Class, Reason, {Module, Function, Arity},
             maps:get(erl_function_arg_num, ErrorInfo)}
    end.

function_clause(Label, Function, Arity) ->
    {Label, error, function_clause, {crypto, Function, Arity}}.

observe(Label, Fun) ->
    try Fun() of
        Value -> {Label, value, Value}
    catch
        Class:Reason:Stack -> {Label, Class, Reason, top(Stack)}
    end.

top([{Module, Function, ArgsOrArity, _Info} | _]) when is_list(ArgsOrArity) ->
    {Module, Function, length(ArgsOrArity)};
top([{Module, Function, Arity, _Info} | _]) ->
    {Module, Function, Arity};
top(_) ->
    none.
