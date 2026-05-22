%% Curated oracle input: sup_supervisor_child.erl
%% Exercises the shutdown default for type=>supervisor children.
%% - child_a: type=>supervisor, shutdown OMITTED -> default infinity.
%% - child_b: type=>worker (default), shutdown OMITTED -> default 5000.
%% Used by rizer-childspec tests (B1: shutdown-default for supervisor type).
-module(sup_supervisor_child).
-behaviour(supervisor).
-export([init/1]).

init(_Args) ->
    SupFlags = #{strategy => one_for_one},
    ChildSpecs = [
        #{id => child_a,
          start => {my_subsup, start_link, []},
          type => supervisor},
        #{id => child_b,
          start => {my_worker, start_link, []}}
    ],
    {ok, {SupFlags, ChildSpecs}}.
