%% Curated oracle input: sup_seq_body.erl
%% Exercises a supervisor init/1 that has a side-effect expression
%% (process_flag/2) before the {ok, {SupFlags, ChildSpecs}} return.
%% The OTP compiler emits a c_seq node wrapping the call as arg and the
%% let-chain continuation as body.  Without a Cerl::Seq arm the extractor
%% silently falls through and returns None.
%% Used by erly-childspec tests (ADR 0010 oracle inheritance).
-module(sup_seq_body).
-behaviour(supervisor).
-export([init/1]).

init(_Args) ->
    process_flag(trap_exit, true),
    SupFlags = #{strategy => one_for_one, intensity => 1, period => 5},
    ChildSpecs = [
        #{id => worker_a,
          start => {my_worker, start_link, []},
          restart => permanent,
          shutdown => 5000,
          type => worker,
          modules => [my_worker]}
    ],
    {ok, {SupFlags, ChildSpecs}}.
