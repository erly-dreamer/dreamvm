%% A message holding refc binaries charges the receiver's binary virtual heap
%% the way OTP does: each copied reference adds the payload's size. The probe
%% reports bin_vheap_size after one message of distinct binaries, and after
%% one message that holds the same binary twice.
-module(send_binary_vheap).
-export([run/0, receiver/1]).

run() ->
    A = binary:copy(<<"x">>, 300),
    B = binary:copy(<<"y">>, 900),
    [probe({A, B, binary:copy(<<"z">>, 200)}), probe({A, B, A})].

probe(Message) ->
    Pid = spawn_opt(?MODULE, receiver, [self()], [{min_heap_size, 233}]),
    Pid ! {msg, Message},
    receive {done, Size} -> Size after 5000 -> timeout end.

receiver(Parent) ->
    receive {msg, _} -> ok end,
    {garbage_collection_info, Info} = process_info(self(), garbage_collection_info),
    Parent ! {done, proplists:get_value(bin_vheap_size, Info)}.
