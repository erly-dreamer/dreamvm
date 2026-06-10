%% Curated oracle input: sup_partial_map_cerl.erl
%% Exercises the partial-Cerl Map arm in extract_one_spec_from_cerl.
%%
%% A dynamic shutdown value forces the map into a Cerl::Map node (not
%% folded by the compiler to a single Term::Map literal). The OTP compiler
%% then SSA-names the map via a `c_let` wrapper, so the cons-spine head is
%% a `Cerl::Var` bound to the Cerl::Map in the surrounding let-env. The
%% extractor must env-resolve the head before matching to reach the
%% partial-Cerl::Map arm and produce a ChildSpec with `shutdown=Unknown`
%% and other fields Known.
-module(sup_partial_map_cerl).
-behaviour(supervisor).
-export([init/1]).

init(Shutdown) ->
    SupFlags = #{strategy => one_for_one},
    ChildSpecs = [
        #{id => my_worker,
          start => {my_worker, start_link, []},
          restart => permanent,
          shutdown => Shutdown,
          type => worker,
          modules => [my_worker]}
    ],
    {ok, {SupFlags, ChildSpecs}}.
