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
    call_assoc_key/3,
    get_pair/3,
    get_dynamic_literal/2,
    get_from_literal/1,
    get_pair_guarded/4,
    has_keys/3,
    has_literal/1,
    preserve_on_miss/4
]).

%% get_map_elements: destructure a map by key
get_key(Map, Key) ->
    #{Key := Value} = Map,
    Value.

%% The identity call makes the first value cross a call while the second stays
%% live, giving the lowered map operations both X and Y destination shapes.
get_pair(Map, First, Second) ->
    #{First := One, Second := Two} = Map,
    {id(One), Two}.

%% One dynamic key and one activated literal key share one source pattern.
get_dynamic_literal(Map, Key) ->
    #{Key := Dynamic, activated_key := Literal} = Map,
    {Dynamic, Literal}.

%% The map itself may be an activated module literal while its key is dynamic.
get_from_literal(Key) ->
    #{Key := Value} = #{1 => {literal, value}, 2 => other},
    Value.

%% A miss preserves the unrelated live sentinel used by the fallback clause.
get_pair_guarded(Map, First, Second, Sentinel) ->
    case Map of
        #{First := One, Second := Two} -> {One, Two, Sentinel};
        _ -> {absent, Sentinel}
    end.

id(Value) -> Value.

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

%% has_map_fields: dynamic keys are read without projecting their values.
has_keys(Map, First, Second) ->
    case Map of
        #{First := _, Second := _} -> present;
        _ -> absent
    end.

%% Literal keys stay in the activated module owner.
has_literal(Map) ->
    case Map of
        #{activated_key := _} -> present;
        _ -> absent
    end.

%% A failed membership guard must not write an unrelated live register.
preserve_on_miss(Map, First, Second, Sentinel) ->
    Result = has_keys(Map, First, Second),
    {Result, Sentinel}.
