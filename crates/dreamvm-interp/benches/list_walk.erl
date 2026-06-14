%% Self-contained recursive list traversal -- no external module deps.
%%
%% Exercises exactly the read-only / element-extract opcodes the per-opcode
%% clone-elimination lever targets: is_nonempty_list / is_nil guards (head
%% match), get_list / get_hd / get_tl (cons destructure), is_integer guard,
%% and small-integer arith. `sum(List)` folds a list to an integer; `build(N)`
%% constructs an N-element list (put_list) so the bench owns its input.
-module(list_walk).
-export([sum/1, build/1, sum_built/1]).

build(0) -> [];
build(N) when is_integer(N), N > 0 -> [N | build(N - 1)].

sum(L) -> sum(L, 0).

sum([], Acc) -> Acc;
sum([H | T], Acc) when is_integer(H) -> sum(T, Acc + H).

%% One-shot: build then sum, so the bench passes a single integer arg.
sum_built(N) -> sum(build(N)).
