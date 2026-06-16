%% tcp_active_once_probe.erl
%%
%% Minimal probe for active-mode socket delivery in the DREAM scheduler.
%%
%% The test:
%%   1. Listens on port 0 (OS picks a free port).
%%   2. Spawns a writer process that connects and sends "hello".
%%   3. Accepts the connection in the main process.
%%   4. Arms the accepted socket with {active, once}.
%%   5. Waits for {tcp, Socket, Data} message.
%%   6. Verifies Data == <<"hello">>.
%%
%% This exercises the full active-mode delivery path without the inets
%% complexity.
-module(tcp_active_once_probe).
-export([run/0]).

run() ->
    %% Step 1: listen on a free port.
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    %% Step 2: spawn a writer that connects and sends data.
    Self = self(),
    spawn(fun() ->
        {ok, Sock} = gen_tcp:connect("127.0.0.1", Port, [binary]),
        ok = gen_tcp:send(Sock, <<"hello">>),
        Self ! writer_done,
        gen_tcp:close(Sock)
    end),

    %% Step 3: accept the connection.
    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),

    %% Step 4: arm with {active, once}.
    ok = inet:setopts(Accepted, [{active, once}]),

    %% Step 5: wait for the data. writer_done is a confirmation from a
    %% separate process and is not ordered relative to the active socket
    %% message, so tolerate it before the TCP data arrives.
    WaitForTcp = fun Loop() ->
        receive
        {tcp, Accepted, <<"hello">>} ->
            ok;
        {tcp, Accepted, Other} ->
            error({unexpected_data, Other});
        {tcp_closed, Accepted} ->
            error(tcp_closed_before_data);
        writer_done ->
            Loop();
        Other ->
            error({unexpected_message, Other})
        after 5000 ->
            error(timeout_waiting_for_tcp_data)
        end
    end,
    ok = WaitForTcp(),

    %% Step 6: wait for writer confirmation.
    receive
        writer_done -> ok
    after 1000 -> ok
    end,

    gen_tcp:close(Accepted),
    gen_tcp:close(ListenSock),
    ok.
