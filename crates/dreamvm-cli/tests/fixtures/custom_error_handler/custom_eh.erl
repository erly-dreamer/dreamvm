-module(custom_eh).
-export([undefined_function/3]).

%% Minimal custom error_handler for the
%% `dream_custom_error_handler_diff` regression: installed via
%% `erlang:process_flag(error_handler, custom_eh)`. Unlike the default
%% `error_handler` module it does NOT attempt to autoload the target module
%% body. It just echoes the M/F/A back, so the test observes exactly what the
%% runtime dispatched. Compiled against the mise.toml-pinned OTP 29.0.5.
undefined_function(M, F, A) ->
    {custom_eh_called, M, F, A}.
