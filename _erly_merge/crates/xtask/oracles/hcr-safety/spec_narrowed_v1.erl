%% spec_narrowed_v1.erl -- v1 of the spec-narrowed fixture pair.
%%
%% v1 accepts `integer()`; v2 narrows to `pos_integer()`.
%% Expected: SpecParameterNarrowed finding, Verdict::Risky.
-module(spec_narrowed_v1).

-export([f/1]).

-vsn(1).

-spec f(integer()) -> ok.
f(_X) -> ok.
