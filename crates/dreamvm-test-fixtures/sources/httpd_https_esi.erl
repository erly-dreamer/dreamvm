%% mod_esi callback for the `httpd_https_probe` HTTPS differential probe.
%%
%% `hello/3` is the OTP `mod_esi` "erl scheme" callback signature
%% (`Mod:Func(SessionID, Env, Input)`). It delivers a small dynamic body over
%% the TLS socket via `mod_esi:deliver/2`, proving the mod_esi dynamic-response
%% path works over the essl (TLS) socket_type exactly as it does over plain TCP.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/src/http_server/
%% mod_esi.erl (the erl_scheme `deliver/2` chunked-output path).
-module(httpd_https_esi).
-export([hello/3]).

hello(SessionID, _Env, _Input) ->
    mod_esi:deliver(SessionID, [
        "Content-Type: text/plain\r\n\r\n",
        "esi-dynamic-over-tls"
    ]).
