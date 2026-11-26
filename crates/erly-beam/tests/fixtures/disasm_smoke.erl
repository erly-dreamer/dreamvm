%% Smoke fixture for erly-beam.
%%
%% Deliberately small but exercises the operand shapes the unit tests
%% cannot pin from a real compiler:
%%   - an external call (lists:reverse/1) -> Operand::ExtFunc
%%   - a case expression -> select_val (z=1 list operand)
%%
%% The committed beam was compiled with OTP 28 (compiler 9.0.4), without
%% debug_info:
%%   erlc -o tests/fixtures tests/fixtures/disasm_smoke.erl
%% The resulting disasm_smoke.beam is committed.
-module(disasm_smoke).
-export([flip/1, classify/1]).

flip(List) ->
    lists:reverse(List).

classify(N) ->
    case N of
        0 -> zero;
        1 -> one;
        2 -> two;
        _ -> many
    end.
