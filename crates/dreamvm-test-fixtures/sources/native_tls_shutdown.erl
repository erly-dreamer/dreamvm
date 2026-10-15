%% The SDK caller keeps one real OTP TLS connection in its own dictionary.
-module(native_tls_shutdown).
-export([open/0, close/0]).

open() ->
    receive
        PeerPort ->
            {ok, Socket} = ssl:connect(
                {127, 0, 0, 1}, PeerPort,
                [binary, {active, false}, {verify, verify_none},
                 {versions, ['tlsv1.3']}], 5000),
            put(native_shutdown_tls, Socket),
            ok = ssl:send(Socket, <<1>>),
            self()
    end.

close() ->
    ok = ssl:close(erase(native_shutdown_tls)),
    self().
