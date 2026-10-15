%% Live resources retained by the same native caller until VM shutdown.
-module(native_resource_shutdown).
-export([open/0, open/1]).

open() ->
    receive
        Arguments -> open(Arguments)
    end.

open({PeerPort, MarkerBytes}) ->
    {ok, Listener} = gen_tcp:listen(0, [{ip, {127, 0, 0, 1}},
                                      {active, false}]),
    {ok, ListenerPort} = inet:port(Listener),
    {ok, Socket} = gen_tcp:connect({127, 0, 0, 1}, PeerPort,
                                 [{active, false}], 5000),
    {ok, Datagram} = gen_udp:open(0, [{ip, {127, 0, 0, 1}},
                                    {active, false}]),
    {ok, DatagramPort} = inet:port(Datagram),
    Marker = binary_to_list(MarkerBytes),
    Program = "printf 'ready\\n'; cat >/dev/null; printf closed > \"$1\"",
    Port = open_port({spawn_executable, "/bin/sh"},
                     [binary, {line, 64}, exit_status,
                      {args, ["-c", Program, "resource-close", Marker]}]),
    receive
        {Port, {data, {eol, <<"ready">>}}} -> ok
    after 5000 ->
        error(port_readiness_timeout)
    end,
    put(native_shutdown_resources, {Listener, Socket, Datagram, Port}),
    Owner = self(),
    Owned = lists:all(fun(P) ->
        erlang:port_info(P, connected) =:= {connected, Owner}
    end, [Listener, Socket, Datagram, Port]),
    {ready, Owner, ListenerPort, DatagramPort, Owned}.
