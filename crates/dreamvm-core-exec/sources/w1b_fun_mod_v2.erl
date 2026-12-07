%% Second generation of `w1b_fun_mod`: same module name, different code and so a
%% different digest. Compiled from a copy named after its module by `gen-fixtures`.
-module(w1b_fun_mod).
-export([make/1, tag/0, decoy/0]).
decoy() -> fun(Z) -> {decoy, Z} end.
tag() -> two.
make(X) -> fun(Y) -> {tag(), X, Y} end.
