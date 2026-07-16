%% Exercises the password NIF compatibility surface through real bytecode.
%%
%% The byte/output/error constants were captured from bcrypt_elixir 3.3.2 and
%% argon2_elixir 4.1.3 running their C NIFs on the mise-pinned OTP release.
-module(password_fairness_probe).
-export([
    parity/0,
    bcrypt_hash_with_progress/0,
    bcrypt_verify_with_progress/0,
    argon2_hash_with_progress/0,
    argon2_verify_with_progress/0,
    cancelled_bcrypt_discards_output/0
]).

parity() ->
    Salt = 'Elixir.Bcrypt.Base':gensalt_nif(binary:copy(<<16#42>>, 16), 4, $b),
    <<"$2b$04$OiHAOiHAOiHAOiHAOiHAOe">> = Salt,
    <<"$2a$04$OiHAOiHAOiHAOiHAOiHAOe">> =
        'Elixir.Bcrypt.Base':gensalt_nif(binary:copy(<<16#42>>, 16), 4, 353),
    Hash = 'Elixir.Bcrypt.Base':hash_nif("password", binary_to_list(Salt)),
    <<"$2b$04$OiHAOiHAOiHAOiHAOiHAOethgRQWT3HBna4CEt5G9tr.doHoJSJHy">> = Hash,
    0 = 'Elixir.Bcrypt.Base':checkpass_nif("password", binary_to_list(Hash)),
    -1 = 'Elixir.Bcrypt.Base':checkpass_nif("wrong", binary_to_list(Hash)),
    -1 = 'Elixir.Bcrypt.Base':checkpass_nif("password", "bad"),
    %% The C package accidentally accepts enif_get_string's negative
    %% truncation result. Preserve that observable fixed-buffer contract.
    Hash = 'Elixir.Bcrypt.Base':hash_nif("password", binary_to_list(Salt) ++ "trailing"),
    0 = 'Elixir.Bcrypt.Base':checkpass_nif(
        "password", binary_to_list(Hash) ++ "trailing"
    ),
    ok = expect_badarg(fun() -> 'Elixir.Bcrypt.Base':hash_nif(not_a_list, "bad") end),

    EncodedLen = 'Elixir.Argon2.Base':encodedlen_nif(1, 8, 1, 16, 32, 2),
    96 = EncodedLen,
    Encoded = "$argon2id$v=19$m=256,t=1,p=1$MDEyMzQ1Njc4OWFiY2RlZg$t8whMKZnfmzWlTXt2q3/qfd7u9/hQ15CTPR7a4Cz+cc",
    {[], Encoded} = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, EncodedLen, 2, 0
    ),
    {"b7cc2130a6677e6cd69535eddaadffa9f77bbbdfe1435e424cf47b6b80b3f9c7", Encoded} =
        'Elixir.Argon2.Base':hash_nif(
            1, 8, 1, <<"password">>, <<"0123456789abcdef">>, 1, 32, EncodedLen, 2, 0
        ),
    0 = 'Elixir.Argon2.Base':verify_nif(Encoded, <<"password">>, 2),
    -35 = 'Elixir.Argon2.Base':verify_nif(Encoded, <<"wrong">>, 2),
    -32 = 'Elixir.Argon2.Base':verify_nif("bad", <<"password">>, 2),
    -32 = 'Elixir.Argon2.Base':verify_nif(
        Encoded ++ lists:duplicate(2000, $x), <<"password">>, 2
    ),
    -2 = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 1, <<"password">>, <<"0123456789abcdef">>, 0, 3, EncodedLen, 2, 0
    ),
    -6 = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 1, <<"password">>, <<"short">>, 0, 32, EncodedLen, 2, 0
    ),
    -12 = 'Elixir.Argon2.Base':hash_nif(
        0, 8, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, EncodedLen, 2, 0
    ),
    -14 = 'Elixir.Argon2.Base':hash_nif(
        1, 0, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, EncodedLen, 2, 0
    ),
    -16 = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 0, <<"password">>, <<"0123456789abcdef">>, 0, 32, EncodedLen, 2, 0
    ),
    -17 = 'Elixir.Argon2.Base':hash_nif(
        1, 31, 16777216, <<"password">>, <<"0123456789abcdef">>, 0, 32,
        EncodedLen, 2, 0
    ),
    -26 = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, EncodedLen, 3, 0
    ),
    -31 = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, 10, 2, 0
    ),
    Version16 = "$argon2id$v=16$m=256,t=1,p=1$MDEyMzQ1Njc4OWFiY2RlZg$BLVhUabk3hQCNILVmoXYQK7az0qWcT+Ua0sE/qAuMus",
    {_, Version16} = 'Elixir.Argon2.Base':hash_nif(
        1, 8, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, EncodedLen, 2, 16
    ),
    0 = 'Elixir.Argon2.Base':verify_nif(Version16, <<"password">>, 2),
    "Output pointer is NULL" = 'Elixir.Argon2.Base':error_nif(-1),
    "There is no such version of Argon2" = 'Elixir.Argon2.Base':error_nif(-26),
    "Some of encoded parameters are too long or too short" =
        'Elixir.Argon2.Base':error_nif(-34),
    ok = expect_badarg(fun() ->
        'Elixir.Argon2.Base':hash_nif(
            1, 8, 1, not_binary, <<"0123456789abcdef">>, 0, 32, EncodedLen, 2, 0
        )
    end),
    ok.

