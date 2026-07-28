#!/usr/bin/env escript
%%! -noshell
-mode(compile).

%% Pinned-OTP characterization for ADR 0040's identity provenance boundary.
%%
%% The report contains only semantic predicates. Runtime pids, ports, refs,
%% node names, creations, hashes, and host names are deliberately excluded.

main(_) ->
    %% A lifecycle regression must fail within the Rust harness's bound rather
    %% than leave the differential waiting forever.
    spawn(fun() -> timer:sleep(15000), halt(2) end),

    {ok, _} = net_kernel:start([identity_provenance, shortnames]),
    FirstCreation = erlang:system_info(creation),

    Pid = self(),
    %% Own the port under test instead of depending on either runtime to expose
    %% an incidental bootstrap port. /bin/cat stays harmlessly alive until its
    %% controlling port is closed, so the same identity spans stop and restart.
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    Ref = make_ref(),
    %% Keep one real local closure. OTP 29's encoder writes
    %% erts_init_process_id as NEW_FUN_EXT's creator regardless of which process
    %% formed the closure, and the decoder validates then discards that field.
    Fun = fun() -> provenance_fixture end,
    FunCreator = fun_creator(Fun),

    PidBytes = term_to_binary(Pid),
    PortBytes = term_to_binary(Port),
    RefBytes = term_to_binary(Ref),
    FunBytes = term_to_binary(Fun),
    FunCreatorBytes = term_to_binary(FunCreator),

    ExactPid = binary_to_term(PidBytes),
    ExactPort = binary_to_term(PortBytes),
    ExactRef = binary_to_term(RefBytes),
    ExactFun = binary_to_term(FunBytes),

    ExactActive =
        {ExactPid =:= Pid,
         erlang:is_process_alive(ExactPid),
         ExactPort =:= Port,
         erlang:port_info(ExactPort) =/= undefined,
         ExactRef =:= Ref,
         ExactFun =:= Fun,
         FunCreator =/= Pid,
         fun_creator(ExactFun) =:= FunCreator,
         identity_nodes_equal(
           [ExactPid, ExactPort, ExactRef, fun_creator(ExactFun)], node())},

    ForeignPid = binary_to_term(foreign_pid_bytes(PidBytes)),
    ForeignPort = binary_to_term(foreign_port_bytes(PortBytes)),
    ForeignRef = binary_to_term(foreign_ref_bytes(RefBytes)),
    ForeignFun =
        binary_to_term(foreign_fun_bytes(FunBytes, FunCreatorBytes)),
    ForeignActive =
        {ForeignPid =/= Pid,
         ForeignPort =/= Port,
         ForeignRef =/= Ref,
         %% The foreign creator is checked as a pid and then discarded.
         ForeignFun =:= Fun,
         fun_creator(ForeignFun) =:= FunCreator,
         identity_nodes_differ([ForeignPid, ForeignPort, ForeignRef], node()),
         node(fun_creator(ForeignFun)) =:= node()},

    Oversized =
        {decode_status(oversized_pid_bytes(PidBytes)),
         decode_status(oversized_port_bytes(PortBytes)),
         decode_status(oversized_ref_bytes(RefBytes)),
         decode_status(oversized_fun_bytes(FunBytes, FunCreatorBytes))},

    ok = net_kernel:stop(),

    %% Values decoded while their node/creation was exact-current became
    %% Internal in OTP. They therefore continue to equal the original values
    %% and now project through nonode@nohost after the stop.
    ExactStopped =
        {ExactPid =:= Pid,
         ExactPort =:= Port,
         ExactRef =:= Ref,
         ExactFun =:= Fun,
         fun_creator(ExactFun) =:= FunCreator,
         identity_nodes_equal(
           [ExactPid, ExactPort, ExactRef, fun_creator(ExactFun)],
           nonode@nohost)},

    %% The same bytes decoded only after stop retain the old distributed
    %% incarnation as External identities.
    StalePid = binary_to_term(PidBytes),
    StalePort = binary_to_term(PortBytes),
    StaleRef = binary_to_term(RefBytes),
    StaleFun = binary_to_term(FunBytes),
    StaleStopped =
        {StalePid =/= Pid,
         StalePort =/= Port,
         StaleRef =/= Ref,
         %% The stale encoded creator is likewise discarded.
         StaleFun =:= Fun,
         fun_creator(StaleFun) =:= FunCreator,
         identity_nodes_differ([StalePid, StalePort, StaleRef],
                               nonode@nohost),
         node(fun_creator(StaleFun)) =:= nonode@nohost},

    %% The retained stale pid, port, and ref keep the old node/creation
    %% referenced; the decoded fun above proves its stale wire creator does not.
    %% OTP's setnode/2 must skip the retained identity during same-name restart.
    {ok, _} = net_kernel:start([identity_provenance, shortnames]),
    SecondCreation = erlang:system_info(creation),
    Restarted =
        {SecondCreation =/= FirstCreation,
         ExactPid =:= Pid,
         ExactPort =:= Port,
         ExactRef =:= Ref,
         ExactFun =:= Fun,
         fun_creator(ExactFun) =:= FunCreator,
         StalePid =/= Pid,
         StalePort =/= Port,
         StaleRef =/= Ref,
         StaleFun =:= Fun,
         fun_creator(StaleFun) =:= FunCreator,
         node(StalePid) =:= node(Pid),
         node(StalePort) =:= node(Port),
         node(StaleRef) =:= node(Ref),
         node(fun_creator(StaleFun)) =:= node(FunCreator),
         PidBytes =/= term_to_binary(Pid),
         PortBytes =/= term_to_binary(Port),
         RefBytes =/= term_to_binary(Ref),
         FunBytes =/= term_to_binary(Fun),
         identity_nodes_differ([ForeignPid, ForeignPort, ForeignRef], node()),
         node(fun_creator(ForeignFun)) =:= node()},

    ok = net_kernel:stop(),
    io:format("REPORT=~w~n",
              [{ExactActive, ForeignActive, Oversized, ExactStopped,
                StaleStopped, Restarted}]),
    true = port_close(Port),
    halt(0).

