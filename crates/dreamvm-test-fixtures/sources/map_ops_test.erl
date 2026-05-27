%% Exercises: get_map_elements, put_map_assoc, put_map_exact, is_map.
%%
%% OTP source: erts/emulator/beam/jit/x86/instr_map.cpp
%%   emit_i_get_map_elements (line 422): binary-search key lookup
%%   put_map_assoc / put_map_exact: erts_maps_put / badkey error
-module(map_ops_test).
-export([get_key/2, assoc_key/3, exact_key/3, check_map/1]).

%% get_map_elements: destructure a map by key
get_key(Map, Key) ->
    #{Key := Value} = Map,
    Value.

%% put_map_assoc: insert/update unconditionally
assoc_key(Map, Key, Value) ->
    Map#{Key => Value}.

%% put_map_exact: update only if key exists
exact_key(Map, Key, Value) ->
    Map#{Key := Value}.

%% is_map type test
check_map(M) when is_map(M) -> yes;
check_map(_) -> no.
