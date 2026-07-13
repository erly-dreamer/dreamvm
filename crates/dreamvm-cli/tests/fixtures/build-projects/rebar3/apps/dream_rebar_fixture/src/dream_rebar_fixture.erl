-module(dream_rebar_fixture).
-export([answer/0]).

answer() -> dream_rebar_dep:answer().
