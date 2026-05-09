%% Curated oracle input: try_catch.erl
%% Exercises c_try, c_catch, c_primop.
-module(try_catch).
-export([safe_div/2, wrap/1]).

safe_div(X, Y) ->
    try X div Y of
        Result -> {ok, Result}
    catch
        error:badarith -> {error, badarith}
    end.

wrap(Fun) ->
    catch Fun().
