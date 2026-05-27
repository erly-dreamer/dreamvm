%% Exercises: Y-register frame management (allocate/deallocate/trim).
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab i_trim/1
%% Semantics: trim shrinks Y-register frame by N slots.
%%
%% OTP 28 rarely emits standalone trim (it prefers move_trim and call_last
%% for tail-call paths). This fixture exercises allocate/deallocate in a
%% non-trivial call graph; the trim opcode itself is covered by a
%% constructed-IR unit test in dreamvm-interp.
-module(trim_test).
-export([f/2]).

double(X) -> X * 2.

%% Two local calls with a live Y-register between them exercises
%% allocate + call + deallocate + call_last.
f(A, B) ->
    D = double(A),
    double(D + B).
