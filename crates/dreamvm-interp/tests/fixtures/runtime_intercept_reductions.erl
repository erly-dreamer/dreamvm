%% Runtime-state intercept accounting probe.
%%
%% `binary_to_atom/1` is Erlang bytecode in OTP 29: its successful path wraps
%% the `/2` C BIF with `allocate` and a nested `call_ext`. DREAM intercepts the
%% public `/1` call directly, so this fixture makes the skipped wrapper work
%% observable through `process_info(self(), reductions)`.
%%
%% `code:all_loaded/0` runs its module-database scan in OTP's code_server
%% process. DREAM performs the equivalent scan in the calling process. Loading
%% supplied BEAMs before the measurement makes that proportional caller work
%% visible, including through the external-fun dispatch path.
-module(runtime_intercept_reductions).
-export([compare_binary_to_atom/2, code_all_loaded/1,
         code_all_loaded_after_loading/2, invoke_erlang/2]).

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

code_all_loaded(N) ->
    Gather = fun code:all_loaded/0,
    {reductions, Before} = process_info(self(), reductions),
    code_all_loaded_loop(N, Gather),
    {reductions, After} = process_info(self(), reductions),
    After - Before.

code_all_loaded_after_loading(Modules, N) ->
    load_modules(Modules),
    code_all_loaded(N).

load_modules([]) -> ok;
load_modules([{Module, Beam} | Rest]) ->
    {module, Module} = code:load_binary(Module, memory, Beam),
    load_modules(Rest).

code_all_loaded_loop(0, _Gather) -> ok;
code_all_loaded_loop(N, Gather) ->
    _ = Gather(),
    code_all_loaded_loop(N - 1, Gather).

invoke_erlang(Function, Args) -> apply(erlang, Function, Args).
