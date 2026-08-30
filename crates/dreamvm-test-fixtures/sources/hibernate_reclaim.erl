%% Hibernation's two load-bearing duties, self-asserted against OTP 29.
%%
%% `erlang:hibernate/0` (OTP 28+) is NOT a BIF: the loader rewrites the remote
%% call into the `i_hibernate` instruction (`erts/emulator/beam/emu/ops.tab:896`),
%% whose body (`emu/trace_instrs.tab:123`) calls the SAME
%% `erts_hibernate(c_p, reg, 0)` that `erlang:hibernate/3` calls
%% (`beam_common.c:1568`). So both spellings owe the caller the same two things,
%% and this fixture pins both -- for both arities:
%%
%%   1. THE SHRINK. `erts_hibernate` full-sweeps through
%%      `erts_garbage_collect_hibernate` (`erl_gc.c:973`), compacting both
%%      generations into one exactly-sized heap. It is the entire point of the
%%      verb, and it is BEAM-visible: `process_info(P, total_heap_size)` on a
%%      hibernating process collapses. OTP 29's `gen_server:loop_hibernate`
%%      (`gen_server.erl:2337`) calls `erlang:hibernate/0`, so every idle
%%      `{noreply, State, hibernate}` server on the node rides this path.
%%
%%   2. THE NON-EMPTY-MAILBOX GUARD. `erts_hibernate` shrinks only
%%      `if (!erts_proc_sig_fetch(c_p))` -- with anything already queued it
%%      skips the GC and leaves `ERTS_PSFLG_ACTIVE` set, so the process is
%%      rescheduled at once and runs its continuation. A VM that parks
%%      unconditionally instead WEDGES that process forever: the message was
%%      already delivered, so no later wake-on-send is ever coming.
%%
%% Self-asserting: `probe/0` returns `ok` only if every arm holds, so a
%% divergence is a value difference, not a silent pass.
-module(hibernate_reclaim).

-export([probe/0, probe3/0, shrink0/1, shrink3/1, queued0/1, queued3/1,
         resume3/1, resume3_args/3, resume3_big/1]).

%% How much garbage to make before hibernating. The cons spine is comfortably
%% past any initial-heap floor on both VMs, so a heap that did NOT shrink is
%% unmistakable. (The garbage is built locally rather than with `lists:seq/2`,
%% and the park poll spins on `receive after` rather than `timer:sleep/1`, so
%% this fixture pulls in NO OTP module -- it runs in a bare VM with nothing but
%% the `erlang` BIFs loaded.)
-define(GARBAGE, 20000).

%% ---------------------------------------------------------------------------
%% Arm 1 -- the shrink (hibernate/0: stack KEPT, resumes after the call)
%% ---------------------------------------------------------------------------

shrink0(Parent) ->
    receive go -> ok end,
    Parent ! {before, self(), grow()},
    erlang:hibernate(),
    %% Control resumes HERE (stack intact), unlike hibernate/3.
    receive wake -> Parent ! {resumed, self(), hibernate0} end.

%% ---------------------------------------------------------------------------
%% Arm 2 -- the shrink (hibernate/3: stack DISCARDED, resumes via the MFA)
%% ---------------------------------------------------------------------------

shrink3(Parent) ->
    receive go -> ok end,
    Parent ! {before, self(), grow()},
    erlang:hibernate(?MODULE, resume3_big, [Parent]).

resume3_big(Parent) ->
    receive wake -> Parent ! {resumed, self(), hibernate3} end.

%% Allocate and drop a big term, then report the heap it left behind. The term
%% is dead by the time we hibernate, so the sweep must be able to reclaim it.
grow() ->
    Big = seq(?GARBAGE, []),
    ?GARBAGE = length(Big),
    {total_heap_size, Before} = erlang:process_info(self(), total_heap_size),
    Before.

seq(0, Acc) -> Acc;
seq(N, Acc) -> seq(N - 1, [N | Acc]).

