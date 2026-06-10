%% Curated oracle input: sup_partial_tuple_cerl.erl
%% Exercises the partial-Cerl Tuple(6) arm in extract_one_spec_from_cerl.
%%
%% A dynamic Id forces the 6-tuple into a Cerl::Tuple node (not folded to
%% a Term::Tuple literal). The OTP compiler SSA-names the tuple via a
%% `c_let` wrapper, so the cons-spine head is a `Cerl::Var` bound to the
%% Cerl::Tuple in the surrounding let-env. The extractor must env-resolve
%% the head before matching to reach the partial-Cerl::Tuple(6) arm and
%% produce a ChildSpec with `id=Unknown` (dynamic) and other fields Known.
-module(sup_partial_tuple_cerl).
-behaviour(supervisor).
-export([init/1]).

init(Id) ->
    Specs = [
        {Id,
         {my_worker, start_link, []},
         permanent,
         5000,
         worker,
         [my_worker]}
    ],
    {ok, {{one_for_one, 0, 1}, Specs}}.
