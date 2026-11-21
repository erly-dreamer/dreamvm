%% Autoloaded from a library directory: an `undef` raised inside an exported
%% function is an ordinary exception of that call.
-module(undef_inside).
-export([call/0]).

call() -> no_such_module_for_undef_inside:f().
