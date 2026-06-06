%% tcp_active_with_trap_waiting.erl
%%
%% Tests active-mode socket delivery when there's a background TrapWaiting process.
%% This reproduces the structural condition of the inets probe:
%%   - One process TrapWaiting (like httpd_acceptor waiting for the next connection)
%%   - Two active-mode sockets (client + server) doing a round-trip
%%
%% The TrapWaiting background process calls gen_tcp:accept with a long timeout,
%% keeping it in TrapWaiting state. This is the key structural condition that
%% triggers the drive_until_exit sleep-retry loop in the scheduler.
-module(tcp_active_with_trap_waiting).
-export([run/0, bg_acceptor/2]).

%% Background acceptor loop: accepts first connection, then waits forever.
%% This function is module-level so gen_tcp:accept is NOT a top-level tail call.
bg_acceptor(ListenSock, Parent) ->
    %% First accept: gets the background connection.
    case gen_tcp:accept(ListenSock, 30000) of
        {ok, _Sock} ->
            Parent ! bg_accepted_first,
            %% Second accept: waits forever (25 seconds >> test duration).
            %% This is a REGULAR call (not tail) because of the case expression.
            _Result = (catch gen_tcp:accept(ListenSock, 25000)),
            ok;
        {error, Reason} ->
            Parent ! {bg_accept_failed, Reason}
    end.

run() ->
    %% Background listener: will be stuck in TrapWaiting for the duration.
    {ok, BgListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, BgPort} = inet:port(BgListenSock),

    %% Spawn the background acceptor.
    Self = self(),
    spawn(?MODULE, bg_acceptor, [BgListenSock, Self]),

    %% Connect to the background listener briefly, to unblock its first accept.
    spawn(fun() ->
        {ok, C} = gen_tcp:connect("127.0.0.1", BgPort, [binary], 5000),
        gen_tcp:close(C)
    end),
    receive
        bg_accepted_first -> ok;
        {bg_accept_failed, R} -> error({bg_accept_failed, R})
    after 5000 ->
        error(bg_accept_timeout)
    end,

    %% Now do the active-mode TCP test WITH the background TrapWaiting process.
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    spawn(fun() ->
        {ok, CSock} = gen_tcp:connect("127.0.0.1", Port, [binary, {packet, 0}, {active, false}], 5000),
        ok = gen_tcp:send(CSock, <<"REQUEST">>),
        ok = inet:setopts(CSock, [{active, once}]),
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

    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),
    gen_tcp:close(ListenSock),

    ok = inet:setopts(Accepted, [{active, once}]),

    receive
        {tcp, Accepted, <<"REQUEST">>} ->
            ok = gen_tcp:send(Accepted, <<"RESPONSE">>),
            gen_tcp:close(Accepted);
        {tcp, Accepted, Other2} ->
            error({unexpected_request, Other2});
        {tcp_closed, Accepted} ->
            error(server_tcp_closed_before_request);
        Other3 ->
            error({server_unexpected, Other3})
    after 5000 ->
        error(server_timeout_waiting_for_request)
    end,

    receive
        {client_got, <<"RESPONSE">>} -> ok;
        {client_got, UnexpResp} -> error({unexpected_response, UnexpResp});
        {client_unexpected, Msg} -> error({client_unexpected_msg, Msg});
        client_timeout -> error(client_timeout_waiting_for_response)
    after 5000 ->
        error(main_timeout_waiting_for_client)
    end,

    gen_tcp:close(BgListenSock),
    ok.
