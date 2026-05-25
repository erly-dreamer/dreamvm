%% Curated oracle input: sup_significant.erl
%% Exercises the `significant` map-form field added in OTP 24 alongside
%% `auto_shutdown`. Three children: explicit true, explicit false, and
%% absent (default false).
%% Used by rizer-childspec tests (ADR 0010 oracle inheritance).
-module(sup_significant).
-behaviour(supervisor).
-export([init/1]).

init(_Args) ->
    SupFlags = #{strategy => one_for_one,
                 auto_shutdown => any_significant,
                 intensity => 5, period => 10},
    ChildSpecs = [
        #{id => sig_true,
          start => {sig_worker, start_link, []},
          restart => transient,
          shutdown => 5000,
          type => worker,
          modules => [sig_worker],
          significant => true},
        #{id => sig_false,
          start => {plain_worker, start_link, []},
          restart => permanent,
          shutdown => 5000,
          type => worker,
          modules => [plain_worker],
          significant => false},
        #{id => sig_default,
          start => {default_worker, start_link, []},
          restart => permanent,
          shutdown => 5000,
          type => worker,
          modules => [default_worker]}
    ],
    {ok, {SupFlags, ChildSpecs}}.
