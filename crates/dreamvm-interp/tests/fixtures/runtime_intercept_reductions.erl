%% Canonical atom-provider accounting probe.
%%
%% `binary_to_atom/1` is Erlang bytecode in OTP 29: its successful path wraps
%% the `/2` C BIF with `allocate` and a nested `call_ext`. Actual call and
%% return owners account for that work, so this fixture makes the distinction
%% observable through `process_info(self(), reductions)`.
%%
-module(runtime_intercept_reductions).
-export([compare_binary_to_atom/2, invoke_erlang/2, gc_existing_atom/2]).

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

%% OTP lowers a caught conversion to gc_bif2 with a real failure label.
%% The binary remains in the original argument inventory, alongside utf8.
gc_existing_atom(Bin, Keep) ->
    true = erts_internal:garbage_collect(major),
    try binary_to_existing_atom(Bin, utf8) of
        Value -> {ok, Value, Keep}
    catch
        _:_ -> {missing, Keep}
    end.
