%% Exercises: update_record (OTP 26+ copy-update tuple opcode).
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab i_update_record_copy/5
%% Semantics: copy tuple, overwrite fields at given offsets, store in dst.
%%
%% OTP 26+ emits update_record for record field updates like R#rec{f = V}.
-module(update_record_test).
-record(point, {x = 0, y = 0, z = 0}).
-export([shift_x/2, shift_xy/3]).

shift_x(P, Dx) ->
    P#point{x = P#point.x + Dx}.

shift_xy(P, Dx, Dy) ->
    P#point{x = P#point.x + Dx, y = P#point.y + Dy}.
