%% Regression fixture for the tail-HO-BIF cross-module closure dispatch bug.
%%
%% The CALLER half (the entry module). Calls
%% `cross_module_ho_fun_callee:min_clock/2`, whose body tail-calls
%% `maps:merge_with/3` with a closure defined in the CALLEE module. Because
%% the process's home module here is DIFFERENT from the closure's defining
%% module, the closure resume must dispatch against the callee's instruction
%% stream, not this caller's.
%%
%% Before the fix this returned garbage (the closure ran against the caller's
%% bytecode -> `min(5,3)` came back as `ok`) or faulted the interpreter
%% (ip-out-of-range / `module_info` badarg) once two collisions were merged.
%% After the fix it returns the OTP-correct lower-bound clock.
%%
%% Two conflicting keys (`a`, `b`) force the HO BIF to invoke the closure
%% twice -- the second invocation is the resume-via-sentinel path, which a
%% one-collision case would not exercise.
-module(cross_module_ho_fun_caller).
-export([min_clock_two_keys/0]).

min_clock_two_keys() ->
    M = cross_module_ho_fun_callee:min_clock(#{a => 5, b => 9}, #{a => 3, b => 1}),
    {maps:get(a, M), maps:get(b, M)}.
