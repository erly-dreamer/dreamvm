%% A bounded original-process transaction with an independently runnable BEAM
%% sibling. Existing performance fixture bytes remain unchanged.
-module(native_boundary_mixed).
-export([start/0, step/1, stop/0, queue_len/0, run/0, sibling/1]).

start() ->
    Sibling = spawn(?MODULE, sibling, [0]),
    undefined = put(boundary_sibling, Sibling),
    Sibling.

step(Sequence) ->
    Sibling = get(boundary_sibling),
    Sibling ! {work, self(), Sequence},
    Work = convergence_mixed_target:work(32),
    {Sequence, Payload} = receive {boundary_payload, Sequence, Value} -> {Sequence, Value} end,
    true = erlang:garbage_collect(),
    64 = length(Payload),
    Checksum = lists:sum(Payload),
    receive
        {progress, Sibling, Sequence, SiblingWork, SiblingScheduler} ->
            {self(), Sibling, Sequence,
             {erlang:system_info(scheduler_id), SiblingScheduler},
             {Work, SiblingWork, Checksum}}
    end.

sibling(Count) ->
    receive
        {work, Parent, Sequence} when Sequence =:= Count + 1 ->
            Work = convergence_mixed_target:work(8),
            Parent ! {progress, self(), Sequence, Work, erlang:system_info(scheduler_id)},
            sibling(Sequence);
        {stop, Parent, Ref} -> Parent ! {stopped, Ref, Count}
    end.

stop() ->
    Sibling = erase(boundary_sibling),
    Ref = monitor(process, Sibling),
    Sibling ! {stop, self(), Ref},
    Count = receive {stopped, Ref, Value} -> Value end,
    receive {'DOWN', Ref, process, Sibling, normal} -> Count end.

queue_len() ->
    {message_queue_len, Count} = process_info(self(), message_queue_len),
    Count.

%% Independent OTP control pins work, mail, GC and cleanup without requiring
%% scheduler placement to be deterministic across machines.
run() ->
    Sibling = start(),
    Self = self(),
    self() ! {boundary_payload, 1, lists:seq(0, 63)},
    {Self, Sibling, 1, {CallerHome, SiblingHome}, {16016000, 4004000, 2016}} = step(1),
    true = CallerHome > 0,
    true = SiblingHome > 0,
    0 = queue_len(),
    1 = stop(),
    {true, 16016000, 4004000, 2016, 0}.
