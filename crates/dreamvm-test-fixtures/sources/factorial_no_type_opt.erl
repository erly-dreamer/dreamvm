%% Type-chunk plumbing control fixture (dreamvm-ir Step 1).
%%
%% Identical factorial logic to factorial.erl, but compiled with
%% `-compile([no_type_opt])` so the compiler's type-based optimisation pass
%% (`beam_ssa_type`) never runs. The emitted `.beam` therefore carries NO
%% `z=5` typed-register operands (its `Type` chunk is just the mandatory
%% any-type sentinel), so lowering produces an EMPTY operand-type-fact side
%% table. Paired with factorial.beam (same source, type-opt ON), this proves
%% the fact table is a pure overlay: identical arithmetic, facts present vs
%% absent, and the module still lowers and runs correctly.
-module(factorial_no_type_opt).
-compile([no_type_opt]).
-export([fact/1]).

fact(0) -> 1;
fact(N) when is_integer(N), N > 0 -> N * fact(N - 1).
