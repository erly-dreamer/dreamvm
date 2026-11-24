%% Pinned OTP 29.0.5 cipher table and its missing generic `aes_ofb` alias.
%% OTP exposes only the keyed aes_{128,192,256}_ofb providers, omits aes_ofb
%% from crypto:supports(ciphers), and rejects it at provider lookup.
-module(crypto_aes_ofb_oracle).
-export([run/0]).

run() ->
    Ciphers = lists:sort(crypto:supports(ciphers)),
    Key = <<0:128>>,
    IV = <<0:128>>,
    {erlang:phash2(Ciphers),
     length(Ciphers),
     lists:member(aes_ofb, Ciphers),
     caught(fun() -> crypto:crypto_one_time(aes_ofb, Key, IV, <<"abc">>, true) end),
     caught(fun() -> crypto:crypto_init(aes_ofb, Key, IV, true) end),
     crypto:crypto_one_time(aes_128_ofb, Key, IV, <<"abc">>, true)}.

caught(Fun) ->
    try Fun() catch Class:Reason -> {Class, Reason} end.
