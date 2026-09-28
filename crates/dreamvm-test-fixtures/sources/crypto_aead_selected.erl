%% Deterministic public-wrapper AEAD differential against pinned OTP 29.0.5.
%% The reusable GCM state and short ChaCha tag both pass through private NIFs.
-module(crypto_aead_selected).
-export([run/0]).

run() ->
    {stateful_gcm(), short_chacha_tag()}.

stateful_gcm() ->
    Key = <<0:128>>,
    IV1 = <<0:96>>,
    IV2 = <<1:96>>,
    AAD = <<"stateful aad">>,
    Plain1 = <<"first GCM message">>,
    Plain2 = <<"second GCM message">>,
    Encrypt = crypto:crypto_one_time_aead_init(aes_128_gcm, Key, 16, true),
    Decrypt = crypto:crypto_one_time_aead_init(aes_128_gcm, Key, 16, false),
    Sealed1 = crypto:crypto_one_time_aead(Encrypt, IV1, Plain1, AAD),
    Sealed2 = crypto:crypto_one_time_aead(Encrypt, IV2, Plain2, AAD),
    {Sealed1,
     Sealed2,
     crypto:crypto_one_time_aead(Decrypt, IV1, Sealed1, AAD),
     crypto:crypto_one_time_aead(Decrypt, IV2, Sealed2, AAD),
     crypto:crypto_one_time_aead(Decrypt, IV1, flip_last(Sealed1), AAD)}.

short_chacha_tag() ->
    Key = <<0:256>>,
    IV = <<0:96>>,
    Plain = <<1, 2, 3>>,
    AAD = <<"short tag aad">>,
    {Ciphertext, Tag} = crypto:crypto_one_time_aead(
                           chacha20_poly1305, Key, IV, Plain, AAD, 1, true),
    {Ciphertext,
     Tag,
     crypto:crypto_one_time_aead(chacha20_poly1305, Key, IV,
                                 Ciphertext, AAD, Tag, false),
     crypto:crypto_one_time_aead(chacha20_poly1305, Key, IV,
                                 Ciphertext, AAD, flip_last(Tag), false)}.

flip_last(Bytes) ->
    PrefixLength = byte_size(Bytes) - 1,
    <<Prefix:PrefixLength/binary, Last:8>> = Bytes,
    <<Prefix/binary, (Last bxor 1):8>>.
