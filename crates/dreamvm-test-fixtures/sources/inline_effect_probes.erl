%% Message and relationship effects in loops of known length, for the laws that
%% bound how often an effect leaves the dispatcher (ADR 0061). Each entry runs
%% N rounds of one effect shape and returns `ok`.
%%
%% `call/2` is gen:call/3 written out: a monitor that doubles as the reply
%% alias, a request carrying `[alias|Mref]`, the reply sent to the alias, then
%% a demonitor. The sibling controls cover both ordinary and [flush] forms;
%% the OTP control also runs the real gen_server and gen call implementations.
%% `server/0` answers the same way gen:reply/2 does.
-module(inline_effect_probes).
-export([timer_receive/1, timer_start_cancel/1, gen_calls/1, gen_calls_sibling/1, gen_calls_sibling_flush/1,
         otp_gen_calls_sibling/1, ring_hops/2, self_sends/1, self_sends_hoisted/1,
         self_heap_identity/0, self_offheap_identity/0,
         self_heap_gc/0, self_offheap_gc/0, alias_replies/1,
         monitor_cycles/1, monitor_alias_cycles/1, demonitor_gc_boundary/1,
         server/0, relay/1, idle/0, minor_gc_rounds/1, etf_old_reserve/0]).

%% --- a gen_server-shaped call -------------------------------------------

gen_calls(N) ->
    Server = spawn(?MODULE, server, []),
    gen_calls(Server, N).

%% The test caller runs on scheduler 2; explicit server placement proves the
%% monitor, request, alias reply and demonitor cross the scheduler boundary.
%% Collect before the loop to materialize the fitting heap from its spawn floor.
gen_calls_sibling(N) ->
    Server = spawn_opt(?MODULE, server, [], [{scheduler, 1}]),
    erlang:garbage_collect(),
    gen_calls(Server, N).

gen_calls_sibling_flush(N) ->
    Server = spawn_opt(?MODULE, server, [], [{scheduler, 1}]),
    erlang:garbage_collect(),
    gen_calls_flush(Server, N).

gen_calls_flush(Server, 0) ->
    Server ! stop,
    ok;
gen_calls_flush(Server, N) ->
    Mref = erlang:monitor(process, Server, [{alias, demonitor}]),
    Server ! {'$gen_call', {self(), [alias | Mref]}, ping},
    receive
        {[alias | Mref], ok} ->
            true = erlang:demonitor(Mref, [flush]),
            gen_calls_flush(Server, N - 1)
    end.

%% Exercise the actual pinned gen_server, gen and proc_lib bytecode as well
%% as the expanded protocol controls above.
otp_gen_calls_sibling(N) ->
    {ok, Server} = gen_server:start(r2_sys_gen_server, [],
                                  [{spawn_opt, [{scheduler, 1}]}]),
    erlang:garbage_collect(),
    otp_gen_calls(Server, N),
    {N, none} = gen_server:call(Server, get),
    ok = gen_server:stop(Server),
    ok.

otp_gen_calls(_Server, 0) -> ok;
otp_gen_calls(Server, N) ->
    ok = gen_server:call(Server, increment),
    otp_gen_calls(Server, N - 1).

gen_calls(Server, 0) ->
    Server ! stop,
    ok;
gen_calls(Server, N) ->
    ok = call(Server, ping),
    gen_calls(Server, N - 1).

call(Server, Request) ->
    Mref = erlang:monitor(process, Server, [{alias, demonitor}]),
    Server ! {'$gen_call', {self(), [alias | Mref]}, Request},
    receive
        {[alias | Mref], Reply} ->
            true = erlang:demonitor(Mref),
            Reply;
        {'DOWN', Mref, _, _, Reason} ->
            exit(Reason)
    end.

server() ->
    receive
        {'$gen_call', {_From, [alias | Alias] = Tag}, ping} ->
            Alias ! {Tag, ok},
            server();
        stop ->
            ok
    end.

%% --- a token passed around a ring ---------------------------------------

ring_hops(Procs, Hops) when Procs >= 2 ->
    First = spawn(?MODULE, relay, [self()]),
    Last = build(Procs - 1, First, First),
    First ! {next, Last},
    First ! {token, Hops},
    receive
        done -> ok
    end.

build(0, _First, Prev) ->
    Prev;
build(N, First, Prev) ->
    New = spawn(?MODULE, relay, [First]),
    New ! {next, Prev},
    build(N - 1, First, New).

relay(Owner) ->
    receive
        {next, Next} -> relay(Owner, Next)
    end.

relay(Owner, Next) ->
    receive
        {token, 0} -> Owner ! done;
        {token, K} ->
            Next ! {token, K - 1},
            relay(Owner, Next)
    end.

%% --- sends to oneself ----------------------------------------------------

self_sends(0) ->
    ok;
self_sends(N) ->
    self() ! {ping, N},
    receive
        {ping, N} -> self_sends(N - 1)
    end.

%% Isolate the send from the separate self/0 BIF settlement in the cost law.
self_sends_hoisted(N) ->
    Self = self(),
    self_sends_hoisted(Self, N).

self_sends_hoisted(_, 0) ->
    ok;
self_sends_hoisted(Self, N) ->
    Self ! {ping, N},
    receive
        {ping, N} -> self_sends_hoisted(Self, N - 1)
    end.

%% OTP preserves the original boxed word for an on-heap self-send and copies
%% it for an off-heap queue. Check identity inside the receiving process while
%% the original dynamic term is still live, independently from the GC probe.
self_heap_identity() ->
    self_identity(on_heap, true).

self_offheap_identity() ->
    self_identity(off_heap, false).