%% ---------------------------------------------------------------------------
%% Arms 3 + 4 -- the non-empty-mailbox guard
%% ---------------------------------------------------------------------------

%% `start` is consumed selectively; `payload` is STILL QUEUED when hibernate/0
%% runs. OTP does not park -- it resumes straight into the receive below.
queued0(Parent) ->
    receive start -> ok end,
    erlang:hibernate(),
    receive payload -> Parent ! {woke, self(), hibernate0} end.

queued3(Parent) ->
    receive start -> ok end,
    erlang:hibernate(?MODULE, resume3, [Parent]).

resume3(Parent) ->
    receive payload -> Parent ! {woke, self(), hibernate3} end.

%% ---------------------------------------------------------------------------
%% The probe
%% ---------------------------------------------------------------------------

probe() ->
    ok = shrinks(fun shrink0/1, hibernate0),
    ok = shrinks(fun shrink3/1, hibernate3),
    ok = resumes_with_queued_message(fun queued0/1, hibernate0),
    ok = resumes_with_queued_message(fun queued3/1, hibernate3),
    ok.

%% Purpose-specific oracle for the selected hibernate/3 transaction. Keeping
%% this separate from probe/0 lets DREAM prove the replacement-MFA cut without
%% depending on the independently migrated hibernate/0 admission path.
probe3() ->
    ok = resumes_with_ordered_args(),
    ok = resumes_with_queued_message(fun queued3/1, hibernate3),
    ok.

resumes_with_ordered_args() ->
    Self = self(),
    P = spawn(fun() ->
                      receive go -> ok end,
                      erlang:hibernate(?MODULE, resume3_args, [Self, ordered, 42])
              end),
    P ! go,
    ok = await_parked(P, hibernate3_args, 500),
    P ! wake,
    receive
        {resumed_args, P, ordered, 42} -> ok
    after 5000 ->
        erlang:error({lost_hibernate3_args, erlang:process_info(P, status)})
    end.

resume3_args(Parent, Tag, Value) ->
    Parent ! {resumed_args, self(), Tag, Value}.

%% A hibernating process's heap must be a small fraction of what it held when it
%% went to sleep. The assertion is a RATIO, not an absolute word count: DREAM's
%% heap model is its own (cells, not BEAM words), so only the collapse is a
%% cross-VM invariant. 20x is far inside both VMs' actual behaviour (OTP shrinks
%% ~75000 -> single digits) while staying insensitive to either one's minimum
%% heap floor.
shrinks(Body, Tag) ->
    Self = self(),
    P = spawn(fun() -> Body(Self) end),
    P ! go,
    Before = receive {before, P, B} -> B after 5000 -> erlang:error({no_sample, Tag}) end,
    ok = await_parked(P, Tag, 500),
    {total_heap_size, After} = erlang:process_info(P, total_heap_size),
    true = (Before > 20 * After) orelse erlang:error({no_shrink, Tag, Before, After}),
    %% The parked process is still a live, ordinary, message-driven process.
    P ! wake,
    receive {resumed, P, Tag} -> ok after 5000 -> erlang:error({no_resume, Tag}) end.

%% A hibernate with something already in the mailbox must NOT park: the message
%% is already delivered, so a park is a permanent wedge, not a wait.
resumes_with_queued_message(Body, Tag) ->
    Self = self(),
    P = spawn(fun() -> Body(Self) end),
    P ! start,
    P ! payload,
    receive
        {woke, P, Tag} -> ok
    after 5000 ->
        erlang:error({wedged_on_queued_message, Tag, erlang:process_info(P, status)})
    end.

%% Poll until the target has actually reached its hibernate park. A hibernating
%% process reports `{status, waiting}` -- OTP exposes no separate hibernated
%% status to Erlang.
await_parked(_P, Tag, 0) ->
    erlang:error({never_parked, Tag});
await_parked(P, Tag, Fuel) ->
    case erlang:process_info(P, status) of
        {status, waiting} -> ok;
        _ ->
            receive after 10 -> ok end,
            await_parked(P, Tag, Fuel - 1)
    end.
