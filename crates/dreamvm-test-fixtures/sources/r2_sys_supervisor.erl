%% R2 sys-chain fidelity fixture: a one_for_one supervisor over one child
%% gen_server (r2_sys_gen_server). Used to prove the supervisor leg of the
%% sys-chain: sys:get_status/1 on a supervisor returns the 5-element status
%% shape (SysState running|suspended), suspend/resume round-trip, and
%% sys:change_code/4 dispatches supervisor:code_change/3 (which re-invokes
%% this module's init/1 and diffs child specs).
%%
%% OTP source (pinned 29.0.1):
%%   supervisor:code_change/3 (lib/stdlib/src/supervisor.erl:1325) calls
%%   (State#state.module):init(State#state.args), then set_flags + diffs the
%%   child specs via update_childspec/2. An unchanged spec returns {ok, State}.
%%   supervisor is itself a gen_server, so its sys-message handling is the same
%%   handle_system_msg path as gen_server.
-module(r2_sys_supervisor).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 5, period => 5},
    ChildSpec = #{id => child,
                  start => {r2_sys_gen_server, start_link, []},
                  restart => permanent,
                  shutdown => 5000,
                  type => worker,
                  modules => [r2_sys_gen_server]},
    {ok, {SupFlags, [ChildSpec]}}.
