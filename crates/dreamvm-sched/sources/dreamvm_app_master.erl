%% B1b: DREAM's application_master boot protocol, in BEAM.
%%
%% This is the DREAM-authored mirror of OTP's `application_master` start
%% handshake. The B1 application_controller ran the application callback
%% `Mod:start(Type, Args)` via synchronous interpreter re-entry (apply_fun),
%% which cannot park-and-resume the calling process. A real OTP application's
%% `start/2` does `proc_lib:start_link(MySup, ...)`: it SPAWNS its top
%% supervisor as a process and BLOCKS on a receive awaiting the child's init
%% ack. A blocking receive reached from inside apply_fun's native re-entry
%% cannot park, so it surfaced as an interpreter fault.
%%
%% DREAM's application_controller (a Rust state machine) intercepts
%% `application_controller:start_application/2`. For an application with a
%% callback module it now redirects the calling process into `boot/4` here
%% rather than running the callback via apply_fun. `boot/4` runs entirely as
%% BEAM code on a real scheduler process, so every `receive` in the chain
%% (`boot/4`'s init_loop, the master, `Mod:start/2`'s proc_lib:start_link,
%% the supervisor's gen_server init) parks and resumes like any other process.
%%
%% Protocol (mirrors application_master.erl init/3 + init_loop/4):
%%   1. boot/4 (runs on the caller) spawn_links a master process that calls
%%      master_init/5 here, then blocks in init_loop/2 awaiting the master's
%%      ack -- OTP application_master:start_it/2 + init_loop/4
%%      (application_master.erl:158, 168).
%%   2. master_init/5 (the master) traps exits, then runs the callback
%%      `Mod:start(Type, Args)` directly. Because `Mod:start/2` itself does
%%      `proc_lib:start_link(Sup, ...)`, the master ends up linked to the top
%%      supervisor. On {ok, SupPid} the master records the start through the
%%      controller (the Rust controller intercepts register_started/4), acks
%%      the caller (unblocking boot/4 -> application:start returns ok), and
%%      enters main_loop linked to the supervisor.
%%   3. main_loop traps the supervisor's EXIT and exits with the same reason;
%%      the master is linked to the controller, whose link-exit policy
%%      (permanent -> node down) is applied scheduler-side in DREAM.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/kernel/src/application_master.erl
%%     init/3 (line 121), start_it/2 (line 158), init_loop/4 (line 168),
%%     start_supervisor/3 (line 352), main_loop/2 (line 185), and the
%%     {'EXIT', Child, Reason} -> terminate clause (192).
%%   ~/github/erlang/otp/lib/kernel/src/application_controller.erl
%%     handle_info({'EXIT', Pid, Reason}, S) (line 1230) -- the start-type
%%     exit policy DREAM applies in dreamvm-sched.
-module(dreamvm_app_master).

-export([boot/4]).
%% Spawned entry point (must be exported so spawn_link can resolve it).
-export([master_init/5]).

%% boot/4 runs on the calling (application_controller start) process. It is the
%% redirect target of the start_application/2 interception. Returns `ok` on a
%% successful start, or {error, Reason} -- the exact shape OTP's
%% application:start expects back.
boot(App, Mod, Type, Args) ->
    Caller = self(),
    %% Trap exits BEFORE spawn_link so the master's link death arrives as a
    %% {'EXIT', Master, Reason} MESSAGE rather than killing us -- this is what
    %% makes init_loop's {'EXIT', Master, _} clause reachable and lets a failed
    %% boot return {error, Reason} instead of crashing the caller. Mirrors
    %% application_master:init/3 trapping exits before init_loop
    %% (application_master.erl:124). We restore the caller's prior trap_exit
    %% flag before returning so boot/4 leaves the caller's process flags
    %% unchanged (in OTP the trapping process IS the master; here boot/4 runs
    %% on the caller, so we must not leak the flag).
    PrevTrap = process_flag(trap_exit, true),
    Master = spawn_link(?MODULE, master_init, [Caller, App, Mod, Type, Args]),
    Result = init_loop(Master),
    process_flag(trap_exit, PrevTrap),
    Result.

%% The caller's wait for the master's ack. Mirrors application_master:init_loop
%% (application_master.erl:168): the {ack, Master, Res} clause returns the
%% result, and an {'EXIT', Master, Reason} (the master dying before it acks --
%% e.g. the callback returned a bad shape, or register_started raised after the
%% catch) is a start error rather than a propagated crash.
init_loop(Master) ->
    receive
        {ack, Master, Result} ->
            unlink(Master),
            Result;
        {'EXIT', Master, Reason} ->
            {error, Reason}
    end.

%% The master process. Mirrors application_master:init/3 (line 121): trap
%% exits, run the callback (which links us to the supervisor via
%% proc_lib:start_link). On a {ok, Pid} return we ack the caller and stay
%% alive in main_loop linked to the supervisor; on any failure we EXIT with the
%% reason (no ack) so the caller's init_loop {'EXIT', Master, Reason} clause
%% returns {error, Reason} -- mirroring application_master:init_loop/4 treating
%% the start process's EXIT as the start error (application_master.erl:175).
%%
%% Only {ok, Pid} where Pid is a real pid is a success: OTP's application_master
%% records SupPid as a process to link/monitor, so a non-pid 2nd element is a
%% bad return (application_controller would surface {error,{bad_return,...}}),
%% not a started app.
master_init(Caller, App, Mod, Type, Args) ->
    process_flag(trap_exit, true),
    Result = (catch apply(Mod, start, [Type, Args])),
    %% The controller is the master's "parent" in OTP's main_loop sense: an
    %% exit signal FROM the controller (delivered by application:stop/1 or the
    %% node-teardown sweep as exit(Master, shutdown)) means "shut the tree down"
    %% and is handled by terminate/2, not ignored like a transient child exit.
    %% Resolve it once here (whereis is stable for the master's lifetime).
    Controller = whereis(application_controller),
    case Result of
        {ok, SupPid} when is_pid(SupPid) ->
            application_controller:register_started(App, Type, self(), SupPid),
            Caller ! {ack, self(), ok},
            main_loop(Controller, SupPid);
        {ok, SupPid, _AppState} when is_pid(SupPid) ->
            application_controller:register_started(App, Type, self(), SupPid),
            Caller ! {ack, self(), ok},
            main_loop(Controller, SupPid);
        {error, Reason} ->
            %% Callback explicitly returned an error: exit with that reason; the
            %% caller's init_loop returns {error, Reason}.
            exit(Reason);
        Other ->
            %% Any other shape (incl. {ok, NotAPid}, a raised exception caught
            %% as {'EXIT', _}, or a bare term) is a bad return.
            exit({bad_return, Other})
    end.

%% The master main loop, linked to the supervisor. Mirrors
%% application_master:main_loop/2 (line 185):
%%   - {'EXIT', SupPid, Reason}: the top supervisor died on its own (a crash or
%%     reached_max_restart_intensity); exit with the same reason so the
%%     scheduler-side start-type policy observes it (a permanent app takes the
%%     node down). OTP's {'EXIT', Child, Reason} clause (line 192).
%%   - {'EXIT', Controller, Reason}: the controller asked us to stop
%%     (application:stop/1 -> exit(Master, shutdown), or the node-teardown
%%     sweep). Tear the supervision tree down (exit(SupPid, shutdown)) and exit
%%     with the requested reason. OTP's {'EXIT', Parent, Reason} ->
%%     terminate(Reason, State) clause (line 190); terminate/2 shuts the child
%%     before exiting (application_master.erl:238).
%%   - any other {'EXIT', _, _}: a non-top-supervisor link death (an
%%     application-group member); log-and-continue, as OTP does (line 196).
main_loop(Controller, SupPid) ->
    receive
        {'EXIT', SupPid, Reason} ->
            exit(Reason);
        {'EXIT', Controller, Reason} ->
            %% Controller-initiated teardown: shut the supervision tree down,
            %% then exit. The supervisor's `shutdown` exit cascades to its
            %% children (the gen_servers, ETS-owning procs, sockets), so the
            %% whole tree dies rather than leaking past the application stop.
            exit(SupPid, shutdown),
            exit(Reason);
        {'EXIT', _Other, _Reason} ->
            main_loop(Controller, SupPid);
        _ ->
            main_loop(Controller, SupPid)
    end.
