%% A received message that leaves the heap fragments larger than the free heap
%% is collected when the receiver is next scheduled in, not as it is received
%% (beam_jit_remove_message, then ERTS_IS_GC_DESIRED in erts_schedule).
%%
%% Each receiver holds a list of Length elements in a 233-word heap block, takes
%% one message of ten references, and waits. The probe reads the receiver's
%% heap from outside before the message, after it is received, and after a
%% second message schedules the receiver in again. A short list leaves room for
%% the copy on the heap; a longer one puts the copy in a heap fragment.
-module(received_fragment_collection).
-export([run/0, receiver/1]).

run() ->
    [{Length, probe(Length)} || Length <- [90, 92, 95, 100, 105, 110, 112]].

probe(Length) ->
    Pid = spawn_opt(?MODULE, receiver, [Length], [{min_heap_size, 233}]),
    settle(),
    Before = heap(Pid),
    Pid ! list_to_tuple([make_ref() || _ <- lists:seq(1, 10)]),
    settle(),
    Received = heap(Pid),
    Pid ! wake,
    settle(),
    Woken = heap(Pid),
    Pid ! stop,
    {Before, Received, Woken}.

settle() ->
    receive after 20 -> ok end.

heap(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    [proplists:get_value(Key, Info) || Key <- [heap_size, mbuf_size, heap_block_size]].

receiver(Length) ->
    List = lists:seq(1, Length),
    receive
        Message when is_tuple(Message) ->
            receive wake -> ok end,
            receive stop -> {Message, length(List)} end
    end.
