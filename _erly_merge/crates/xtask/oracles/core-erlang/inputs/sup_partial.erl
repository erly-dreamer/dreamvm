%% Curated oracle input: sup_partial.erl
%% Exercises partial completeness: one branch with a literal child spec,
%% one branch with a helper-function-built spec (non-literal, Unknown/Partial).
%% Used by rizer-childspec tests (ADR 0010 oracle inheritance).
-module(sup_partial).
-behaviour(supervisor).
-export([init/1]).

init(static) ->
    SupFlags = #{strategy => one_for_one},
    ChildSpecs = [
        #{id => worker_a, start => {my_worker, start_link, []}}
    ],
    {ok, {SupFlags, ChildSpecs}};
init(dynamic) ->
    %% Child spec list built by a helper -- non-literal, classified as
    %% Unknown by the static extractor, marking completeness Partial.
    ChildSpecs = build_specs(),
    {ok, {#{strategy => one_for_one}, ChildSpecs}}.

build_specs() ->
    [{worker_x, {my_worker, start_link, []}, permanent, 5000, worker, [my_worker]}].
