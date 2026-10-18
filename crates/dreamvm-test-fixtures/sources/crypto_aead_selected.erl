%% Deterministic public-wrapper crypto differential against pinned OTP 29.0.5.
%% Covers reusable AEAD state, direct data boundaries, and AES feedback modes.
-module(crypto_aead_selected).
-export([run/0, direct_data/0, feedback_modes/0]).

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

%% Separate functional entry leaves the original AEAD oracle unchanged.
%% Return complete values for a live pinned-OTP comparison, never only hashes.
direct_data() ->
    Boundary = [{Size, direct_data_case(binary:copy(<<7>>, Size))}
                || Size <- [0, 16, 20000, 20001]],
    Data = binary:copy(<<7>>, 16384),
    Bits = <<0:3, Data/binary, 0:5>>,
    <<_:3, BitView:16384/binary, _:5>> = Bits,
    Backing = <<8, Data/binary, 9>>,
    SubView = binary:part(Backing, 1, 16384),
    Nested = [<<1, 2>>, [3, [<<4, 5>>]] | <<6>>],
    {Boundary,
     {nested, direct_data_case(Nested)},
     {bit_syntax_view, direct_data_case(BitView)},
     {subbinary_view, direct_data_case(SubView)},
     direct_data_errors()}.

direct_data_case(Data) ->
    Key = <<0:128>>,
    IV = <<0:128>>,
    Flat = iolist_to_binary(Data),
    One = crypto:crypto_one_time(aes_128_ctr, Key, IV, Data, true),
    State = crypto:crypto_init(aes_128_ctr, Key, IV, true),
    First = crypto:crypto_update(State, Data),
    One = First,
    Second = crypto:crypto_update(State, Data),
    Both = crypto:crypto_one_time(aes_128_ctr, Key, IV,
                                 <<Flat/binary, Flat/binary>>, true),
    Both = <<First/binary, Second/binary>>,
    Final = crypto:crypto_final(State),
    <<>> = Final,
    {crypto:mac(hmac, sha256, <<"direct data key">>, Data),
     One, First, Second, Final, crypto:crypto_get_data(State)}.

direct_data_errors() ->
    Key = <<0:128>>,
    IV = <<0:128>>,
    LateTail = [binary:copy(<<7>>, 20001) | invalid_tail],
    State = crypto:crypto_init(aes_128_ctr, Key, IV, true),
    Before = crypto:crypto_get_data(State),
    Rejected = observe_data(update_late_tail,
                           fun() -> crypto:crypto_update(State, LateTail) end),
    Before = crypto:crypto_get_data(State),
    Good = crypto:crypto_update(State, <<1, 2, 3>>),
    Good = crypto:crypto_one_time(aes_128_ctr, Key, IV, <<1, 2, 3>>, true),
    [Rejected,
     observe_data(update_data_before_state,
                  fun() -> crypto:crypto_update(not_a_state, <<1:1>>) end),
     observe_data(one_time_data_before_options,
                  fun() -> crypto:crypto_one_time(aes_128_ctr, Key, IV,
                                                  LateTail, invalid_options) end),
     observe_data(one_time_data_before_cipher,
                  fun() -> crypto:crypto_one_time(invalid_cipher, Key, IV,
                                                  LateTail, true) end)].

%% AES feedback modes share the selected AES block-encryption helper. Exercise
%% every OTP key size with empty, partial, and multi-block byte streams, and
%% compare one-shot encryption with updates split at non-block boundaries.
feedback_modes() ->
    Ciphers = [{aes_128_cfb8, 16}, {aes_192_cfb8, 24}, {aes_256_cfb8, 32},
               {aes_128_cfb128, 16}, {aes_192_cfb128, 24}, {aes_256_cfb128, 32},
               {aes_128_ofb, 16}, {aes_192_ofb, 24}, {aes_256_ofb, 32}],
    DataCases = [<<>>, <<1, 2, 3, 4, 5, 6, 7>>, binary:copy(<<16#A5>>, 37)],
    [feedback_case(Cipher, KeyLength, Data)
     || {Cipher, KeyLength} <- Ciphers, Data <- DataCases].

feedback_case(Cipher, KeyLength, Data) ->
    #{key_length := KeyLength, iv_length := IVLength} = crypto:cipher_info(Cipher),
    Key = binary:copy(<<0>>, KeyLength),
    IV = binary:copy(<<0>>, IVLength),
    OneShot = crypto:crypto_one_time(Cipher, Key, IV, Data, true),
    State = crypto:crypto_init(Cipher, Key, IV, true),
    Size = byte_size(Data),
    FirstSize = min(1, Size),
    SecondSize = min(16, Size - FirstSize),
    FirstData = binary:part(Data, 0, FirstSize),
    SecondData = binary:part(Data, FirstSize, SecondSize),
    ThirdData = binary:part(Data, FirstSize + SecondSize,
                            Size - FirstSize - SecondSize),
    EncFirst = crypto:crypto_update(State, FirstData),
    EncSecond = crypto:crypto_update(State, SecondData),
    EncThird = crypto:crypto_update(State, ThirdData),
    OneShot = <<EncFirst/binary, EncSecond/binary, EncThird/binary>>,
    <<>> = crypto:crypto_final(State),
    Data = crypto:crypto_one_time(Cipher, Key, IV, OneShot, false),
    DecryptState = crypto:crypto_init(Cipher, Key, IV, false),
    FirstCipher = binary:part(OneShot, 0, FirstSize),
    SecondCipher = binary:part(OneShot, FirstSize, SecondSize),
    ThirdCipher = binary:part(OneShot, FirstSize + SecondSize,
                              Size - FirstSize - SecondSize),
    DecFirst = crypto:crypto_update(DecryptState, FirstCipher),
    DecSecond = crypto:crypto_update(DecryptState, SecondCipher),
    DecThird = crypto:crypto_update(DecryptState, ThirdCipher),
    Data = <<DecFirst/binary, DecSecond/binary, DecThird/binary>>,
    <<>> = crypto:crypto_final(DecryptState),
    {Cipher, KeyLength, Size, OneShot,
     EncFirst, EncSecond, EncThird, DecFirst, DecSecond, DecThird}.

observe_data(Label, Fun) ->
    try Fun() of
        Value -> {Label, value, Value}
    catch
        Class:Reason:Stack ->
            [{Module, Function, ArgsOrArity, _} | _] = Stack,
            Arity = case ArgsOrArity of
                        Args when is_list(Args) -> length(Args);
                        IntegerArity -> IntegerArity
                    end,
            {Label, Class, Reason, {Module, Function, Arity}}
    end.
