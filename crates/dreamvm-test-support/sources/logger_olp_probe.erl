-module(logger_olp_probe).
-export([probe_process_info_mql/0,
         probe_monotonic_time/0,
         probe_persistent_term_mode/0,
         probe_process_flags/0]).

%% Probe: process_info(self(), message_queue_len) returns {message_queue_len, N}.
%% Returns ok when the call succeeds and the result has the right shape.
probe_process_info_mql() ->
    {message_queue_len, N} = process_info(self(), message_queue_len),
    true = is_integer(N),
    true = N >= 0,
    ok.

%% Probe: erlang:monotonic_time(microsecond) returns an integer.
%% Returns ok when the BIF is present and returns an integer.
probe_monotonic_time() ->
    T = erlang:monotonic_time(microsecond),
    true = is_integer(T),
    ok.

%% Probe: persistent_term put/get round-trip (logger_olp mode storage).
%% logger_olp:set_mode/3 calls persistent_term:put(Ref, NewMode)
%% and logger_olp:get_mode/1 calls persistent_term:get(Ref, async).
%% Returns ok on success, raises badmatch on any step mismatch. The key is
%% erased on the way out so the default-path assertion stays a real absence
%% witness if the probe runs twice in one VM.
probe_persistent_term_mode() ->
    Key = {logger_olp, test_mode_probe},
    Default = async,
    %% get with default (no value set yet)
    async = persistent_term:get(Key, Default),
    %% put sync mode
    persistent_term:put(Key, sync),
    sync = persistent_term:get(Key, Default),
    %% overwrite with drop mode
    persistent_term:put(Key, drop),
    drop = persistent_term:get(Key, Default),
    %% restore absence
    true = persistent_term:erase(Key),
    async = persistent_term:get(Key, Default),
    ok.

%% Probe: process_flag(message_queue_data, off_heap) and priority flags.
%% logger_olp:init/1 calls process_flag(message_queue_data, off_heap).
%% logger_olp:flush_load/1 calls process_flag(priority, high) then normal.
%% This is the BIF acceptance smoke only: it witnesses that each flag value
%% is accepted without error, not that the mode was adopted or has an effect.
%% The caller's previous mailbox mode and priority are restored, so the
%% probe is safe in a retained actor.
probe_process_flags() ->
    %% message_queue_data: off_heap / on_heap both must be accepted
    PrevMqd = process_flag(message_queue_data, off_heap),
    true = (PrevMqd =:= off_heap orelse PrevMqd =:= on_heap),
    process_flag(message_queue_data, on_heap),
    %% priority: high/normal must be accepted (no scheduling effect in DREAM)
    OldPrio = process_flag(priority, high),
    true = (OldPrio =:= normal orelse OldPrio =:= high
            orelse OldPrio =:= low orelse OldPrio =:= max),
    process_flag(priority, normal),
    %% restore the caller's modes
    process_flag(message_queue_data, PrevMqd),
    process_flag(priority, OldPrio),
    ok.