self_identity(Mode, ExpectedSame) ->
    process_flag(message_queue_data, Mode),
    Ref = make_ref(),
    Message = {payload, {Ref, [Ref, Ref]}, <<1, 2, 3, 4>>},
    self() ! Message,
    receive
        {payload, _, _} = Received ->
            true = (Message =:= Received),
            ExpectedSame = erts_debug:same(Message, Received),
            ok
    end.

%% The compound first message must survive a full GC after its sender frame
%% returns. The second message checks publication order, and the off-heap twin
%% must keep the ordinary copy-and-settle path.
self_heap_gc() ->
    self_gc(on_heap).

self_offheap_gc() ->
    self_gc(off_heap).

self_gc(Mode) ->
    process_flag(message_queue_data, Mode),
    Nonce = make_ref(),
    self_gc_send_unretained(self(), Nonce),
    true = erlang:garbage_collect(),
    receive
        First ->
            {first, {FirstRef, [one, two, three]}, <<1, 2, 3, 4>>} = First,
            true = is_reference(FirstRef)
    end,
    receive
        Second -> {second, Nonce} = Second, ok
    end.

self_gc_send_unretained(Self, Nonce) ->
    Self ! {first, {make_ref(), [one, two, three]}, <<1, 2, 3, 4>>},
    Self ! {second, Nonce},
    ok.

%% --- sends to one's own alias --------------------------------------------

alias_replies(N) ->
    alias_replies(erlang:alias(), N).

alias_replies(Alias, 0) ->
    true = erlang:unalias(Alias),
    ok;
alias_replies(Alias, N) ->
    Alias ! {reply, N},
    receive
        {reply, N} -> alias_replies(Alias, N - 1)
    end.

%% --- monitor and demonitor of a live process -----------------------------

monitor_cycles(N) ->
    Target = spawn(?MODULE, idle, []),
    monitor_cycles(Target, N).

monitor_cycles(Target, 0) ->
    Target ! stop,
    ok;
monitor_cycles(Target, N) ->
    Mref = erlang:monitor(process, Target),
    true = erlang:demonitor(Mref),
    monitor_cycles(Target, N - 1).

idle() ->
    receive stop -> ok end.

monitor_alias_cycles(N) ->
    Target = spawn(?MODULE, idle, []),
    monitor_alias_cycles(Target, N).

monitor_alias_cycles(Target, 0) ->
    Target ! stop,
    ok;
monitor_alias_cycles(Target, N) ->
    Mref = erlang:monitor(process, Target, [{alias, demonitor}]),
    true = erlang:demonitor(Mref),
    monitor_alias_cycles(Target, N - 1).

%% A successful non-tail process BIF must honor existing GC pressure before
%% its continuation executes.
demonitor_gc_boundary(Reference) ->
    true = erlang:demonitor(Reference),
    reached.

%% Keep fresh data live across each fitting Minor, plus a genuinely Old list.
%% Call the same internal primitive as the public wrapper, so record-option
%% construction is outside this collector census. Results verify data and mode.
minor_gc_rounds(N) ->
    process_flag(min_heap_size, 8192),
    process_flag(fullsweep_after, 65535),
    Old = lists:seq(1, 32),
    true = erlang:garbage_collect(),
    true = erts_internal:garbage_collect(minor),
    ExpectedSum = N * (N + 3) div 2,
    ExpectedMinors = N + 1,
    {32, ExpectedSum} = minor_gc_rounds(N, Old, 0),
    {garbage_collection, Info} = process_info(self(), garbage_collection),
    {minor_gcs, ExpectedMinors} = lists:keyfind(minor_gcs, 1, Info),
    ok.

minor_gc_rounds(0, Old, Sum) -> {length(Old), Sum};
minor_gc_rounds(N, Old, Sum) ->
    Box = minor_gc_box(N),
    true = erts_internal:garbage_collect(minor),
    minor_gc_rounds(N - 1, Old, Sum + element(2, Box)).

minor_gc_box(N) -> {N, N + 1}.

%% Grow the semantic Young limit after creating a small retained Old reserve.
%% Decoding fits Young, so physical cursor refusal must not bill another GC.
etf_old_reserve() ->
    process_flag(min_heap_size, 233),
    process_flag(fullsweep_after, 65535),
    put(encoded, <<131, 107, 512:16, 0:4096>>),
    Old = lists:seq(1, 32),
    true = erts_internal:garbage_collect(major),
    true = erts_internal:garbage_collect(minor),
    {garbage_collection, Before} = process_info(self(), garbage_collection),
    {minor_gcs, Minors} = lists:keyfind(minor_gcs, 1, Before),
    ExpectedMinors = Minors + 1,
    process_flag(min_heap_size, 4096),
    true = erts_internal:garbage_collect(minor),
    Decoded = binary_to_term(get(encoded)),
    {garbage_collection, After} = process_info(self(), garbage_collection),
    {minor_gcs, ExpectedMinors} = lists:keyfind(minor_gcs, 1, After),
    32 = length(Old),
    512 = length(Decoded),
    etf_zeros(Decoded).

etf_zeros([]) -> ok;
etf_zeros([0 | Tail]) -> etf_zeros(Tail).

%% A long deadline isolates arm/cancel effects from wall-clock expiry.
timer_start_cancel(0) -> ok;
timer_start_cancel(N) ->
    Ref = erlang:start_timer(60000, self(), ok),
    true = is_integer(erlang:cancel_timer(Ref)),
    timer_start_cancel(N - 1).

%% Leave a genuine armed receive deadline for each message removal.
timer_receive(0) -> ok;
timer_receive(N) ->
    erlang:send_after(10, self(), tick),
    receive
        tick -> timer_receive(N - 1)
    after 60000 ->
        timer_receive_timeout
    end.
