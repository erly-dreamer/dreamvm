%% Exercises: case_end (raise {case_clause, V} when no arm matches).
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab case_end/1
%% Semantics: c_p->fvalue = Src; c_p->freason = EXC_CASE_CLAUSE;
-module(case_end_test).
-export([test/1]).

%% Returns 'a' or 'b' for known atoms; raises case_clause otherwise.
test(a) -> hit_a;
test(b) -> hit_b.
