%% Across engines the CLI compares each row's shape, queue mode, and copy
%% equality; the receiver's flat_size, heap_size and total_heap_size columns
%% are per-engine observations (positive heap, total >= heap, and a large
%% copied message costing more than a scalar one). The empty map is the one
%% literal shape: OTP has no run-time empty map. Each shape is sent to a
%% receiver in both queue modes, and a second copy sent after the receiver's
%% first report (flat, heap, and total sizes) must compare equal to the first.
-module(send_identity_message_sizes).
-export([run/0, receiver/1, send_copy_boundary/0, send_copy_shapes/0, send_copy_scaling/0, send_copy_destinations/0, send_copy_self_alias/0, send_copy_traced_self/0, send_copy_self_gates/0, send_copy_self_gates_unconstrained/0, send_copy_global_fun_two_hops/0, fiber_alias_copy/1, fiber_alias_copy_oracle/0, send_copy_seq_boundaries/0]).

run() ->
    P = self(),
    R = make_ref(),
    %% Zero the compiler cannot see. OTP sends a literal by reference, so every
    %% constant in a shape would drop out of the copied words; building from
    %% Z keeps each shape a run-time term that a message must copy whole.
    Z = erlang:phash2(R, 1),
    Nil = lists:sublist([P], Z),
    Float = 1.5 + Z,
    Big = 1 bsl (80 + Z),
    Map = fun(Pairs) -> maps:from_list(Pairs) end,
    Shapes = [
        P,
        R,
        {P, P},
        {P, R, R},
        [P, {R, P}, Nil],
        lists:duplicate(300, P),
        {R, lists:duplicate(50, {P, R})},
        {Float, Float},
        [Big, Big],
        {-0.25 + Z, -(1 bsl (90 + Z)), P},
        lists:duplicate(100, {2.5 + Z, (1 bsl (70 + Z))}),
        list_to_binary([$a, $b, $c + Z]),
        {binary:copy(<<"x">>, 60), binary:copy(<<"x">>, 60)},
        [binary:copy(<<"y">>, 33), P, Float, binary:copy(<<>>, 1)],
        binary:copy(<<"z">>, 200),
        Map([{a, 1}, {b, P}, {c, Float}]),
        {Map([{k, v}]), Map([{k, v}])},
        Map([{x, Map([{y, [R, P]}])}, {z, list_to_binary([$m + Z])}]),
        lists:duplicate(20, Map([{id, R}, {who, P}])),
        Map([{I, I} || I <- lists:seq(1, 32)]),
        #{},
        {binary:copy(<<"a">>, 100), binary:copy(<<"b">>, 300)},
        begin SharedA = binary:copy(<<"c">>, 200), {SharedA, SharedA} end,
        begin SharedB = binary:copy(<<"d">>, 400), {binary:part(SharedB, 0, 100), binary:part(SharedB, 100, 200)} end,
        [binary:copy(<<"e">>, 128), P, Map([{k, binary:copy(<<"f">>, 90)}])]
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
            %% OTP asks for the collection a large message needs when a BIF
            %% returns; a yield is the one boundary DREAM shares with it.
            erlang:yield(),
            {heap_size, Heap} = process_info(self(), heap_size),
            {total_heap_size, Total} = process_info(self(), total_heap_size),
            Parent ! {first, self(), erts_debug:flat_size(First), Heap, Total},
            receive
                {msg2, Second} ->
                    Parent ! {second, self(), First =:= Second}
            end
    end.


%% Construct before the measured sends so only copied message words vary.
send_copy_boundary() ->
    Payloads = [list_to_tuple(lists:duplicate(N, 42)) || N <- [62, 63, 64]],
    send_copy_rows(Payloads).

send_copy_shapes() ->
    Shared = lists:duplicate(40, 42),
    Literal = copy_literal(),
    Mixed = list_to_tuple([Literal | lists:duplicate(63, 42)]),
    send_copy_rows([{Shared, Shared}, Literal, Mixed]).

copy_literal() ->
    {42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,
     42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,
     42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,
     42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,42}.

%% A small copied message costs no less than a scalar one and a large one costs
%% more. A native call's cost can drift while a live scheduler calibrates it, so
%% each round measures the three sends back to back and the medians of the
%% per-round differences are taken after warm-up rounds.
send_copy_scaling() ->
    %% Keep collection work outside the measured sends.
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    Small = list_to_tuple(lists:duplicate(10, 42)),
    Large = list_to_tuple(lists:duplicate(4000, 42)),
    Parent = self(),
    Pid = spawn_opt(fun() -> Parent ! ready, copy_boundary_receiver() end,
                    [{message_queue_data, off_heap}]),
    receive ready -> ok end,
    _ = send_copy_rounds(Pid, Small, Large, 300),
    Rounds = send_copy_rounds(Pid, Small, Large, 201),
    Pid ! stop,
    [median([S || {S, _} <- Rounds]), median([L || {_, L} <- Rounds])].

send_copy_rounds(Pid, Small, Large, N) ->
    [begin
         Scalar = send_copy_measure(Pid, 42),
         SmallCost = send_copy_measure(Pid, Small),
         LargeCost = send_copy_measure(Pid, Large),
         {SmallCost - Scalar, LargeCost - Scalar}
     end || _ <- lists:seq(1, N)].

median(Xs) ->
    lists:nth(length(Xs) div 2 + 1, lists:sort(Xs)).

send_copy_rows(Payloads) ->
    Parent = self(),
    Pid = spawn_opt(fun() -> Parent ! ready, copy_boundary_receiver() end,
                    [{message_queue_data, off_heap}]),
    receive ready -> ok end,
    Deltas = [begin
                  Scalar = send_copy_measure(Pid, 42),
                  Compound = send_copy_measure(Pid, Payload),
                  Compound - Scalar
              end || Payload <- Payloads],
    Pid ! stop,
    Deltas.

send_copy_measure(Pid, Payload) ->
    {reductions, Before} = process_info(self(), reductions),
    Payload = Pid ! Payload,
    {reductions, After} = process_info(self(), reductions),
    After - Before.

copy_boundary_receiver() ->
    receive stop -> ok; _ -> copy_boundary_receiver() end.


send_copy_destinations() ->
    %% Keep collection work outside the matched sender brackets.
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    Payload = list_to_tuple(lists:duplicate(64, 42)),
    Parent = self(),
    Owner = spawn(fun() ->
        Alias = alias([priority]),
        Parent ! {alias, self(), Alias},
        receive deactivate -> true = unalias(Alias), Parent ! {inactive, self()} end,
        receive stop -> ok end
    end),
    Alias = receive {alias, Owner, A} -> A end,
    Active = send_copy_delta(Alias, Payload),
    Priority = send_copy_priority_delta(Alias, Payload),
    Owner ! deactivate,
    receive {inactive, Owner} -> ok end,
    Inactive = send_copy_delta(Alias, Payload),
    Ref = monitor(process, Owner),
    Owner ! stop,
    receive {'DOWN', Ref, process, Owner, normal} -> ok end,
    DeadAlias = send_copy_delta(Alias, Payload),
    DeadPid = send_copy_delta(Owner, Payload),
    process_flag(message_queue_data, on_heap),
    SelfOn = send_copy_delta(self(), Payload),
    _ = erlang:seq_trace(label, send_copy),
    _ = erlang:seq_trace(send, true),
    SeqSelf = send_copy_delta(self(), Payload),
    _ = erlang:seq_trace(sequential_trace_token, []),
    erase_copy_messages(),
    process_flag(message_queue_data, off_heap),
    %% A later received signal passes the mode conversion before measuring.
    self() ! send_copy_barrier,
    receive send_copy_barrier -> ok end,
    SelfOff = send_copy_delta(self(), Payload),
    process_flag(message_queue_data, on_heap),
    erase_copy_messages(),
    [Active, Priority, Inactive, DeadAlias, DeadPid, SelfOn, SeqSelf, SelfOff].

%% Exercise fitting same-owner alias copies in both queue modes. Shared
%% subgraphs are copied by occurrence, while literal payloads stay literal.
send_copy_self_alias() ->
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    Tuple = list_to_tuple(lists:duplicate(64, 42)),
    Shared = lists:duplicate(40, 42),
    Alias = alias([priority]),
    OnTuple = send_copy_delta(Alias, Tuple),
    OnShared = send_copy_delta(Alias, {Shared, Shared}),
    OnLiteral = send_copy_delta(Alias, copy_literal()),
    erase_copy_messages(),
    Alias ! Tuple,
    %% The observation window is the exact sent value: a value-different
    %% arrival or no arrival must fail loudly here, not silently record a
    %% non-identity result. The identity check stays in the receiver.
    OnSame = receive OnValue when OnValue =:= Tuple ->
                 erts_debug:same(Tuple, OnValue)
             after 5000 -> erlang:error(alias_value_mismatch)
             end,
    process_flag(message_queue_data, off_heap),
    self() ! send_copy_barrier,
    receive send_copy_barrier -> ok end,
    OffTuple = send_copy_delta(Alias, Tuple),
    OffShared = send_copy_priority_delta(Alias, {Shared, Shared}),
    erase_copy_messages(),
    Alias ! Tuple,
    OffSame = receive OffValue when OffValue =:= Tuple ->
                  erts_debug:same(Tuple, OffValue)
              after 5000 -> erlang:error(alias_value_mismatch)
              end,
    true = unalias(Alias),
    [OnTuple, OnShared, OnLiteral, OffTuple, OffShared, OnSame, OffSame].

%% A forwarded list of external funs retains their global identity. Its
%% seventeen cons cells occupy 34 copied words on both hops.
send_copy_global_fun_two_hops() ->
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    Parent = self(),
    self() ! {erlang, abs, 1},
    {Module, Function, Arity} = receive Parts -> Parts end,
    Fun = erlang:make_fun(Module, Function, Arity),
    Payload = lists:duplicate(17, Fun),
    Receiver = spawn_opt(fun() ->
        Parent ! fun_copy_ready,
        receive 42 -> Parent ! fun_copy_scalar_ready end,
        receive List ->
            Scalar = send_copy_measure(Parent, 42),
            receive fun_copy_forward_ready -> ok end,
            Compound = send_copy_measure(Parent, List),
            Parent ! {forwarded, Compound - Scalar}
        end
    end, [{message_queue_data, on_heap}, {min_heap_size, 65536}]),
    receive fun_copy_ready -> ok end,
    Scalar = send_copy_measure(Receiver, 42),
    receive fun_copy_scalar_ready -> ok end,
    Compound = send_copy_measure(Receiver, Payload),
    First = Compound - Scalar,
    receive 42 -> Receiver ! fun_copy_forward_ready end,
    Returned = receive List when is_list(List) -> List end,
    Second = receive {forwarded, Delta} -> Delta end,
    [First, Second, lists:all(fun(F) -> F(-9) =:= 9 end, Returned)].

%% A BEAM sender replies through a native caller's process alias. The scalar
%% baseline uses an alias envelope of the same shape and reference size.
fiber_alias_copy(Alias) ->
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    Baseline = alias(),
    Scalar = send_copy_measure(Baseline, {[alias | Baseline], 42}),
    Payload = lists:duplicate(64, 42),
    Compound = send_copy_measure(Alias, {[alias | Alias], Payload}),
    unalias(Baseline),
    Compound - Scalar.

fiber_alias_copy_oracle() ->
    Parent = self(),
    spawn(fun() ->
        Alias = alias(),
        Parent ! {fiber_alias, Alias},
        receive {[alias | Alias], Payload} -> Parent ! {fiber_reply, Payload} end
    end),
    Alias = receive {fiber_alias, Ref} -> Ref end,
    Debit = fiber_alias_copy(Alias),
    Payload = receive {fiber_reply, Reply} -> Reply end,
    [Debit, Payload =:= lists:duplicate(64, 42)].

%% Ordinary PID sends price only the payload. Alias signals also copy the
%% captured sequential token and its info-tuple slot.
send_copy_seq_boundaries() ->
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    Parent = self(),
    Owner = spawn(fun() ->
        Alias = alias(),
        Parent ! {seq_copy_ready, self(), Alias},
        receive stop -> ok end
    end),
    Alias = receive {seq_copy_ready, Owner, A} -> A end,
    PidPayload = list_to_tuple(lists:duplicate(60, 42)),
    AliasPayload = list_to_tuple(lists:duplicate(50, 42)),
    Label = lists:duplicate(16, 99),
    erlang:seq_trace(label, seq_label),
    erlang:seq_trace(send, true),
    OrdinarySmall = send_copy_delta(Owner, PidPayload),
    AliasSmall = send_copy_delta(Alias, AliasPayload),
    erlang:seq_trace(label, Label),
    OrdinaryLarge = send_copy_delta(Owner, PidPayload),
    AliasLarge = send_copy_delta(Alias, AliasPayload),
    erlang:seq_trace(sequential_trace_token, []),
    Owner ! stop,
    [OrdinarySmall, OrdinaryLarge, AliasSmall, AliasLarge].

send_copy_delta(Target, Payload) ->
    Scalar = send_copy_measure(Target, 42),
    Compound = send_copy_measure(Target, Payload),
    Compound - Scalar.

erase_copy_messages() ->
    receive 42 -> erase_copy_messages(); Message when is_tuple(Message) -> erase_copy_messages()
    after 0 -> ok end.


send_copy_priority_delta(Target, Payload) ->
    Scalar = send_copy_priority_measure(Target, 42),
    Compound = send_copy_priority_measure(Target, Payload),
    Compound - Scalar.

send_copy_priority_measure(Target, Payload) ->
    {reductions, Before} = process_info(self(), reductions),
    ok = erlang:send(Target, Payload, [priority]),
    {reductions, After} = process_info(self(), reductions),
    After - Before.


send_copy_traced_self() ->
    Payload = list_to_tuple(lists:duplicate(64, 42)),
    Tracer = spawn(fun copy_boundary_receiver/0),
    process_flag(message_queue_data, on_heap),
    1 = erlang:trace(self(), true, [send, {tracer, Tracer}]),
    Delta = send_copy_delta(self(), Payload),
    1 = erlang:trace(self(), false, [send]),
    receive 42 -> ok end,
    Same = receive Received when is_tuple(Received) -> erts_debug:same(Payload, Received) end,
    Tracer ! stop,
    [Delta, Same].


send_copy_self_gates() ->
    %% Isolate the sender debit from a collection inside either measurement.
    process_flag(min_heap_size, 65536),
    erlang:garbage_collect(),
    send_copy_self_gates_probe().

send_copy_self_gates_unconstrained() ->
    [_, Same] = send_copy_self_gates_probe(),
    [Same].

send_copy_self_gates_probe() ->
    Parent = self(),
    Payload = list_to_tuple(lists:duplicate(64, 42)),
    Tracer = spawn(fun copy_boundary_receiver/0),
    process_flag(message_queue_data, on_heap),
    1 = erlang:trace(self(), true, [send, 'receive', {tracer, Tracer}]),
    _ = spawn(fun() -> Parent ! older_signal end),
    erlang:yield(),
    self() ! older_self,
    Delta = send_copy_delta(self(), Payload),
    1 = erlang:trace(self(), false, [send, 'receive']),
    receive older_signal -> ok end,
    receive older_self -> ok end,
    receive 42 -> ok end,
    Same = receive Received when is_tuple(Received) -> erts_debug:same(Payload, Received) end,
    Tracer ! stop,
    [Delta, Same].
