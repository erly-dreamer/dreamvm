-module(trace_pattern_count).

%% Differential fixture for `erlang:trace_pattern/3`'s wildcard MATCH COUNT.
%%
%% OTP enumerates the target module's code-info function table and applies the
%% breakpoint to each match, returning the count. DREAM used to store the
%% wildcard once and always return 1. This fixture installs each wildcard form
%% on ITSELF and returns the counts so the test can diff against the C BEAM
%% oracle (captured from OTP 29.0.1, see trace_pattern_count_oracle.rs).
%%
%% Function inventory (the compiler auto-adds `module_info/0,1`):
%%   exported: run/0, exp_a/1, exp_b/2, module_info/0, module_info/1  -> 5
%%   local:    loc_x/0, loc_y/1                                       -> 2
%%   total functions                                                  -> 7
%%
%% So `{M,'_','_'}` global counts 5, `[local]` / `[call_count]` count 7.
%% `{M,exp_a,'_'}` counts 1 (one arity). `{M,exp_a,1}` concrete counts 1;
%% `{M,exp_a,9}` (no such arity) counts 0. `{nope,'_','_'}` (unloaded) -> 0.

-export([run/0, exp_a/1, exp_b/2]).

run() ->
    %% Module-wildcard, global scope (exported only).
    GlobalAll = erlang:trace_pattern({?MODULE, '_', '_'}, true, []),
    erlang:trace_pattern({?MODULE, '_', '_'}, false, []),
    %% Module-wildcard, local scope (all functions).
    LocalAll = erlang:trace_pattern({?MODULE, '_', '_'}, true, [local]),
    erlang:trace_pattern({?MODULE, '_', '_'}, false, [local]),
    %% Module-wildcard, call_count breakpoint (all functions, like cprof).
    CallCountAll = erlang:trace_pattern({?MODULE, '_', '_'}, true, [call_count]),
    erlang:trace_pattern({?MODULE, '_', '_'}, false, [call_count]),
    %% Function-wildcard over arities (one exported arity of exp_a).
    FunWild = erlang:trace_pattern({?MODULE, exp_a, '_'}, true, []),
    erlang:trace_pattern({?MODULE, exp_a, '_'}, false, []),
    %% Concrete MFA that exists.
    ConcreteHit = erlang:trace_pattern({?MODULE, exp_a, 1}, true, []),
    erlang:trace_pattern({?MODULE, exp_a, 1}, false, []),
    %% Concrete MFA that does not exist (wrong arity).
    ConcreteMiss = erlang:trace_pattern({?MODULE, exp_a, 9}, true, []),
    %% Unloaded module.
    Unloaded = erlang:trace_pattern({no_such_module_xyz, '_', '_'}, true, []),
    {GlobalAll, LocalAll, CallCountAll, FunWild, ConcreteHit, ConcreteMiss, Unloaded}.

exp_a(X) -> loc_x() + X.

exp_b(X, Y) -> loc_y(X) + Y.

loc_x() -> 1.

loc_y(N) -> N * 2.
