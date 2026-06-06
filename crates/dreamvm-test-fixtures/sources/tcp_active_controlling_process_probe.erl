%% tcp_active_controlling_process_probe.erl
%%
%% Tests gen_tcp:controlling_process/2 + active-mode delivery.
%%
%% The key scenario from inets step 4:
%%   - Acceptor accepts a socket (owner = acceptor)
%%   - Acceptor transfers socket to handler via controlling_process/2
%%   - Handler arms {active, once}
%%   - Handler receives {tcp, ...}
%%
%% This mirrors the httpd_acceptor -> httpd_request_handler handoff.
-module(tcp_active_controlling_process_probe).
-export([run/0]).

run() ->
    %% Step 1: listen on a free port.
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    %% Step 2: spawn the handler that will receive data.
    Self = self(),
    HandlerPid = spawn(fun() ->
        receive
            {socket_ready, Sock} ->
                ok = inet:setopts(Sock, [{active, once}]),
                receive
                    {tcp, Sock, Data} ->
                        Self ! {handler_got, Data};
                    {tcp_closed, Sock} ->
                        Self ! {handler_got, closed};
                    Other ->
                        Self ! {handler_unexpected, Other}
                after 5000 ->
                    Self ! handler_timeout
                end
        after 5000 ->
            Self ! handler_setup_timeout
        end
    end),

    %% Step 3: spawn writer.
    spawn(fun() ->
        {ok, Sock} = gen_tcp:connect("127.0.0.1", Port, [binary]),
        ok = gen_tcp:send(Sock, <<"world">>),
        gen_tcp:close(Sock)
    end),

    %% Step 4: accept (acceptor is self/main process).
    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),

    %% Step 5: transfer control to the handler.
    ok = gen_tcp:controlling_process(Accepted, HandlerPid),

    %% Step 6: notify handler that socket is ready.
    HandlerPid ! {socket_ready, Accepted},

    %% Step 7: wait for handler result.
    receive
        {handler_got, <<"world">>} ->
            ok;
        {handler_got, Other} ->
            error({unexpected_data, Other});
        {handler_unexpected, Msg} ->
            error({handler_unexpected_message, Msg});
        handler_timeout ->
            error(handler_timeout_waiting_for_tcp);
        handler_setup_timeout ->
            error(handler_setup_timeout)
    after 5000 ->
        error(main_timeout_waiting_for_handler)
    end,

    gen_tcp:close(ListenSock),
    ok.
