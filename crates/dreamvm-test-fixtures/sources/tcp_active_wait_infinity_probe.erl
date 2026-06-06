%% tcp_active_wait_infinity_probe.erl
%%
%% Tests active-mode delivery when the receiver uses 'receive ... after infinity'.
%% This mirrors the gen_server loop's 'after infinity' path.
-module(tcp_active_wait_infinity_probe).
-export([run/0]).

run() ->
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    Self = self(),
    spawn(fun() ->
        {ok, CSock} = gen_tcp:connect("127.0.0.1", Port, [binary, {packet, 0}, {active, false}], 5000),
        ok = gen_tcp:send(CSock, <<"REQUEST">>),
        ok = inet:setopts(CSock, [{active, once}]),

        %% Use 'receive ... after infinity' -- mirrors gen_server's loop.
        receive
            {tcp, CSock, Data} ->
                Self ! {client_got, Data};
            Other ->
                Self ! {client_unexpected, Other}
        after infinity ->
            Self ! client_never_fires
        end,
        gen_tcp:close(CSock)
    end),

    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),
    {ok, <<"REQUEST">>} = gen_tcp:recv(Accepted, 0, 5000),
    ok = gen_tcp:send(Accepted, <<"RESPONSE">>),
    gen_tcp:close(Accepted),
    gen_tcp:close(ListenSock),

    receive
        {client_got, <<"RESPONSE">>} -> ok;
        {client_got, Other} -> error({unexpected_response, Other});
        {client_unexpected, Msg} -> error({unexpected_msg, Msg});
        Other2 -> error({unexpected_main_msg, Other2})
    after 5000 ->
        error(timeout_waiting_for_client)
    end,

    ok.
