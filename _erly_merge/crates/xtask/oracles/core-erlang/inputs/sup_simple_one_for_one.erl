%% Curated oracle input: sup_simple_one_for_one.erl
%% Exercises simple_one_for_one with one template child and modules=>dynamic.
%% Used by rizer-childspec tests (ADR 0010 oracle inheritance).
-module(sup_simple_one_for_one).
-behaviour(supervisor).
-export([init/1]).

init(_Args) ->
    SupFlags = #{strategy => simple_one_for_one},
    ChildSpecs = [
        #{id => dynamic_child,
          start => {my_worker, start_link, []},
          modules => dynamic}
    ],
    {ok, {SupFlags, ChildSpecs}}.
