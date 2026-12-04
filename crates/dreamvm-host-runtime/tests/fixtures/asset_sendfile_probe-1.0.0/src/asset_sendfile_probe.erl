-module(asset_sendfile_probe).
-export([classic/1, modern/1, matrix/1, continuation/1, roles/1, ownership/1]).

classic(Path) -> probe(Path, classic, 0, 0).
modern(Path) -> probe(Path, modern, 0, 0).
matrix(Path) ->
    [probe(Path, Transport, Offset, Count) ||
        Transport <- [classic, modern],
        {Offset, Count} <- [{0,0},{9,12},{0,1},{262144,0},{262145,9},{-1,1}]].

probe(Path, Transport, Offset, Count) ->
    {ok, Content} = file:read_file(Path),
    {ok, Fd} = file:open(Path, [read, raw, binary, {read_ahead,128}]),
    {ok, <<_:5/binary>>} = file:read(Fd, 5),
    {ok, Before} = file:position(Fd, cur),
    {Listener, Socket, Close} = pair(Transport),
    Result = try
        case Transport of
            classic -> file:sendfile(Fd, Socket, Offset, Count, [{chunk_size,4096}]);
            modern -> socket:sendfile(Socket, Fd, Offset, Count, 5000)
        end
    catch Class:Reason -> {Class,Reason}
    end,
    {ok, After} = file:position(Fd, cur),
    {ok, Next} = file:read(Fd, 3),
    ok = file:close(Fd),
    ok = Close(Socket),
    ok = Close(Listener),
    Got = receive {asset_received, Bytes} -> Bytes after 5000 -> timeout end,
    Expected = case Offset of
        N when N < 0 -> <<>>;
        N when N >= byte_size(Content) -> <<>>;
        N -> Remaining = byte_size(Content)-N,
             Take = case Count of 0 -> Remaining; _ -> min(Count,Remaining) end,
             binary:part(Content,N,Take)
    end,
    iolist_to_binary(io_lib:format("~0p", [{Transport,Offset,Count,Result,
        Got =:= Expected,Before,After,Next =:= binary:part(Content,5,3)}])).

pair(classic) ->
    {ok,L} = gen_tcp:listen(0,[binary,{active,false},{ip,{127,0,0,1}}]),
    {ok,Port} = inet:port(L),
    Parent = self(),
    spawn(fun() ->
        {ok,C} = gen_tcp:connect({127,0,0,1},Port,[binary,{active,false}],5000),
        Parent ! {asset_received,collect(fun() -> gen_tcp:recv(C,0,5000) end,<<>>)},
        gen_tcp:close(C)
    end),
    {ok,S} = gen_tcp:accept(L,5000),
    {L,S,fun gen_tcp:close/1};
