%% Pinned-OTP reference for the "Dictionary and flags" semantics under the
%% process contract in docs/design/process/rust-beam-process-convergence.md.
%%
%% ADR 0045's process-local state section requires ONE resident authority for
%% the dictionary, current function, flags and subscriptions, and forbids a
%% native-side cache that can go stale after BEAM mutation. Pure BEAM has that
%% by construction; this fixture pins the exact observable consequences an
%% applied target must reproduce when the caller is a native process:
%%
%%   - the applied code READS the caller's dictionary;
%%   - a write performed by the applied code is visible to the caller AFTER
%%     the apply returns (retention, not a private copy discarded on exit);
%%   - erase/get_keys/process_info(dictionary) agree across the boundary; and
%%   - a process FLAG set inside the apply is the caller's flag.
%%
%% A transient-helper implementation returns `undefined` for every read and
%% loses every write, which is exactly what the DREAM-side R1 test records
%% today.
%%
%% OTP 29.0.5 authority:
%%   erts/emulator/beam/erl_bif_ddll.c is unrelated; the dictionary BIFs are
%%   erts/emulator/beam/erl_bif_info.c   process_info_aux (am_dictionary)
%%   erts/emulator/beam/dictionary.c     erts_pd_hash_get / erts_pd_hash_put
%%     -- the dictionary hangs off the Process struct, so it is per-process
%%     state and an apply cannot see another process's entries.
%%   erts/emulator/beam/erl_bif_trace.c / erl_process.c process_flag_2
-module(convergence_apply_pdict).
-export([run/0, read/1, write/2, erase_key/1, keys/0, set_trap_exit/1, read_flags/0]).

run() ->
    %% (1) The applied code reads the caller's dictionary.
    undefined = put(shared, v0),
    ReadThrough = apply(?MODULE, read, [shared]),

    %% (2) A write performed inside the apply is retained by the caller.
    v0 = apply(?MODULE, write, [shared, v1]),
    RetainedOverwrite = get(shared),
    undefined = apply(?MODULE, write, [written_inside, yes]),
    RetainedNew = get(written_inside),

    %% (3) get_keys/0 and process_info(dictionary) observe one dictionary.
    KeysInside = lists:sort(apply(?MODULE, keys, [])),
    KeysOutside = lists:sort(get_keys()),
    DictOutside = lists:sort(element(2, erlang:process_info(self(), dictionary))),

    %% (4) erase/1 inside the apply removes the caller's binding.
    ErasedValue = apply(?MODULE, erase_key, [written_inside]),
    AfterErase = get(written_inside),

    %% (5) A process flag set inside the apply is the caller's flag, and the
    %% caller observes it immediately (no stale native cache). The starting
    %% value is forced rather than assumed: a harness that runs run/0 inside a
    %% process which already traps exits (OTP's `-eval` evaluator does) would
    %% otherwise make the "old value" row describe the harness.
    _ = process_flag(trap_exit, false),
    OldTrap = apply(?MODULE, set_trap_exit, [true]),
    TrapOutside = element(2, erlang:process_info(self(), trap_exit)),
    FlagsInside = apply(?MODULE, read_flags, []),
    _ = process_flag(trap_exit, false),

    %% (6) The control: a genuinely separate process does NOT share the
    %% dictionary. An implementation that passes (1)-(4) by making everything
    %% global would fail here.
    SeparateRead = separate_process_read(shared),

    {
        {applied_code_reads_caller_dictionary, ReadThrough},
        {write_inside_is_retained, RetainedOverwrite},
        {new_key_inside_is_retained, RetainedNew},
        {get_keys_inside_matches_outside, KeysInside =:= KeysOutside},
        {keys_outside, KeysOutside},
        {process_info_dictionary, DictOutside},
        {erase_inside_returns_old, ErasedValue},
        {erase_inside_is_visible_outside, AfterErase},
        {trap_exit_old_value, OldTrap},
        {trap_exit_visible_outside, TrapOutside},
        {flags_read_inside, FlagsInside},
        {separate_process_has_own_dictionary, SeparateRead}
    }.

read(Key) ->
    get(Key).

write(Key, Value) ->
    put(Key, Value).

erase_key(Key) ->
    erase(Key).

keys() ->
    get_keys().

set_trap_exit(Value) ->
    process_flag(trap_exit, Value).

read_flags() ->
    {
        {trap_exit, element(2, erlang:process_info(self(), trap_exit))},
        {priority, element(2, erlang:process_info(self(), priority))}
    }.

separate_process_read(Key) ->
    Parent = self(),
    _ = spawn(fun() -> Parent ! {separate, get(Key)} end),
    receive
        {separate, V} -> V
    after 5000 ->
        timeout
    end.
