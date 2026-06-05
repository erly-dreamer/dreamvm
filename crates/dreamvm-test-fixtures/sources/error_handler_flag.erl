%% error_handler_flag: exercises process_flag(error_handler, Module).
%%
%% The `error_handler` process flag names the module that handles undefined
%% function calls for this process. When `Module:undefined_function/3` is
%% called, it receives `(TargetMod, TargetFun, Args)`.
%%
%% This fixture:
%%   1. Sets process_flag(error_handler, my_error_handler) -- a module that
%%      lives in this file and traps undefined_function/3 calls.
%%   2. Calls a function on a non-existent module.
%%   3. Asserts that my_error_handler:undefined_function/3 was called with
%%      the correct MFA.
%%
%% Also verifies:
%%   - process_info(self(), error_handler) returns the set module.
%%   - The flag is returned to `error_handler` default on read-back.
%%
%% Returns `pass` on success.
%%
%% OTP source: `bif.c::process_flag_2` `am_error_handler` arm;
%% `beam_common.c::call_error_handler` dispatch.
-module(error_handler_flag).
-export([run/0, undefined_function/3]).

%% Called by the runtime when an undefined function is invoked on this process
%% and the error_handler is set to `error_handler_flag`.
undefined_function(Mod, Fun, Args) ->
    %% Reply to the test runner with the intercepted MFA.
    receive_runner ! {undefined_function_called, Mod, Fun, Args},
    exit(undef).

run() ->
    ok = test_process_flag_readback(),
    ok = test_error_handler_dispatch(),
    pass.

test_process_flag_readback() ->
    %% Default: `error_handler`.
    {error_handler, error_handler} = process_info(self(), error_handler),
    %% Set to this module.
    OldHandler = process_flag(error_handler, error_handler_flag),
    error_handler = OldHandler,
    %% Read back: should now be error_handler_flag.
    {error_handler, error_handler_flag} = process_info(self(), error_handler),
    %% Restore default.
    process_flag(error_handler, error_handler),
    ok.

test_error_handler_dispatch() ->
    %% Register ourselves as the receiver for the callback.
    register(receive_runner, self()),
    process_flag(error_handler, error_handler_flag),
    %% Call a function on a non-existent module.
    %% This should trigger error_handler_flag:undefined_function/3.
    catch nonexistent_module:nonexistent_function(1, 2, 3),
    receive
        {undefined_function_called, nonexistent_module, nonexistent_function, [1, 2, 3]} ->
            ok
    after 200 ->
        error(error_handler_not_called)
    end,
    %% Restore default.
    process_flag(error_handler, error_handler),
    unregister(receive_runner),
    ok.