bcrypt_hash_with_progress() ->
    Salt = 'Elixir.Bcrypt.Base':gensalt_nif(binary:copy(<<16#24>>, 16), 10, $b),
    with_ticker(fun() ->
        Hash = 'Elixir.Bcrypt.Base':hash_nif("password", binary_to_list(Salt)),
        60 = byte_size(Hash),
        ok
    end).

bcrypt_verify_with_progress() ->
    Salt = 'Elixir.Bcrypt.Base':gensalt_nif(binary:copy(<<16#24>>, 16), 10, $b),
    Hash = 'Elixir.Bcrypt.Base':hash_nif("password", binary_to_list(Salt)),
    with_ticker(fun() ->
        0 = 'Elixir.Bcrypt.Base':checkpass_nif("password", binary_to_list(Hash)),
        ok
    end).

argon2_hash_with_progress() ->
    with_ticker(fun() ->
        {[], _Encoded} = 'Elixir.Argon2.Base':hash_nif(
            3, 14, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, 128, 2, 0
        ),
        ok
    end).

argon2_verify_with_progress() ->
    {[], Encoded} = 'Elixir.Argon2.Base':hash_nif(
        3, 14, 1, <<"password">>, <<"0123456789abcdef">>, 0, 32, 128, 2, 0
    ),
    with_ticker(fun() ->
        0 = 'Elixir.Argon2.Base':verify_nif(Encoded, <<"password">>, 2),
        ok
    end).

cancelled_bcrypt_discards_output() ->
    Parent = self(),
    {Hasher, Ref} = spawn_monitor(fun() ->
        process_flag(priority, high),
        Parent ! hasher_started,
        Salt = 'Elixir.Bcrypt.Base':gensalt_nif(binary:copy(<<16#24>>, 16), 12, $b),
        Hash = 'Elixir.Bcrypt.Base':hash_nif("password", binary_to_list(Salt)),
        Parent ! {unexpected_hash, Hash}
    end),
    receive hasher_started -> ok end,
    exit(Hasher, kill),
    receive {'DOWN', Ref, process, Hasher, killed} -> ok end,
    receive
        {unexpected_hash, _} -> leaked_output
    after 250 ->
        ok
    end.

expect_badarg(Operation) ->
    try Operation() of
        _ -> did_not_raise
    catch
        error:badarg -> ok
    end.

with_ticker(Operation) ->
    Parent = self(),
    process_flag(priority, high),
    Ticker = spawn(fun() -> ticker(Parent, 0) end),
    Ticker ! go,
    Result = Operation(),
    Ticker ! {stop, self()},
    receive
        {ticks, Count} -> {Result, Count}
    end.

ticker(Parent, Count) ->
    receive
        go -> ticker_running(Parent, Count)
    end.

ticker_running(Parent, Count) ->
    receive
        {stop, Parent} -> Parent ! {ticks, Count}
    after 0 ->
        ticker_running(Parent, Count + 1)
    end.
