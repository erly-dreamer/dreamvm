%% process_info_cross_o4b: cross-process `process_info/2` snapshot oracle for the
%% O4b key set (observability O4b, ADR 0016 /
%% docs/design/observability-o4-introspection.md).
%%
%% Process A spawns worker B. B:
%%   1. seeds its process dictionary with two ordinary entries
%%      ({colour, blue}, {count, 7}) plus the process label key
%%      '$process_label' = {my_worker, 1} (what proc_lib:set_label/1 writes),
%%   2. descends into a `try` whose body parks in a `receive` -- so a catch
%%      frame is live on B's stack while it is parked (catchlevel >= 1), and
%%   3. waits for the `stop` message.
%%
%% While B is parked, A introspects it for the O4b snapshot keys. Each value
%% lives in B's layer-7 ProcessImpl (pdict / catch_stack / y_stack / call_stack),
%% reachable only from B's own dispatch context, so DREAM serves them via the
%% O4a introspection-signal substrate (parked request, B serves at its next slot
%% via the shared process_info_self_exec_state builder, A traps and resumes).
%%
%% run/0 returns a tagged proplist so the scheduler-driven differential oracle
%% can pin each reply against live OTP 29.0.1. The pid/ref-bearing parts (B's
%% pid) are pinned by position; the term shapes are pinned per the O4 design's
%% section-7/8 normalisation (semantic values exact; layout-dependent counts --
%% stack_size -- pinned structurally).
-module(process_info_cross_o4b).
-export([run/0, worker/1]).

worker(Parent) ->
    put(colour, blue),
    put(count, 7),
    %% proc_lib:set_label/1 stores the label under '$process_label'; write it
    %% directly so the fixture has no proc_lib dependency.
    put('$process_label', {my_worker, 1}),
    try
        ready_and_wait(Parent)
    catch
        _:_ -> caught
    end.

ready_and_wait(Parent) ->
    Parent ! {ready, self()},
    receive
        stop -> done
    end.

run() ->
    put(run_marker, found),
    Parent = self(),
    B = spawn(?MODULE, worker, [Parent]),
    %% Synchronise: B signals readiness once it is parked in the receive inside
    %% the `try`. After this, B's pdict, catch frame, and stack are stable.
    receive
        {ready, B} -> ok
    end,
    Dictionary = process_info(B, dictionary),
    DictColour = process_info(B, {dictionary, colour}),
    DictAbsent = process_info(B, {dictionary, no_such_key}),
    StackSize  = process_info(B, stack_size),
    CatchLevel = process_info(B, catchlevel),
    Label      = process_info(B, label),
    Backtrace  = process_info(B, backtrace),
    %% Self-introspection rides the SAME builder (one builder, two entry points).
    %% A has no '$process_label', so its label is `undefined` -- pins the unset
    %% path through the self-intercept. A's own dictionary is read live here.
    %% (We do NOT pin A's self catchlevel/stack_size: those depend on the
    %% surrounding eval/spawn harness frames, not on DREAM/OTP semantics; the
    %% builder's catchlevel/stack_size logic is pinned by the cross-process B
    %% assertions, which share the exact same code path.)
    SelfLabel = process_info(self(), label),
    SelfDict  = process_info(self(), {dictionary, run_marker}),
    B ! stop,
    {ok, B,
     [{dictionary, Dictionary},
      {dict_colour, DictColour},
      {dict_absent, DictAbsent},
      {stack_size, StackSize},
      {catchlevel, CatchLevel},
      {label, Label},
      {backtrace, Backtrace},
      {self_label, SelfLabel},
      {self_dict, SelfDict}]}.
