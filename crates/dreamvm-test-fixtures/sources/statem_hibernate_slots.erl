%% gen_statem composed stress probe: same-slot multi-timeout ordering, an
%% immediate next_event vs zero-deadline timeouts, and hibernate-then-timeout.
%%
%% In state `s`, the `arm` event sets THREE distinct zero-deadline generic
%% timeouts {timeout,t1|t2|t3} plus an {next_event, internal, ne}. The ordering
%% contract: the next_event drains first (front-inserted), then the three
%% zero-deadline timeouts fire in the order they were SET (t1, t2, t3) -- a
%% same-slot multi-timeout ordering that a naive timer wheel could reorder.
%%
%% The `hib` event arms a real-deadline {timeout, late} (30ms) and returns the
%% `hibernate` action. The process hibernates; the late timeout must still wake
%% it and fire. This exercises the just-landed monitor/hibernate interaction on
%% DREAM's timer + selective-receive path.
%%
%% gen_statem runs as OTP stdlib bytecode, so a divergence routes into DREAM's
%% timer / message-ordering / selective-receive BIFs. Self-asserts the
%% OTP-29.0.1 trace and returns `pass`.
%%
%% OTP 29.0.1 ground truth (escript oracle, trace/0):
%%   [armed, {internal,ne},
%%    {tmo,t1,t1c}, {tmo,t2,t2c}, {tmo,t3,t3c},
%%    hibernating, {tmo,late,latec}]
%%
%% OTP citations (lib/stdlib/src/gen_statem.erl):
%%   generic {timeout, Name} action  -- :1188
%%   next_event prepended            -- :802-804
%%   hibernate action                -- :1213 (loop_state_callback hibernate arm)
-module(statem_hibernate_slots).
-behaviour(gen_statem).

-export([run/0, trace/0]).
-export([init/1, callback_mode/0, terminate/3, s/3]).

run() ->
    case trace() =:= expected() of
        true -> pass;
        false -> {fail, trace(), expected()}
    end.

expected() ->
    [armed,
     {internal, ne},
     {tmo, t1, t1c}, {tmo, t2, t2c}, {tmo, t3, t3c},
     hibernating,
     {tmo, late, latec}].

trace() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, arm),
    ok = gen_statem:call(Pid, sync),
    gen_statem:cast(Pid, hib),
    sleep(60),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    collect().

sleep(Ms) -> receive after Ms -> ok end.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 200 -> []
    end.

init(P) -> {ok, s, P}.
callback_mode() -> state_functions.
terminate(_R, _S, _D) -> ok.

s(cast, arm, P) ->
    P ! {trace, armed},
    {keep_state, P, [{next_event, internal, ne},
                     {{timeout, t1}, 0, t1c},
                     {{timeout, t2}, 0, t2c},
                     {{timeout, t3}, 0, t3c}]};
s(internal, ne, P) ->
    P ! {trace, {internal, ne}},
    {keep_state, P};
s({timeout, Name}, C, P) ->
    P ! {trace, {tmo, Name, C}},
    {keep_state, P};
s(cast, hib, P) ->
    P ! {trace, hibernating},
    {keep_state, P, [{{timeout, late}, 30, latec}, hibernate]};
s({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s(_T, _C, P) ->
    {keep_state, P}.
