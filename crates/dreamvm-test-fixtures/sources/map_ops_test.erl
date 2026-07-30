%% Exercises: get_map_elements, put_map_assoc, put_map_exact, is_map.
%%
%% OTP source: erts/emulator/beam/jit/x86/instr_map.cpp
%%   emit_i_get_map_elements (line 422): binary-search key lookup
%%   put_map_assoc / put_map_exact: erts_maps_put / badkey error
-module(map_ops_test).
-export([
    get_key/2,
    assoc_key/3,
    assoc_guarded/3,
    exact_key/3,
    check_map/1,
    call_assoc_key/3
]).

%% get_map_elements: destructure a map by key
get_key(Map, Key) ->
    #{Key := Value} = Map,
    Value.

%% put_map_assoc: insert/update unconditionally
assoc_key(Map, Key, Value) ->
    Map#{Key => Value}.

%% Guarded valid-map path for generated-release AOT certification. Keeping this
%% separate preserves assoc_key/3's pinned badmap behavior.
assoc_guarded(Map, Key, Value) when is_map(Map) ->
    Map#{Key => Value}.

%% Bytecode wrapper for generated-release AOT certification. The wrapper
%% checks that the retained assoc_guarded/3 entry returns a complete updated
%% map.
call_assoc_key(Map, Key, Value) ->
    #{seed := Seed, Key := Result} = assoc_guarded(Map, Key, Value),
    {Seed, Result}.

%% put_map_exact: update only if key exists
exact_key(Map, Key, Value) ->
    Map#{Key := Value}.

%% is_map type test
check_map(M) when is_map(M) -> yes;
check_map(_) -> no.
