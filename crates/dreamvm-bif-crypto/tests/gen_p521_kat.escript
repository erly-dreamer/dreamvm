#!/usr/bin/env escript
main(_) ->
    Msg = <<"DREAM secp521r1 KAT message">>,
    {Pub, Priv} = crypto:generate_key(ecdh, secp521r1),
    SigSha512 = crypto:sign(ecdsa, sha512, Msg, [Priv, secp521r1]),
    SigSha256 = crypto:sign(ecdsa, sha256, Msg, [Priv, secp521r1]),
    %% self-verify both in OTP
    true = crypto:verify(ecdsa, sha512, Msg, SigSha512, [Pub, secp521r1]),
    true = crypto:verify(ecdsa, sha256, Msg, SigSha256, [Pub, secp521r1]),
    Hex = fun(B) -> lists:flatten([io_lib:format("~2.16.0b", [X]) || X <- binary_to_list(B)]) end,
    io:format("MSG=~s~n", [Hex(Msg)]),
    io:format("PUB=~s~n", [Hex(Pub)]),
    io:format("PRIV=~s~n", [Hex(Priv)]),
    io:format("SIG_SHA512=~s~n", [Hex(SigSha512)]),
    io:format("SIG_SHA256=~s~n", [Hex(SigSha256)]),
    ok.