fun_creator(Fun) ->
    {pid, Pid} = erlang:fun_info(Fun, pid),
    Pid.

identity_nodes_equal(Identities, Expected) ->
    lists:all(fun(Identity) -> node(Identity) =:= Expected end, Identities).

identity_nodes_differ(Identities, Expected) ->
    lists:all(fun(Identity) -> node(Identity) =/= Expected end, Identities).

decode_status(Bytes) ->
    try binary_to_term(Bytes) of
        _ -> accepted
    catch
        error:badarg -> badarg;
        Class:Reason -> {unexpected, Class, Reason}
    end.

%% Change only the first byte of the encoded node atom. The replacement has the
%% same length, so NEW_FUN_EXT's retained size field stays valid.
foreign_pid_bytes(<<131, 88, Rest/binary>>) ->
    <<131, 88, (foreign_node_atom(Rest))/binary>>.

foreign_port_bytes(<<131, 120, Rest/binary>>) ->
    <<131, 120, (foreign_node_atom(Rest))/binary>>.

foreign_ref_bytes(<<131, 90, Count:16, Rest/binary>>) ->
    <<131, 90, Count:16, (foreign_node_atom(Rest))/binary>>.

foreign_fun_bytes(FunBytes, PidBytes) ->
    PidBody = without_version(PidBytes),
    ForeignPidBody = without_version(foreign_pid_bytes(PidBytes)),
    replace_once(FunBytes, PidBody, ForeignPidBody).

foreign_node_atom(<<Tag, Length:8, First, Tail:(Length - 1)/binary,
                    Rest/binary>>)
    when Tag =:= 115; Tag =:= 119 ->
    <<Tag, Length:8, (different_atom_byte(First)),
      Tail/binary, Rest/binary>>;
foreign_node_atom(<<Tag, Length:16, First, Tail:(Length - 1)/binary,
                    Rest/binary>>)
    when Tag =:= 100; Tag =:= 118 ->
    <<Tag, Length:16, (different_atom_byte(First)),
      Tail/binary, Rest/binary>>.

different_atom_byte($z) -> $y;
different_atom_byte(_) -> $z.

oversized_pid_bytes(<<131, 88, Rest/binary>>) ->
    {Atom, <<_Id:32, Serial:32, Creation:32>>} = split_atom(Rest),
    <<131, 88, Atom/binary, 16#ffffffff:32, Serial:32, Creation:32>>.

oversized_port_bytes(<<131, 120, Rest/binary>>) ->
    {Atom, <<_Id:64, Creation:32>>} = split_atom(Rest),
    <<131, 120, Atom/binary, 16#ffffffffffffffff:64, Creation:32>>.

oversized_ref_bytes(<<131, 90, Count:16, Rest/binary>>) ->
    {Atom, <<Creation:32, _First:32, Remaining/binary>>} = split_atom(Rest),
    <<131, 90, Count:16, Atom/binary, Creation:32,
      16#ffffffff:32, Remaining/binary>>.

oversized_fun_bytes(FunBytes, PidBytes) ->
    PidBody = without_version(PidBytes),
    OversizedPidBody = without_version(oversized_pid_bytes(PidBytes)),
    replace_once(FunBytes, PidBody, OversizedPidBody).

without_version(<<131, Body/binary>>) ->
    Body.

split_atom(<<Tag, Length:8, Bytes:Length/binary, Rest/binary>>)
    when Tag =:= 115; Tag =:= 119 ->
    {<<Tag, Length:8, Bytes/binary>>, Rest};
split_atom(<<Tag, Length:16, Bytes:Length/binary, Rest/binary>>)
    when Tag =:= 100; Tag =:= 118 ->
    {<<Tag, Length:16, Bytes/binary>>, Rest}.

replace_once(Binary, Needle, Replacement)
    when byte_size(Needle) =:= byte_size(Replacement) ->
    case binary:match(Binary, Needle) of
        {Offset, Length} ->
            <<Prefix:Offset/binary, _Old:Length/binary, Suffix/binary>> =
                Binary,
            <<Prefix/binary, Replacement/binary, Suffix/binary>>;
        nomatch ->
            erlang:error(creator_pid_not_found)
    end.
