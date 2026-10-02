%% Exercises: update_record (OTP 26+ copy-update tuple opcode).
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab i_update_record_copy/5
%% Semantics: copy tuple, overwrite fields at given offsets, store in dst.
%%
%% OTP 26+ emits update_record for record field updates like R#rec{f = V}.
-module(update_record_test).
-record(point, {x = 0, y = 0, z = 0}).
-export([shift_x/2, shift_xy/3, shift_x_sum/2, shift_xy_sum/3,
         self_late/2, literal_update/1, compound_literal_update/1]).

shift_x(P, Dx) ->
    P#point{x = P#point.x + Dx}.

shift_xy(P, Dx, Dy) ->
    P#point{x = P#point.x + Dx, y = P#point.y + Dy}.

shift_x_sum(P, Dx) ->
    Q = shift_x(P, Dx),
    Q#point.x * 100 + Q#point.y * 10 + Q#point.z.

shift_xy_sum(P, Dx, Dy) ->
    Q = shift_xy(P, Dx, Dy),
    Q#point.x * 100 + Q#point.y * 10 + Q#point.z.

%% The later update reads the old destination register. The compiler preserves
%% that source before publishing the fresh tuple, matching update_record's
%% ordered prepublication operand rule.
self_late(P, Value) ->
    Q = P#point{x = Value, y = P},
    case Q of
        #point{x = Value, y = P} -> 1;
        _ -> 0
    end.

literal_update(P) ->
    P#point{x = selected_update_record}.

%% The replacement is one activated compound literal; untouched fields retain
%% the original record values.
compound_literal_update(P) ->
    P#point{x = {selected_update_record, {nested, 17}}}.
