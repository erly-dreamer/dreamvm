-module(custom_target).
-export([available/1, '$handle_undefined_function'/2]).

%% The target exists on the code path but must remain unloaded while a custom
%% process error handler owns the unresolved call.
available(Value) ->
    {unexpected_target_call, Value}.

'$handle_undefined_function'(Function, Arguments) ->
    {unexpected_target_handler, Function, Arguments}.
