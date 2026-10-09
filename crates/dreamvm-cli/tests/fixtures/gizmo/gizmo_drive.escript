#!/usr/bin/env escript
%%! -escript main gizmo_drive
%%% Differential driver for the gizmo OTP application.
%%%
%%% Boots the app via application:ensure_all_started, drives the gen_server,
%%% gen_statem, and gen_event manager, crashes supervised children to exercise
%%% one_for_one and rest_for_one restarts, reads the app env back, and stops
%%% the app cleanly. Every load-bearing observation is printed as a `RES:`
%%% line so the Rust harness can diff DREAM against OTP on exactly those lines
%%% and ignore incidental noise (timestamps, SASL reports).
%%%
%%% The ebin dir is added to the code path from argv[1] so both VMs load the
%%% same committed .beam/.app fixtures.
-mode(compile).

main([EbinDir]) ->
    true = code:add_pathz(EbinDir),

    %% --- boot ---------------------------------------------------------
    {ok, Started} = application:ensure_all_started(gizmo),
    emit("app_started", lists:member(gizmo, Started)),

    %% --- app env (read from gizmo.app.src {env, ...}) -----------------
    emit("env_greeting", application:get_env(gizmo, greeting)),
    emit("env_max_widgets", application:get_env(gizmo, max_widgets)),
    emit("env_flags", application:get_env(gizmo, feature_flags)),
    emit("env_default", application:get_env(gizmo, missing_key, fallback)),

    %% persistent_term config snapshot the app callback seeded.
    Config = gizmo:config(),
    emit("config_greeting", maps:get(greeting, Config)),
    emit("config_max", maps:get(max_widgets, Config)),

    %% --- gen_server: make widgets (ETS + counters + gen_event) --------
    emit("widget_a", gizmo_server:make_widget(widget_a)),
    emit("widget_b", gizmo_server:make_widget(widget_b)),
    emit("widget_c", gizmo_server:make_widget(widget_c)),
    emit("widget_count", gizmo_server:widget_count()),
    emit("metric_widgets", gizmo:metric_widgets()),
    emit("ets_widget_b", ets:lookup(gizmo_registry, widget_b)),

    %% --- gen_event: handler tally -------------------------------------
    emit("event_tally", gizmo_events:tally()),

    %% --- gen_statem: idle -> active -> idle ---------------------------
    emit("statem_initial", gizmo_state:status()),
    emit("statem_activate", gizmo_state:activate()),
    emit("statem_active", gizmo_state:status()),
    emit("statem_quiesce", gizmo_state:quiesce()),
    emit("statem_final", gizmo_state:status()),

    %% --- one_for_one restart: crash the gen_server --------------------
    OldServer = whereis(gizmo_server),
    gizmo_server:crash(),
    NewServer = await_restart(gizmo_server, OldServer),
    emit("server_restarted", is_pid(NewServer) andalso NewServer =/= OldServer),
    %% Siblings under one_for_one are untouched: the statem keeps its data.
    emit("statem_survived", gizmo_state:status()),
    %% A fresh server starts its own widget count from zero.
    emit("server_count_after_restart", gizmo_server:widget_count()),

    %% --- rest_for_one restart: crash alpha, both alpha+beta restart ---
    {GenAlpha0, GenBeta0} = gizmo:worker_generations(),
    emit("worker_gens_initial", {GenAlpha0, GenBeta0}),
    OldAlpha = whereis(gizmo_worker_alpha),
    OldBeta = whereis(gizmo_worker_beta),
    gizmo_worker:crash(alpha),
    NewAlpha = await_restart(gizmo_worker_alpha, OldAlpha),
    true = is_pid(NewAlpha) andalso NewAlpha =/= OldAlpha,
    NewBeta = await_restart(gizmo_worker_beta, OldBeta),
    true = is_pid(NewBeta) andalso NewBeta =/= OldBeta,
    %% The supervisor starts alpha before beta; beta's reply proves both
    %% replacement callbacks have finished their generation updates.
    {pong, beta} = gen_server:call(NewBeta, ping),
    {GenAlpha1, GenBeta1} = gizmo:worker_generations(),
    %% rest_for_one: alpha restarted AND beta (started after alpha) restarted.
    emit("rest_for_one_alpha_bumped", GenAlpha1 > GenAlpha0),
    emit("rest_for_one_beta_bumped", GenBeta1 > GenBeta0),
    emit("rest_for_one_beta_new_pid", is_pid(NewBeta) andalso NewBeta =/= OldBeta),

    %% Crashing beta (the last child) restarts ONLY beta, not alpha.
    {GenAlpha2, GenBeta2} = gizmo:worker_generations(),
    AlphaPidBefore = whereis(gizmo_worker_alpha),
    BetaPidBefore = whereis(gizmo_worker_beta),
    gizmo_worker:crash(beta),
    BetaPidAfter = await_restart(gizmo_worker_beta, BetaPidBefore),
    true = is_pid(BetaPidAfter) andalso BetaPidAfter =/= BetaPidBefore,
    %% gen registers the replacement before its callback init runs. A reply
    %% from that exact PID proves init's generation update has completed.
    {pong, beta} = gen_server:call(BetaPidAfter, ping),
    {GenAlpha3, GenBeta3} = gizmo:worker_generations(),
    emit("crash_beta_alpha_steady", GenAlpha3 =:= GenAlpha2),
    emit("crash_beta_beta_bumped", GenBeta3 > GenBeta2),
    emit("alpha_pid_steady",
         is_pid(AlphaPidBefore) andalso whereis(gizmo_worker_alpha) =:= AlphaPidBefore),

    %% --- clean shutdown -----------------------------------------------
    emit("app_stop", application:stop(gizmo)),
    emit("app_unloaded", application:get_env(gizmo, greeting)),
    %% persistent_term erased by gizmo_app:stop/1: the key is gone, so a
    %% lookup raises badarg. Reduce to a stable atom so the RES line stays on
    %% one line (the raw {'EXIT', {badarg, Stack}} term wraps under ~p).
    ConfigErased =
        try persistent_term:get({gizmo, config}) of
            _ -> still_present
        catch
            error:badarg -> erased
        end,
    emit("config_erased", ConfigErased),

    halt(0);
main(_) ->
    io:format("usage: gizmo_drive <ebin-dir>~n"),
    halt(2).

%% Wait until a registered name resolves to a live pid different from Old.
%% Bounded so a stuck restart fails the run rather than hanging the harness.
await_restart(Name, Old) ->
    await_restart(Name, Old, 200).

await_restart(_Name, _Old, 0) ->
    {error, restart_timeout};
await_restart(Name, Old, N) ->
    case whereis(Name) of
        Pid when is_pid(Pid), Pid =/= Old ->
            Pid;
        _ ->
            timer:sleep(10),
            await_restart(Name, Old, N - 1)
    end.

%% Print one diffable result line. Terms render with ~p so atoms, tuples, and
%% lists are byte-stable across VMs.
emit(Key, Value) ->
    io:format("RES:~s=~p~n", [Key, Value]).
