#!/usr/bin/env escript
%% PID and port term-order probe for erly-symbols.

-mode(compile).

main([]) ->
    Cases = [
        {pid, "pid serial precedes all other fields",
         {"zzz@host", 4294967295, 0, 4294967295},
         {"aaa@host", 0, 1, 0}},
        {pid, "pid id follows serial",
         {"zzz@host", 1, 0, 4294967295},
         {"aaa@host", 2, 0, 0}},
        {pid, "pid node follows serial and id",
         {"aaa@host", 1, 0, 4294967295},
         {"bbb@host", 1, 0, 0}},
        {pid, "pid creation follows node",
         {"same@host", 1, 0, 1},
         {"same@host", 1, 0, 2}},
        {port, "port node precedes creation and id",
         {"aaa@host", 18446744073709551615, 4294967295},
         {"bbb@host", 0, 0}},
        {port, "port creation precedes id",
         {"same@host", 18446744073709551615, 1},
         {"same@host", 0, 2}},
        {port, "port id follows node creation",
         {"same@host", 1, 1},
         {"same@host", 2, 1}}
    ],
    lists:foreach(fun emit/1, Cases).

emit({pid, Description, LeftFields, RightFields}) ->
    Left = pid(LeftFields),
    Right = pid(RightFields),
    io:format("pid\t~s\t~s\t~s\t~s~n",
              [Description, pid_fields(LeftFields), pid_fields(RightFields),
               ordering(Left, Right)]);
emit({port, Description, LeftFields, RightFields}) ->
    Left = port(LeftFields),
    Right = port(RightFields),
    io:format("port\t~s\t~s\t~s\t~s~n",
              [Description, port_fields(LeftFields), port_fields(RightFields),
               ordering(Left, Right)]).

pid({Node, Id, Serial, Creation}) ->
    NodeBin = unicode:characters_to_binary(Node),
    NodeLen = byte_size(NodeBin),
    binary_to_term(<<131, 88, 119, NodeLen:8, NodeBin/binary,
                     Id:32, Serial:32, Creation:32>>).

port({Node, Id, Creation}) ->
    NodeBin = unicode:characters_to_binary(Node),
    NodeLen = byte_size(NodeBin),
    binary_to_term(<<131, 120, 119, NodeLen:8, NodeBin/binary,
                     Id:64, Creation:32>>).

ordering(Left, Right) when Left < Right -> "lt";
ordering(Left, Right) when Left > Right -> "gt";
ordering(_, _) -> "eq".

pid_fields({Node, Id, Serial, Creation}) ->
    lists:flatten(io_lib:format("~s,~B,~B,~B", [Node, Id, Serial, Creation])).

port_fields({Node, Id, Creation}) ->
    lists:flatten(io_lib:format("~s,~B,~B", [Node, Id, Creation])).
