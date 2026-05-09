%% spec_narrowed_v2.erl -- v2 of the spec-narrowed fixture pair.
%%
%% Spec narrowed from `integer()` to `pos_integer()`.
%% Expected: SpecParameterNarrowed finding, Verdict::Risky.
-module(spec_narrowed_v1).

-export([f/1]).

-vsn(2).

-spec f(pos_integer()) -> ok.
f(_X) -> ok.
