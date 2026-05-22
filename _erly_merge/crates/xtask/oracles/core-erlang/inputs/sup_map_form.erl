%% Curated oracle input: sup_map_form.erl
%% Exercises map-form child specs with explicit values for all fields.
%% Used by rizer-childspec tests (ADR 0010 oracle inheritance).
-module(sup_map_form).
-behaviour(supervisor).
-export([init/1]).

init(_Args) ->
    SupFlags = #{strategy => one_for_one, intensity => 5, period => 10},
    ChildSpecs = [
        #{id => worker_a,
          start => {my_worker, start_link, []},
          restart => permanent,
          shutdown => 5000,
          type => worker,
          modules => [my_worker]},
        #{id => worker_b,
          start => {other_worker, start_link, [arg1]},
          restart => transient,
          shutdown => brutal_kill,
          type => worker,
          modules => [other_worker]}
    ],
    {ok, {SupFlags, ChildSpecs}}.
