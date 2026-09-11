-module(missing_eh).
-export([marker/1]).

%% Deliberately keeps undefined_function/3 private. OTP resolves the configured
%% callback through the export table, so this is the same terminal absence as
%% a module that does not define it. The marker call keeps the private function
%% in the compiled fixture and makes an accidental private dispatch observable.
marker(invoke) ->
    undefined_function(custom_target, missing, [7]);
marker(_) ->
    ok.

undefined_function(M, F, A) ->
    {unexpected_private_handler, M, F, A}.
