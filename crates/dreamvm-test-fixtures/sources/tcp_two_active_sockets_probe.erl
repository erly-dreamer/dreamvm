%% tcp_two_active_sockets_probe.erl
%%
%% Tests two simultaneous active-mode sockets.
%% Both a client socket and a server socket use {active, once} at the same time.
%% This mirrors the httpc_handler + httpd_request_handler scenario in inets.
%%
%% Scenario:
%%   1. Main process listens on a port
%%   2. Client process connects, sends "REQUEST", arms {active, once}
%%   3. Main process accepts, arms {active, once} on server socket
%%   4. Server socket receives "REQUEST" -> sends "RESPONSE" -> closes
%%   5. Client socket receives "RESPONSE"
-module(tcp_two_active_sockets_probe).
-export([run/0]).

run() ->
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    Self = self(),
    _ClientPid = spawn(fun() ->
        {ok, CSock} = gen_tcp:connect("127.0.0.1", Port, [binary, {packet, 0}, {active, false}], 5000),
        ok = gen_tcp:send(CSock, <<"REQUEST">>),
        ok = inet:setopts(CSock, [{active, once}]),

        %% Client waits for the response.
        receive
            {tcp, CSock, Data} ->
                Self ! {client_got, Data};
            {tcp_closed, CSock} ->
                Self ! {client_got, closed};
            Other ->
                Self ! {client_unexpected, Other}
        after 5000 ->
            Self ! client_timeout
        end,
        gen_tcp:close(CSock)
    end),

    %% Main process accepts the connection.
    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),
    gen_tcp:close(ListenSock),

    %% Arm {active, once} on the server socket too.
    ok = inet:setopts(Accepted, [{active, once}]),

    %% Server waits for the request via active-once.
    receive
        {tcp, Accepted, <<"REQUEST">>} ->
            ok = gen_tcp:send(Accepted, <<"RESPONSE">>),
            gen_tcp:close(Accepted);
        {tcp, Accepted, Other} ->
            error({unexpected_request, Other});
        {tcp_closed, Accepted} ->
            error(server_tcp_closed_before_request);
        Other ->
            error({server_unexpected, Other})
    after 5000 ->
        error(server_timeout_waiting_for_request)
    end,

    %% Wait for client result.
    receive
        {client_got, <<"RESPONSE">>} -> ok;
        {client_got, UnexpResp} -> error({unexpected_response, UnexpResp});
        {client_unexpected, Msg} -> error({client_unexpected_msg, Msg});
        client_timeout -> error(client_timeout_waiting_for_response);
        Other2 -> error({unexpected_main_msg, Other2})
    after 5000 ->
        error(main_timeout_waiting_for_client)
    end,

    ok.
