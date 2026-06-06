%% inets_with_active_check.erl
%%
%% Verifies that active-mode socket delivery works WITHIN the inets boot context.
%% This is a diagnostic probe: after starting inets/httpd, it performs a simple
%% direct TCP active-mode round-trip (NOT via httpc) to verify the mechanism works.
%%
%% If this probe passes but the httpc round-trip fails, the issue is specific to
%% how httpc/httpd uses sockets, not the general active-mode mechanism.
-module(inets_with_active_check).
-export([run/0]).

run() ->
    %% Step 1: start inets supervisor tree.
    {ok, _Started} = application:ensure_all_started(inets),

    %% Step 2: start httpd on a free port.
    {ok, _Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-probe"},
        {server_root, "/tmp"},
        {document_root, "/tmp"},
        {mime_types, [{"html", "text/html"}, {"htm", "text/html"}]},
        {modules, [mod_get, mod_head]}
    ]),

    %% Step 3: direct active-mode TCP test (bypassing httpc).
    %% This verifies that the socket delivery mechanism works in this context.
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    Self = self(),
    spawn(fun() ->
        {ok, CSock} = gen_tcp:connect("127.0.0.1", Port, [binary, {packet, 0}, {active, false}], 5000),
        ok = gen_tcp:send(CSock, <<"PING">>),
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
        {tcp, Accepted, <<"PING">>} ->
            ok = gen_tcp:send(Accepted, <<"PONG">>),
            gen_tcp:close(Accepted);
        {tcp, Accepted, Other2} ->
            error({unexpected_ping, Other2});
        {tcp_closed, Accepted} ->
            error(server_closed_before_ping);
        Other3 ->
            error({server_unexpected, Other3})
    after 5000 ->
        error(server_timeout)
    end,

    receive
        {client_got, <<"PONG">>} ->
            io:format("inets_with_active_check: PASS (active-mode works within inets context)~n"),
            ok;
        {client_got, UnexpData} ->
            error({unexpected_data, UnexpData});
        {client_unexpected, Msg} ->
            error({client_unexpected_msg, Msg});
        client_timeout ->
            error(client_timeout)
    after 5000 ->
        error(main_timeout)
    end.
