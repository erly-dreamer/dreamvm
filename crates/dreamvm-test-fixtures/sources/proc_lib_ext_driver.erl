%% proc_lib EXTENDED differential driver (vs OTP 29.0.1).
%%
%% Covers surfaces the proc_lib_adv_driver does not exercise:
%%   1. proc_lib:start/3 with init failure  -> {error, my_reason}
%%   2. proc_lib:start/4 with timeout       -> {error, timeout}
%%   3. proc_lib:set_label/1 + get_label/1 (self()) -- OTP 27+
%%   4. proc_lib:get_label/1 cross-process
%%   5. proc_lib:hibernate/3: spawn, hibernate, wake on message
%%   6. proc_lib:stop/1 on a gen_server    -> ok
%%
%% run/0 returns `ok` on full success; any divergence is a badmatch crash.
-module(proc_lib_ext_driver).
-export([run/0, fail_child/1, timeout_child/1, hibernate_child/1, wake_up/1]).

run() ->
    Self = self(),

    %% (1) proc_lib:start/3 with init failure -> {error, my_reason}.
    %% fail_child immediately acks with {error, my_reason}.
    {error, my_reason} = proc_lib:start(?MODULE, fail_child, [Self]),

    %% (2) proc_lib:start/4 with timeout -> {error, timeout}.
    %% timeout_child never calls init_ack.
    {error, timeout} = proc_lib:start(?MODULE, timeout_child, [Self], 100),

    %% (3) proc_lib:set_label/1 + get_label/1 round-trip on self().
    ok = proc_lib:set_label(my_worker),
    my_worker = proc_lib:get_label(self()),

    %% (4) proc_lib:get_label/1 cross-process: a spawned proc sets its own
    %% label; get_label from the parent must return the same value.
    P4 = proc_lib:spawn(fun() ->
        proc_lib:set_label(child_label),
        Self ! ready,
        receive stop -> ok end
    end),
    receive ready -> ok after 2000 -> error(no_ready_label) end,
    child_label = proc_lib:get_label(P4),
    P4 ! stop,

    %% (5) proc_lib:hibernate/3: spawn a proc_lib process, let it hibernate,
    %% wake it with a message, and confirm it replies.
    P5 = proc_lib:spawn(?MODULE, hibernate_child, [Self]),
    receive hibernated -> ok after 2000 -> error(no_hibernate) end,
    P5 ! {wake, Self},
    receive {awoke, P5} -> ok after 2000 -> error(no_wake) end,

    %% (6) proc_lib:stop/1 on a gen_server -> ok.
    {ok, GS} = gen_server:start(proc_lib_ext_gs, [], []),
    ok = proc_lib:stop(GS),

    ok.

fail_child(Parent) ->
    proc_lib:init_ack(Parent, {error, my_reason}),
    receive stop -> ok end.

timeout_child(_Parent) ->
    %% Never acks -- the caller times out.
    receive _Any -> ok end.

hibernate_child(Parent) ->
    Parent ! hibernated,
    proc_lib:hibernate(?MODULE, wake_up, [Parent]).

wake_up(Parent) ->
    receive {wake, Parent} ->
        Parent ! {awoke, self()}
    after 2000 -> error(no_wake_in_wake_up)
    end.
