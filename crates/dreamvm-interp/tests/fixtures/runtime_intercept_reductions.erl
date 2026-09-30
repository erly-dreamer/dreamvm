%% Canonical atom-provider accounting probe.
%%
%% `binary_to_atom/1` is Erlang bytecode in OTP 29: its successful path wraps
%% the `/2` C BIF with `allocate` and a nested `call_ext`. The lexical provider
%% includes that fixed work, so this fixture makes its admission charge
%% observable through `process_info(self(), reductions)`.
%%
-module(runtime_intercept_reductions).
-export([compare_binary_to_atom/2, invoke_erlang/2]).

compare_binary_to_atom(Bin, N) ->
    {reductions, BeforeOne} = process_info(self(), reductions),
    _ = loop_one(N, Bin),
    {reductions, AfterOne} = process_info(self(), reductions),
    {reductions, BeforeTwo} = process_info(self(), reductions),
    _ = loop_two(N, Bin),
    {reductions, AfterTwo} = process_info(self(), reductions),
    {AfterOne - BeforeOne, AfterTwo - BeforeTwo}.

loop_one(0, Bin) -> binary_to_atom(Bin);
loop_one(N, Bin) ->
    _ = binary_to_atom(Bin),
    loop_one(N - 1, Bin).

loop_two(0, Bin) -> binary_to_atom(Bin, utf8);
loop_two(N, Bin) ->
    _ = binary_to_atom(Bin, utf8),
    loop_two(N - 1, Bin).

invoke_erlang(Function, Args) -> apply(erlang, Function, Args).
