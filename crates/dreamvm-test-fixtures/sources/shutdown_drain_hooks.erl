%% Minimal shutdown_func entries for the existing bounded scheduler oracle.
-module(shutdown_drain_hooks).
-export([noop/1, wedged/1]).

noop(_Reason) -> ok.

%% A self tail call charges reductions and never completes the shutdown hook.
wedged(Reason) -> wedged(Reason).
