%% A message holding pids, references, floats, bignums, binaries and maps arrives at the size and placement OTP
%% gives it. Pids are immediates in OTP and refs are boxed, so the flat size a
%% sender counts and the heap a receiver ends up with are the observable
%% record of how each identity occurrence was copied. Each shape is sent to a
%% receiver in both queue modes. The receiver reports flat_size, heap_size and
%% total_heap_size after taking the first copy, and a second copy sent after
%% that report must compare equal to the first.
-module(send_identity_message_sizes).
-export([run/0, receiver/1]).

run() ->
    P = self(),
    R = make_ref(),
    Shapes = [
        P,
        R,
        {P, P},
        {P, R, R},
        [P, {R, P}, []],
        lists:duplicate(300, P),
        {R, lists:duplicate(50, {P, R})},
        {1.5, 1.5},
        [1 bsl 80, 1 bsl 80],
        {-0.25, -(1 bsl 90), P},
        lists:duplicate(100, {2.5, 1 bsl 70}),
        <<"abc">>,
        {binary:copy(<<"x">>, 60), binary:copy(<<"x">>, 60)},
        [binary:copy(<<"y">>, 33), P, 1.5, <<>>],
        binary:copy(<<"z">>, 200),
        #{a => 1, b => P, c => 1.5},
        {#{k => v}, #{k => v}},
        #{x => #{y => [R, P]}, z => <<"m">>},
        lists:duplicate(20, #{id => R, who => P}),
        maps:from_list([{I, I} || I <- lists:seq(1, 32)]),
        #{},
        {binary:copy(<<"a">>, 100), binary:copy(<<"b">>, 300)},
        begin SharedA = binary:copy(<<"c">>, 200), {SharedA, SharedA} end,
        begin SharedB = binary:copy(<<"d">>, 400), {binary:part(SharedB, 0, 100), binary:part(SharedB, 100, 200)} end,
        [binary:copy(<<"e">>, 128), P, #{k => binary:copy(<<"f">>, 90)}]
    ],
    [probe(Index, Mode, Shape)
     || {Index, Shape} <- lists:zip(lists:seq(1, length(Shapes)), Shapes),
        Mode <- [on_heap, off_heap]].

probe(Index, Mode, Shape) ->
    Parent = self(),
    Pid = spawn_opt(?MODULE, receiver, [Parent], [{message_queue_data, Mode}]),
    Pid ! {msg, Shape},
    receive
        {first, Pid, Flat, Heap, Total} ->
            Pid ! {msg2, Shape},
            receive
                {second, Pid, Equal} ->
                    {Index, Mode, Flat, Heap, Total, Equal}
            after 5000 ->
                {Index, Mode, timeout}
            end
    after 5000 ->
        {Index, Mode, timeout}
    end.

receiver(Parent) ->
    receive
        {msg, First} ->
            {heap_size, Heap} = process_info(self(), heap_size),
            {total_heap_size, Total} = process_info(self(), total_heap_size),
            Parent ! {first, self(), erts_debug:flat_size(First), Heap, Total},
            receive
                {msg2, Second} ->
                    Parent ! {second, self(), First =:= Second}
            end
    end.
