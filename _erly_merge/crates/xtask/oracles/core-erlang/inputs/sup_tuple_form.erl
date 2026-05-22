%% Curated oracle input: sup_tuple_form.erl
%% Exercises legacy 6-tuple child spec form with multiple children.
%% Used by rizer-childspec tests (ADR 0010 oracle inheritance).
-module(sup_tuple_form).
-behaviour(supervisor).
-export([init/1]).

init(_Args) ->
    SupFlags = {one_for_all, 3, 30},
    ChildSpecs = [
        {worker_a, {my_worker, start_link, []}, permanent, 5000, worker, [my_worker]},
        {worker_b, {another_worker, start_link, [arg1]}, transient, brutal_kill, worker, dynamic}
    ],
    {ok, {SupFlags, ChildSpecs}}.
