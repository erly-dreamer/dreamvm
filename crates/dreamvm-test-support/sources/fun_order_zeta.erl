%% Local funs of a module whose name sorts last, for fun term order
%% (dream_fun_term_order_diff).
-module(fun_order_zeta).
-export([constant/0]).

constant() ->
    fun() -> zeta end.
