%% tcp_client_active_probe.erl
%%
%% Tests gen_tcp:connect/4 (4-arg form) + {active, once} + receive {tcp,...}.
%% This mirrors the httpc_handler scenario in inets step 4.
%%
%% The httpc_handler:
%%   1. Calls gen_tcp:connect/4 (4-arg, with timeout)
%%   2. Sends an HTTP request via gen_tcp:send/2
%%   3. Calls inet:setopts(Socket, [{active, once}])
%%   4. Calls gen_server:enter_loop (parks in receive)
%%   5. Receives {tcp, Socket, Data}
%%
%% This probe:
%%   1. Listens on a port
%%   2. Spawns a client that connects via gen_tcp:connect/4
%%   3. The client sends data
%%   4. The client arms {active, once} and waits for {tcp, ...}
%%   5. The main process accepts and sends back data
-module(tcp_client_active_probe).
-export([run/0]).

run() ->
    %% Step 1: listen on a free port.
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    %% Step 2: spawn the client (mimics httpc_handler).
    Self = self(),
    spawn(fun() ->
        %% Use gen_tcp:connect/4 (4-arg form with timeout), the same
        %% form that httpc_handler uses via http_transport:connect.
        {ok, CSock} = gen_tcp:connect("127.0.0.1", Port, [binary, {packet, 0}, {active, false}], 5000),

        %% Send data (like httpc_request:send sending the HTTP request).
        ok = gen_tcp:send(CSock, <<"REQUEST">>),

        %% Arm {active, once} (like httpc_handler calling activate_once).
        ok = inet:setopts(CSock, [{active, once}]),

        %% Wait for the response (like httpc_handler's gen_server:enter_loop receive).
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

    %% Step 3: accept the connection (mimics httpd_acceptor).
    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),

    %% Step 4: receive the client's request (mimics httpd reading the HTTP request).
    %% Use passive recv to get the client's data.
    {ok, _Request} = gen_tcp:recv(Accepted, 0, 5000),

    %% Step 5: send the response (mimics httpd sending the HTTP response).
    ok = gen_tcp:send(Accepted, <<"RESPONSE">>),
    gen_tcp:close(Accepted),

    %% Step 6: wait for client result.
    receive
        {client_got, <<"RESPONSE">>} ->
            ok;
        {client_got, Other} ->
            error({unexpected_client_data, Other});
        {client_unexpected, Msg} ->
            error({client_unexpected_message, Msg});
        client_timeout ->
            error(client_timeout_waiting_for_response)
    after 5000 ->
        error(main_timeout_waiting_for_client)
    end,

    gen_tcp:close(ListenSock),
    ok.
