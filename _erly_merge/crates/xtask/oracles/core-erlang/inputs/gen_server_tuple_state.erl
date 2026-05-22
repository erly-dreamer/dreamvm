%% Curated oracle input: gen_server_tuple_state.erl
%% A gen_server whose init/1 returns {ok, {state_a, 0}} -- a literal 2-tuple
%% state. The child-spec extractor must NOT identify this as a supervisor; the
%% inner 2-tuple's second element (integer 0) is not a list. The fully-literal
%% form is intentional: it exercises the Cerl::Literal path where the shape
%% check (B2) must reject the non-list second element.
-module(gen_server_tuple_state).
-behaviour(gen_server).
-export([init/1]).

init(_Args) ->
    {ok, {state_a, 0}}.
