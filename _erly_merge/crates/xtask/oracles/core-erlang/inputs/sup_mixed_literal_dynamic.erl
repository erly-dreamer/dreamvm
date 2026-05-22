%% Curated oracle input: sup_mixed_literal_dynamic.erl
%% Exercises the Cons-spine child list case (S2).
%% Two literal children + one child built from a variable (non-literal).
%% The OTP compiler does NOT fold the list to a single c_literal because
%% one element is non-literal; the result is a Cons-spine in Core Erlang.
%% Expected: 2 literal ChildSpecs extracted, completeness Partial.
-module(sup_mixed_literal_dynamic).
-behaviour(supervisor).
-export([init/1]).

init(ExtraChild) ->
    SupFlags = #{strategy => one_for_one},
    ChildSpecs = [
        #{id => worker_a,
          start => {my_worker, start_link, []},
          restart => permanent,
          shutdown => 5000,
          type => worker,
          modules => [my_worker]},
        ExtraChild,
        #{id => worker_b,
          start => {other_worker, start_link, [arg1]},
          restart => transient,
          shutdown => brutal_kill,
          type => worker,
          modules => [other_worker]}
    ],
    {ok, {SupFlags, ChildSpecs}}.
