%%% gizmo top supervisor: one_for_one.
%%%
%%% Holds four children, each a distinct OTP behaviour, so a crash in one
%%% leaves the siblings untouched (the one_for_one contract):
%%%   - gizmo_events : a gen_event manager (started first so handlers can
%%%                    attach before the server emits to them).
%%%   - gizmo_state  : a gen_statem.
%%%   - gizmo_server : a gen_server.
%%%   - gizmo_workers_sup : a nested rest_for_one supervisor (its own contract
%%%                    is exercised separately).
-module(gizmo_sup).
-behaviour(supervisor).

-export([start_link/0, init/1]).

start_link() ->
    supervisor:start_link({local, ?MODULE}, ?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one,
                 intensity => 5,
                 period => 10},
    Children =
        [#{id => gizmo_events,
           start => {gizmo_events, start_link, []},
           restart => permanent,
           type => worker},
         #{id => gizmo_state,
           start => {gizmo_state, start_link, []},
           restart => permanent,
           type => worker},
         #{id => gizmo_server,
           start => {gizmo_server, start_link, []},
           restart => permanent,
           type => worker},
         #{id => gizmo_workers_sup,
           start => {gizmo_workers_sup, start_link, []},
           restart => permanent,
           type => supervisor}],
    {ok, {SupFlags, Children}}.
