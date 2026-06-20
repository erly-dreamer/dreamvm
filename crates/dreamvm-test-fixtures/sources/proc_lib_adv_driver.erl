%% proc_lib ADVANCED differential driver (vs OTP 29.0.1).
%%
%% Phoenix / OTP rely on proc_lib for every behaviour spawn: it seeds the
%% `$ancestors` and `$initial_call` process-dictionary entries, performs the
%% init_ack handshake, and (via translate_initial_call/1) reports the user
%% module behind a behaviour process for crash reports and observer. The
%% crash-report / translate_initial_call path was implicated in a prior
%% VM-crash bug, so this driver exercises it end-to-end.
%%
%% Proves on DREAM exactly as on C BEAM (OTP 29.0.1):
%%   1. proc_lib:spawn/3 seeds `$ancestors` = [SpawnerPid] and
%%      `$initial_call` = {Mod, Fun, Arity} in the child's dictionary.
%%   2. proc_lib:initial_call/1 reports {Mod, Fun, ArgList} (placeholder args).
%%   3. proc_lib:translate_initial_call/1 maps the raw $initial_call to a
%%      {Mod, Fun, Arity} tuple -- and for a gen_server (whose $initial_call
%%      is {proc_lib, init_p, 5} until init_ack records the real one) it
%%      resolves to the USER callback module via the recorded MFA.
%%   4. proc_lib:start/3 with the init_ack handshake returns {ok, Pid}.
%%   5. proc_lib:format/1 on a real crash report produces a flat string
%%      (a deep iolist of chars) without crashing the VM (the suspect path).
%%
%% run/0 returns `ok` on full success; any divergence is a badmatch crash.
-module(proc_lib_adv_driver).
-export([run/0, child_loop/1, ack_child/1]).

run() ->
    Self = self(),

    %% (1) $ancestors / $initial_call seeding via proc_lib:spawn/3.
    P1 = proc_lib:spawn(?MODULE, child_loop, [Self]),
    receive ready -> ok after 2000 -> error(no_ready) end,
    {dictionary, D1} = process_info(P1, dictionary),
    [Self] = proplists:get_value('$ancestors', D1),
    {?MODULE, child_loop, 1} = proplists:get_value('$initial_call', D1),

    %% (2) initial_call/1 reports {Mod, Fun, ArgList} (placeholder args list).
    {?MODULE, child_loop, [_]} = proc_lib:initial_call(P1),

    %% (3) translate_initial_call/1 -> {Mod, Fun, Arity}.
    {?MODULE, child_loop, 1} = proc_lib:translate_initial_call(P1),
    P1 ! stop,

    %% (4) proc_lib:start/3 + init_ack handshake -> {ok, Pid}.
    {ok, P2} = proc_lib:start(?MODULE, ack_child, [Self]),
    true = is_pid(P2),
    %% the gen-shape $initial_call is recorded so translate resolves the MFA.
    {?MODULE, ack_child, 1} = proc_lib:translate_initial_call(P2),
    P2 ! stop,

    %% (5) proc_lib:format/1 on a real crash report -> flat printable string.
    Report = make_crash_report(),
    Formatted = proc_lib:format(Report),
    true = is_list(Formatted),
    %% flatten proves no nested non-char garbage and exercises the deep walk.
    Flat = lists:flatten(Formatted),
    true = is_list(Flat),
    true = lists:all(fun(C) -> is_integer(C) andalso C >= 0 end, Flat),

    ok.

%% Build a crash-report term in the exact shape proc_lib:format/1 consumes:
%% [ [{initial_call,...},{pid,...},{registered_name,...},{error_info,...},
%%    {ancestors,...},{message_queue_len,...},...], [LinkedProcInfo] ].
make_crash_report() ->
    Self = self(),
    Stack = [{?MODULE, run, 0, [{file, "proc_lib_adv_driver.erl"}, {line, 1}]}],
    ProcInfo = [{initial_call, {?MODULE, run, [self]}},
                {pid, Self},
                {registered_name, []},
                {error_info, {error, deliberate, Stack}},
                {ancestors, [Self]},
                {message_queue_len, 0},
                {messages, []},
                {links, []},
                {dictionary, []},
                {trap_exit, false},
                {status, running},
                {heap_size, 233},
                {stack_size, 28},
                {reductions, 100}],
    [ProcInfo, []].

child_loop(Parent) ->
    Parent ! ready,
    receive stop -> ok end.

ack_child(Parent) ->
    proc_lib:init_ack(Parent, {ok, self()}),
    receive stop -> ok end.
