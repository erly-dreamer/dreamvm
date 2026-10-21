%% Remote signals produced back to back, in one scheduler slice, for the
%% outbound-order tests.
%%
%% OTP appends every remote signal to one per-connection queue inside the
%% calling BIF, so the wire shows them in program order. Each function issues
%% its signals with no yield in between, so the scheduler parks them together
%% and only the driver's drain order can reorder them. A function that must
%% start from an established link waits briefly first, which lets the test
%% flush the link before the signals under test.
-module(dist_signal_order).

-export([
    exit_then_send/1,
    send_then_exit/1,
    link_then_send/1,
    send_then_link/1,
    relink/1,
    unlink_then_exit/1,
    link_then_exit/1,
    monitor_then_exit/1,
    quick_exit/0,
    group_leader_then_send/1,
    exit_then_large_send/1,
    large_send_then_exit/1,
    send_evacuate_send/3
]).

exit_then_send(R) ->
    exit(R, first),
    R ! second,
    hold().

send_then_exit(R) ->
    R ! first,
    exit(R, second),
    hold().

link_then_send(R) ->
    link(R),
    R ! second,
    hold().

send_then_link(R) ->
    R ! first,
    link(R),
    hold().

%% Linked and synced, then UNLINK_ID, LINK. The peer must see the second LINK
%% after the unlink, or it drops the relation while this side still believes
%% it is linked.
relink(R) ->
    link(R),
    go(),
    unlink(R),
    link(R),
    hold().

%% Linked and synced, then UNLINK_ID and death. The unlink is already on the
%% wire, so OTP sends no EXIT for the dropped link
%% (erts_proc_exit_handle_link skips an unlinking link).
unlink_then_exit(R) ->
    link(R),
    go(),
    unlink(R),
    exit(boom).

%% LINK then death in one slice. The LINK is already on the wire in OTP, so
%% the peer sees LINK and then the link-death EXIT.
link_then_exit(R) ->
    link(R),
    exit(boom).

%% MONITOR then death: the exit queues its DEMONITOR behind the monitor, so the
%% peer ends with no monitor of this process.
monitor_then_exit(R) ->
    erlang:monitor(process, R),
    exit(boom).

group_leader_then_send(R) ->
    group_leader(self(), R),
    R ! {gl, self()},
    hold().

exit_then_large_send(R) ->
    exit(R, first),
    R ! <<0:8388608>>,
    hold().

large_send_then_exit(R) ->
    R ! <<0:8388608>>,
    exit(R, second),
    hold().

send_evacuate_send(Remote, TargetScheduler, Tag) ->
    Remote ! {Tag, 1, erlang:system_info(scheduler_id)},
    _Old = erlang:process_flag(scheduler, TargetScheduler),
    Remote ! {Tag, 2, erlang:system_info(scheduler_id)},
    erlang:system_info(scheduler_id).

%% The test flushes the link while the process waits here. Its quiet window is
%% longer than this timeout, so the timer is due by the time the test resumes
%% the scheduler.
%% A spawned child that dies at once, for the spawn-reply ordering test.
quick_exit() ->
    exit(boom).

go() ->
    receive
    after 200 -> ok
    end.

hold() ->
    receive
        stop -> ok
    end.
