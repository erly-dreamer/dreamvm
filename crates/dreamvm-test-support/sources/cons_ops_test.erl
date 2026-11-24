%% Exercises: get_hd, get_tl, get_list (cons destructuring).
%%
%% OTP source: erts/emulator/beam/emu/instrs.tab
%%   get_hd(Src, Hd)  { $Hd = CAR(list_val($Src)); }
%%   get_tl(Src, Tl)  { $Tl = CDR(list_val($Src)); }
%%   get_list(Src, Hd, Tl) { ... $Hd = CAR; $Tl = CDR; }
-module(cons_ops_test).
-export([head/1, tail/1, head_and_tail/1]).

head([H|_]) -> H.
tail([_|T]) -> T.
head_and_tail([H|T]) -> {H, T}.
