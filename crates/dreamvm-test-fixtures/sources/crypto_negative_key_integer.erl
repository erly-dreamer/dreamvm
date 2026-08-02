%% Public-MFA differential oracle for negative crypto key_integer() inputs.
%%
%% OTP's crypto.erl wrapper converts each integer with int_to_bin/1 before the
%% unsigned native backend sees it.  Negative values therefore become minimal
%% two's-complement bytes rather than being rejected or interpreted by signed
%% backend arithmetic.
%%
%% The mixed-list probes pin map_ensure_int_as_bin/1's first-element rule: an
%% integer head converts the whole list (and a later binary reaches badarith in
%% int_to_bin/1), while a binary head leaves the list untouched (and a later
%% integer reaches the backend as badarg).
%%
%% OTP 29.0.1 source: lib/crypto/src/crypto.erl
%%   int_to_bin/1, int_to_bin_neg/2, ensure_int_as_bin/1,
%%   map_ensure_int_as_bin/1, format_pkey/2.
-module(crypto_negative_key_integer).
-export([run/0, emit/0]).

emit() ->
    io:format("RESULT|~s~n", [binary:encode_hex(term_to_binary(run()))]),
    ok.

run() ->
    {mod_pow_boundaries(),
     ecdh_negative_private(),
     ecdh_negative_agreement(),
     ecdsa_negative_private(),
     rsa_negative_modulus(),
     mixed_list_order(),
     invalid_types()}.

mod_pow_boundaries() ->
    Modulus = 1 bsl 80,
    [crypto:mod_pow(N, 1, Modulus) ||
        N <- [-1, -128, -129, -255, -256, -32768, -32769,
              -9223372036854775808, -9223372036854775809]].

ecdh_negative_private() ->
    crypto:generate_key(ecdh, secp256r1, -1).

ecdh_negative_agreement() ->
    {PeerPublic, _} = crypto:generate_key(ecdh, secp256r1, 2),
    crypto:compute_key(ecdh, PeerPublic, -1, secp256r1).

ecdsa_negative_private() ->
    {Public, _} = crypto:generate_key(ecdh, secp256r1, -1),
    Message = <<"negative key_integer">>,
    Signature = crypto:sign(ecdsa, sha256, Message, [-1, secp256r1]),
    crypto:verify(ecdsa, sha256, Message, Signature, [Public, secp256r1]).

rsa_negative_modulus() ->
    {[Exponent, Modulus], Private} = crypto:generate_key(rsa, {512, 65537}),
    Bits = bit_size(Modulus),
    <<SignedModulus:Bits/signed>> = Modulus,
    ExponentInteger = crypto:bytes_to_integer(Exponent),
    Plaintext = <<42:Bits>>,
    Ciphertext = crypto:public_encrypt(
        rsa, Plaintext, [ExponentInteger, SignedModulus],
        [{rsa_padding, rsa_no_padding}]),
    SignedModulus < 0 andalso
        crypto:private_decrypt(
            rsa, Ciphertext, Private, [{rsa_padding, rsa_no_padding}]) =:= Plaintext.

mixed_list_order() ->
    {class(fun() ->
               crypto:compute_key(dh, 2, 3, [257, <<3>>])
           end),
     class(fun() ->
               crypto:compute_key(dh, 2, 3, [<<1, 1>>, 3])
           end),
     class(fun() ->
               crypto:public_encrypt(
                   rsa, <<0>>, [65537, <<12, 161>>],
                   [{rsa_padding, rsa_no_padding}])
           end),
     class(fun() ->
               crypto:public_encrypt(
                   rsa, <<0>>, [<<1, 0, 1>>, 3233],
                   [{rsa_padding, rsa_no_padding}])
           end)}.

invalid_types() ->
    {class(fun() -> crypto:mod_pow(1.0, 1, 257) end),
     class(fun() -> crypto:generate_key(ecdh, secp256r1, 1.0) end)}.

class(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        error:badarith -> badarith;
        error:function_clause -> function_clause;
        error:badarg -> badarg;
        error:{badarg, _, _} -> badarg;
        error:{badarg, _} -> badarg;
        error:Reason -> {error, Reason}
    end.
