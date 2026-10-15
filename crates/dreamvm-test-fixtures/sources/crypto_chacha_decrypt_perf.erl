%% Real crypto.beam AEAD consumer. vectors/0 is run ONLY on pinned OTP to
%% author the committed input asset before qualification; run/5 never derives
%% its expected ciphertext/tag from the implementation being compared.
-module(crypto_chacha_decrypt_perf).
-export([vectors/0, run/5]).

vectors() ->
    [begin
         Plain = binary:copy(<<7>>, Size),
         {Cipher, Tag} = crypto:crypto_one_time_aead(
             chacha20_poly1305, <<0:256>>, <<0:96>>, Plain,
             <<"dream chacha aad">>, 16, true),
         {Size, Plain, Cipher, Tag}
     end || Size <- [0, 16, 16384]].

run(Case, Count, Plain, Cipher, Tag) ->
    Key = <<0:256>>,
    IV = <<0:96>>,
    AAD = <<"dream chacha aad">>,
    16 = byte_size(Tag),
    true = (byte_size(Plain) =:= byte_size(Cipher)),
    {State, Input, AuthTag, Expected} = prepare(Case, Key, Plain, Cipher, Tag),
    receive
        {crypto_go, ExpectedPid} ->
            ExpectedPid = self(),
            Last = loop(Count, Case, State, Key, IV, Input, AAD, AuthTag, Expected),
            {crypto_done, Case, ExpectedPid, Count, Last, Plain, Cipher, Tag}
    end.

prepare(encrypt_record, _Key, Plain, Cipher, Tag) ->
    {none, Plain, Tag, {Cipher, Tag}};
prepare(resource_record, Key, Plain, Cipher, Tag) ->
    {crypto:crypto_one_time_aead_init(chacha20_poly1305, Key, 16, false),
     <<Cipher/binary, Tag/binary>>, Tag, Plain};
prepare(resource_bad_record, Key, _Plain, Cipher, Tag) ->
    {crypto:crypto_one_time_aead_init(chacha20_poly1305, Key, 16, false),
     <<Cipher/binary, (flip_first(Tag))/binary>>, Tag, error};
prepare(Case, _Key, Plain, Cipher, Tag) ->
    case Case of
        bad_tag_small -> {none, Cipher, flip_first(Tag), error};
        bad_tag_record -> {none, Cipher, flip_first(Tag), error};
        bad_cipher_record -> {none, flip_first(Cipher), Tag, error};
        short1_record -> <<Prefix:1/binary, _/binary>> = Tag,
                         {none, Cipher, Prefix, Plain};
        short15_record -> <<Prefix:15/binary, _/binary>> = Tag,
                          {none, Cipher, Prefix, Plain};
        short15_bad_record -> <<Prefix:15/binary, _/binary>> = Tag,
                              {none, Cipher, flip_first(Prefix), error};
        full_empty -> {none, Cipher, Tag, Plain};
        full_small -> {none, Cipher, Tag, Plain};
        full_record -> {none, Cipher, Tag, Plain}
    end.

loop(0, _Case, _State, _Key, _IV, _Input, _AAD, _Tag, Expected) -> Expected;
loop(N, Case, State, Key, IV, Input, AAD, Tag, Expected) ->
    Expected = case Case of
        encrypt_record -> crypto:crypto_one_time_aead(
            chacha20_poly1305, Key, IV, Input, AAD, 16, true);
        resource_record -> crypto:crypto_one_time_aead(State, IV, Input, AAD);
        resource_bad_record -> crypto:crypto_one_time_aead(State, IV, Input, AAD);
        _ -> crypto:crypto_one_time_aead(
            chacha20_poly1305, Key, IV, Input, AAD, Tag, false)
    end,
    loop(N - 1, Case, State, Key, IV, Input, AAD, Tag, Expected).

flip_first(<<First:8, Rest/binary>>) -> <<(First bxor 1):8, Rest/binary>>.
