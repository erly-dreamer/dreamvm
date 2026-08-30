%% OTP removed erlang:get_stacktrace/0 in OTP 24.
%%
%% Dynamic apply keeps the removed MFA in real bytecode without asking the
%% compiler to resolve a vanished BIF. The result distinguishes the lawful
%% undef from DREAM's retired compatibility intercept, which returned a list.
-module(removed_get_stacktrace_probe).

-export([run/0]).

run() ->
    try apply(erlang, get_stacktrace, []) of
        Value -> {returned, Value}
    catch
        error:undef -> undef;
        Class:Reason -> {Class, Reason}
    end.