pair(modern) ->
    {ok,L} = socket:open(inet,stream,tcp),
    ok = socket:bind(L,#{family=>inet,addr=>{127,0,0,1},port=>0}),
    ok = socket:listen(L),
    {ok,#{port:=Port}} = socket:sockname(L),
    Parent = self(),
    spawn(fun() ->
        {ok,C} = socket:open(inet,stream,tcp),
        ok = socket:connect(C,#{family=>inet,addr=>{127,0,0,1},port=>Port}),
        Parent ! {asset_received,collect(fun() -> socket:recv(C,0,5000) end,<<>>)},
        socket:close(C)
    end),
    {ok,S} = socket:accept(L,5000),
    {L,S,fun socket:close/1}.

collect(Read,Acc) ->
    case Read() of
        {ok,Bytes} -> collect(Read,<<Acc/binary,Bytes/binary>>);
        {error,closed} -> Acc;
        {error,Reason} -> {error,Reason,byte_size(Acc)}
    end.

%% The raw descriptor closes after first admission. The socket continuation
%% must retain its selected source, and a different process's ordinary send
%% must remain behind that entire transfer. Small buffers on both ends force
%% the first send to select, and the result reports that it did.
continuation(Path) ->
    {ok,Content} = file:read_file(Path),
    {ok,Fd} = file:open(Path,[read,raw,binary]),
    {ok,L} = socket:open(inet,stream,tcp),
    ok = socket:bind(L,#{family=>inet,addr=>{127,0,0,1},port=>0}),
    ok = socket:listen(L),
    {ok,#{port:=Port}} = socket:sockname(L),
    Parent = self(),
    Reader = spawn(fun() ->
        {ok,C} = socket:open(inet,stream,tcp),
        ok = socket:setopt(C,socket,rcvbuf,4096),
        ok = socket:connect(C,#{family=>inet,addr=>{127,0,0,1},port=>Port}),
        receive go -> ok end,
        Parent ! {continuation_received,collect(fun()->socket:recv(C,0,5000) end,<<>>)},
        socket:close(C)
    end),
    {ok,S} = socket:accept(L,5000),
    ok = socket:setopt(S,socket,sndbuf,4096),
    First = socket:sendfile(S,Fd,0,byte_size(Content),nowait),
    ok = file:close(Fd),
    spawn(fun()-> Parent ! {tail_result,socket:send(S,<<"tail">>,[],5000)} end),
    Reader ! go,
    Sent = continue(S,First,0,byte_size(Content)),
    Tail = receive {tail_result,R} -> R after 5000 -> timeout end,
    ok = socket:close(S),
    ok = socket:close(L),
    Got = receive {continuation_received,B} -> B after 5000 -> timeout end,
    iolist_to_binary(io_lib:format("~0p",[{element(1,First) =:= select,
        Sent =:= byte_size(Content),Tail,Got =:= <<Content/binary,"tail">>}])).

continue(_S,{ok,N},Offset,_Remaining) -> Offset+N;
continue(S,{select,{{select_info,sendfile,H}=Info,N}},Offset,Remaining) ->
    receive {'$socket',S,select,H} -> ok after 5000 -> error(select_timeout) end,
    continue(S,socket:sendfile(S,Info,Offset+N,Remaining-N,nowait),Offset+N,Remaining-N).

roles(Path) ->
    {ok,Fd} = file:open(Path,[read,raw,binary]),
    Results = [role(Fd,Kind,Offset,Count) || Kind <- [unconnected,listener,datagram,connected_datagram],
        {Offset,Count} <- [{0,1},{262144,0},{-1,1}]],
    ok = file:close(Fd),
    Results.
role(Fd,Kind,Offset,Count) ->
    {Type,Protocol} = case Kind of
        datagram -> {dgram,udp}; connected_datagram -> {dgram,udp};
        _ -> {stream,tcp}
    end,
    {ok,S} = socket:open(inet,Type,Protocol),
    Other = case Kind of
        listener -> ok=socket:bind(S,#{family=>inet,addr=>{127,0,0,1},port=>0}),ok=socket:listen(S),none;
        connected_datagram ->
            {ok,D} = socket:open(inet,dgram,udp),
            ok = socket:bind(D,#{family=>inet,addr=>{127,0,0,1},port=>0}),
            {ok,#{port:=Port}} = socket:sockname(D),
            ok = socket:connect(S,#{family=>inet,addr=>{127,0,0,1},port=>Port}), D;
        _ -> none
    end,
    Result = try socket:sendfile(S,Fd,Offset,Count,1000) catch C:R -> {C,R} end,
    ok = socket:close(S),
    case Other of none -> ok; _ -> ok = socket:close(Other) end,
    iolist_to_binary(io_lib:format("~0p",[{Kind,Offset,Count,Result}])).

ownership(Path) -> [ownership_case(Path,T) || T <- [classic,modern]].
ownership_case(Path,Transport) ->
    {ok,Fd} = file:open(Path,[read,raw,binary]),
    {L,S,Close} = pair(Transport),
    Parent = self(),
    spawn(fun() -> Parent ! {wrong_owner,caught_send(Transport,S,Fd)} end),
    Wrong = receive {wrong_owner,R} -> R after 5000 -> timeout end,
    ok = file:close(Fd),
    Closed = caught_send(Transport,S,Fd),
    ok = Close(S), ok = Close(L),
    Got = receive {asset_received,B} -> B after 5000 -> timeout end,
    iolist_to_binary(io_lib:format("~0p",[{Transport,Wrong,Closed,Got =:= <<>>}])).
caught_send(Transport,S,Fd) ->
    try case Transport of
        classic -> file:sendfile(Fd,S,0,1,[]);
        modern -> socket:sendfile(S,Fd,0,1,1000)
    end catch C:R -> {C,R} end.
