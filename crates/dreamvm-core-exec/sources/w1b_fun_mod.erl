%% First generation of a module whose funs outlive a reload; see
%% `w1b_fun_mod_v2.erl` for the replacement.
-module(w1b_fun_mod).
-export([make/1, tag/0]).
tag() -> one.
make(X) -> fun(Y) -> {tag(), X, Y} end.
