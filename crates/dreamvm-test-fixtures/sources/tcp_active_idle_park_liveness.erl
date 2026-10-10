%% tcp_active_idle_park_liveness.erl
%%
%% Active-mode socket delivery liveness when the owner genuinely parks idle.
%%
%% The TLS-acceptor liveness fix (scheduler idle parks now wake on async-trap
%% completion) left a DISTINCT, related seam filed in the backlog: the
%% active-mode socket reader path. This fixture pins that seam under the real
%% `Scheduler::run_entry` loop, the exact idle path that exposed the acceptor
%% bug, and which `BootExecutor`'s `has_trap_waiting` 1 ms re-poll masks.
%%
%% Shape (mirrors the OTP 29.0.5 differential `active_idle_diff`):
%%   1. Listen on port 0, accept one connection.
%%   2. The peer connects and waits for the owner to arm active-once.
%%      It then delays ~800 ms before sending, so the owner, armed
%%      `{active, once}` and blocked in `receive`, has
%%      drained the run queue and the scheduler has parked idle
%%      (`park_until_next_timer` / `park_for_io`).
%%   3. The owner must receive `{tcp, S, <<"late">>}` PROMPTLY after the peer
%%      sends, well under its 4000 ms receive timeout. A liveness gap (the
%%      reader push not poking the per-VM socket-delivery waker, or the idle
%%      park not listening for it) would stall delivery until the 4000 ms timer
%%      fired -> `error(active_once_idle_timeout)`. Successful delivery returns
%%      monotonic milliseconds spent in the active receive, excluding setup.
%%
%% The `connected` self-ping is drained BEFORE arming `{active, once}` so it
%% cannot keep the run queue hot across the idle window, the owner is truly
%% idle while the peer delays.
%%
%% OTP 29.0.5 differential (ADR 0008): VERDICT {delivered, ~800}, delivery
%% tracks the peer's send, never the 4000 ms `after`. DREAM must match the
%% measured active receive window.
-module(tcp_active_idle_park_liveness).
-export([run/0]).

run() ->
    {ok, ListenSock} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(ListenSock),

    Self = self(),
    %% Inline sleeps via `receive after` keep the fixture self-contained, no
    %% `timer` module dependency, so it runs under the bare `run_entry`
    %% scheduler that loads only this module. The `after` itself exercises the
    %% receive-timer wheel, which is fine: the writer is a separate process, so
    %% the OWNER still parks idle during the writer's pre-send delay.
    Sleep = fun(Ms) -> receive after Ms -> ok end end,
    Peer = spawn(fun() ->
        {ok, Sock} = gen_tcp:connect("127.0.0.1", Port, [binary]),
        Self ! connected,
        %% Delay so the owner genuinely parks idle in its active-once receive
        %% (no other runnable work for the owner; the scheduler must park).
        receive begin_delay -> ok end,
        Sleep(800),
        ok = gen_tcp:send(Sock, <<"late">>),
        Sleep(200),
        gen_tcp:close(Sock)
    end),

    {ok, Accepted} = gen_tcp:accept(ListenSock, 5000),

    %% Drain the writer's "connected" ping FIRST so it does not keep the run
    %% queue hot across the idle window.
    receive
        connected -> ok
    after 2000 ->
        ok
    end,

    %% Arm active-once, then park in a long receive.
    %% The peer starts its unchanged delay only after the owner arms the socket.
    %% Once that peer parks, the scheduler has no runnable work and must park
    %% idle.
    ok = inet:setopts(Accepted, [{active, once}]),
    ReceiveStarted = erlang:monotonic_time(millisecond),
    Peer ! begin_delay,
    Result =
        receive
            {tcp, Accepted, <<"late">>} ->
                erlang:monotonic_time(millisecond) - ReceiveStarted;
            {tcp, Accepted, Other} ->
                error({unexpected_data, Other});
            {tcp_closed, Accepted} ->
                error(tcp_closed_before_data);
            Msg ->
                error({unexpected_message, Msg})
        after 4000 ->
            error(active_once_idle_timeout)
        end,

    gen_tcp:close(Accepted),
    gen_tcp:close(ListenSock),
    Result.
