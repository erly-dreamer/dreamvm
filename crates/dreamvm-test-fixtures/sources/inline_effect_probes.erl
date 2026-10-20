%% Message and relationship effects in loops of known length, for the laws that
%% bound how often an effect leaves the dispatcher (ADR 0061). Each entry runs
%% N rounds of one effect shape and returns `ok`.
%%
%% `call/2` is gen:call/3 written out: a monitor that doubles as the reply
%% alias, a request carrying `[alias|Mref]`, the reply sent to the alias, then
%% a demonitor (without `flush`, which this harness cannot yet run: see the
%% laws file). `server/0` answers the same way gen:reply/2 does.
-module(inline_effect_probes).
-export([gen_calls/1, ring_hops/2, self_sends/1, self_sends_hoisted/1,
         self_heap_gc/0, self_offheap_gc/0, alias_replies/1,
         monitor_cycles/1, monitor_alias_cycles/1, server/0, relay/1, idle/0]).

%% --- a gen_server-shaped call -------------------------------------------

gen_calls(N) ->
    Server = spawn(?MODULE, server, []),
    gen_calls(Server, N).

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

%% The compound first message must survive a full GC after its send. The
%% off-heap twin must keep the ordinary copy-and-settle path.
self_heap_gc() ->
    self_gc(on_heap).

self_offheap_gc() ->
    self_gc(off_heap).

self_gc(Mode) ->
    process_flag(message_queue_data, Mode),
    Self = self(),
    Ref = make_ref(),
    Self ! {first, {Ref, [one, two, three]}, <<1, 2, 3, 4>>},
    Self ! {second, Ref},
    true = erlang:garbage_collect(),
    receive {first, {Ref, [one, two, three]}, <<1, 2, 3, 4>>} -> ok end,
    receive {second, Ref} -> ok end.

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
