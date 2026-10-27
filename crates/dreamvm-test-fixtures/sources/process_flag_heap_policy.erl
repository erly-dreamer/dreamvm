%% Current-consumer oracle for the process-owned heap flags.
%% Each exported case starts in a fresh harness-spawned process and installs
%% its policy through the real erlang:process_flag/2 call before the operation
%% that consumes it.
-module(process_flag_heap_policy).
-export([
    run/0,
    min_heap_floor/0,
    fullsweep_escalation/0,
    min_bin_low/0,
    min_bin_low/1,
    min_bin_high/0,
    min_bin_high/1,
    include_shared_false/0,
    include_shared_false/1,
    include_shared_true/0,
    include_shared_true/1
]).

run() ->
    ok = min_heap_floor(),
    ok = fullsweep_escalation(),
    ok = min_bin_low(),
    ok = min_bin_high(),
    ok = include_shared_false(),
    pass.

%% Full and minor collections retain the rounded 610-word floor installed by
%% process_flag(min_heap_size, 400). The reference makes the minor eligible.
min_heap_floor() ->
    Ref = make_ref(),
    undefined = put(min_heap_retained_ref, Ref),
    _ = process_flag(min_heap_size, 400),
    true = erts_internal:garbage_collect(major),
    true = erts_internal:garbage_collect(minor),
    Ref = erase(min_heap_retained_ref),
    ok.

%% fullsweep_after=0 escalates the next requested minor collection to a full
%% sweep. Raising the threshold admits the following request as a minor.
fullsweep_escalation() ->
    Ref = make_ref(),
    undefined = put(fullsweep_retained_ref, Ref),
    _ = process_flag(fullsweep_after, 0),
    true = erts_internal:garbage_collect(minor),
    _ = process_flag(fullsweep_after, 10),
    true = erts_internal:garbage_collect(minor),
    Ref = erase(fullsweep_retained_ref),
    ok.

%% A 400000-byte refc binary is 50000 virtual words. A threshold of 100 rounds
%% to 46422, which the allocation exceeds, so a collection runs; the binary is
%% newer than the first minor's high-water mark and stays in the young binary
%% virtual heap, as in OTP.
min_bin_low() ->
    _ = process_flag(min_bin_vheap_size, 100),
    true = erts_internal:garbage_collect(major),
    Binary = <<0:3200000>>,
    <<_:400000/binary>> = Binary,
    ok.

min_bin_low(Bytes) ->
    _ = process_flag(min_bin_vheap_size, 100),
    true = erts_internal:garbage_collect(major),
    Binary = <<0:Bytes/unit:8>>,
    receive stop -> Binary end.

%% Raising the threshold to 50000 rounds it to 75113, so the same allocation
%% triggers no collection and stays in the young binary virtual heap.
min_bin_high() ->
    _ = process_flag(min_bin_vheap_size, 50000),
    true = erts_internal:garbage_collect(major),
    Binary = <<0:3200000>>,
    <<_:400000/binary>> = Binary,
    ok.

min_bin_high(Bytes) ->
    _ = process_flag(min_bin_vheap_size, 50000),
    true = erts_internal:garbage_collect(major),
    Binary = <<0:Bytes/unit:8>>,
    receive stop -> Binary end.

%% The retained 50000-word refc binary is outside max_heap_size when shared
%% binaries are excluded, so this case survives and returns normally.
include_shared_false() ->
    _ = process_flag(max_heap_size, #{
        size => 4000,
        kill => true,
        error_logger => false,
        include_shared_binaries => false
    }),
    Binary = <<0:3200000>>,
    true = erts_internal:garbage_collect(major),
    <<_:400000/binary>> = Binary,
    ok.

include_shared_false(Bytes) ->
    _ = process_flag(max_heap_size, #{
        size => 4000,
        kill => true,
        error_logger => false,
        include_shared_binaries => false
    }),
    Binary = <<0:Bytes/unit:8>>,
    true = erts_internal:garbage_collect(major),
    <<_:400000/binary>> = Binary,
    receive stop -> ok end.

%% The identical retained binary is charged when shared binaries are included,
%% so the explicit collection kills this process before it can return.
include_shared_true() ->
    include_shared_true(400000).

include_shared_true(Bytes) ->
    _ = process_flag(max_heap_size, #{
        size => 4000,
        kill => true,
        error_logger => false,
        include_shared_binaries => true
    }),
    Binary = <<0:Bytes/unit:8>>,
    true = erts_internal:garbage_collect(major),
    <<_:400000/binary>> = Binary,
    receive stop -> survived end.
