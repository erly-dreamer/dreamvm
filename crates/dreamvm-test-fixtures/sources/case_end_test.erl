%% Exercises: func_info fall-through (raise function_clause when no
%% multi-clause function head matches). The compiler lowers the
%% pattern below to `select_val` + `func_info`, NOT to `case_end`.
%% OTP's `func_info` opcode raises `function_clause` on fall-through.
%%
%% OTP source: erts/emulator/beam/beam_emu.c OpCase(func_info)
%% Semantics: c_p->freason = EXC_FUNCTION_CLAUSE; load_args_into_xregs.
%%
%% (Fixture name retained for git-history continuity; the
%% `case_end` opcode itself is exercised by `update_record_test`
%% via `select_tuple_arity` + `case_end` fall-through and by the
%% A1a fixture suite.)
-module(case_end_test).
-export([test/1]).

%% Returns 'a' or 'b' for known atoms; raises function_clause otherwise.
test(a) -> hit_a;
test(b) -> hit_b.
