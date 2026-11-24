%% A module whose funs are called where it is not loaded: decoded in
%% `undefined_lambda_probe`, and sent to another node in
%% `dream_undefined_lambda_diff`.
-module(undefined_lambda_target).
-export([make/1, notify/1]).

make(X) -> fun() -> {target, X} end.

notify(Pid) -> fun() -> Pid ! {ran, node()} end.
