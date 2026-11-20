%% `init` for an embedded VM that does not boot OTP's own init.
%%
%% Answers the request protocol of OTP 29's init.erl (`init ! {From, Req}`,
%% replies `{init, Reply}`) from the arguments the host configured, so OTP
%% library code that reads arguments or waits for startup works. There is no
%% boot script, so the system counts as started. The runtime answers
%% `script_id`, `script_name`, `fetch_loaded`, `ensure_loaded`, the config-fd
%% calls, and `make_permanent` itself, so those requests never reach here. `init:stop/0,1`, `reboot/0`, and
%% `restart/0,1` stop the VM with the halt status, as init halts after
%% shutdown; there is no in-place restart without a boot script.
-module(dreamvm_host_init).
-export([start/2, boot/1, shutdown/1]).

%% Flags: [{Flag :: atom(), [Value :: string()]}] in command-line order.
%% Plain: [string()] after -extra.
%% Returns once `init` is registered, so the host starts user code after it.
start(Flags, Plain) ->
    Starter = self(),
    Init = spawn(fun() -> init(Starter, Flags, Plain) end),
    receive
        {Init, registered} -> {ok, Init}
    end.

%% Runs a dreamvm_boot_driver script in a boot process that init spawns, as
%% OTP's do_boot does, while init keeps answering requests. Returns
%% ok | {error, Reason}.
boot(Script) ->
    request({boot, Script}).

%% Shuts the booted kernel processes down the way init does before halting.
shutdown(Timeout) ->
    request({shutdown, Timeout}).

request(Request) ->
    init ! {self(), Request},
    receive
        {init, Reply} -> Reply
    end.

init(Starter, Flags, Plain) ->
    true = register(init, self()),
    process_flag(trap_exit, true),
    Starter ! {self(), registered},
    loop(#{flags => Flags, plain => Plain, kernel => []}).

loop(State) ->
    receive
        {stop, Reason} ->
            shutdown_kernel(State, infinity),
            %% The host stops the VM, this process included.
            ok = '__dreamvm_host':halt_vm(halt_status(Reason)),
            receive after infinity -> ok end;
        {boot_done, BootPid, Result} ->
            loop(boot_done(BootPid, Result, State));
        {'EXIT', _, _} ->
            loop(State);
        {From, Request} when is_pid(From) ->
            loop(handle(From, Request, State));
        Io when element(1, Io) =:= io_request ->
            %% Processes whose group leader is init print through `user`.
            case whereis(user) of
                undefined -> ok;
                User -> User ! Io
            end,
            loop(State);
        _ ->
            loop(State)
    end.

handle(From, get_arguments, #{flags := Flags} = State) ->
    From ! {init, Flags},
    State;
handle(From, {get_argument, Flag}, #{flags := Flags} = State) ->
    From ! {init, case [Values || {F, Values} <- Flags, F =:= Flag] of
                      [] -> error;
                      All -> {ok, All}
                  end},
    State;
handle(From, get_plain_arguments, #{plain := Plain} = State) ->
    From ! {init, Plain},
    State;
handle(From, get_status, State) ->
    From ! {init, {started, started}},
    State;
handle(From, {notify_when_started, _Pid}, State) ->
    From ! {init, started},
    State;
handle(From, {boot, Script}, State) ->
    Init = self(),
    BootPid = spawn(fun() ->
                            Result = try dreamvm_boot_driver:run(Script) of
                                         _ -> ok
                                     catch
                                         exit:{boot_failed, Reason} -> {error, Reason}
                                     end,
                            Init ! {boot_done, self(), Result}
                    end),
    State#{boot => {From, BootPid, Script}};
handle(From, {shutdown, Timeout}, State) ->
    Result = shutdown_kernel(State, Timeout),
    %% As init's kill_all_pids/2 before halt: the VM is ending, so every
    %% other process goes, including the preloaded-process stand-ins.
    [exit(Pid, kill) || Pid <- erlang:processes(), Pid =/= self(), Pid =/= From],
    From ! {init, Result},
    State#{kernel := []};
handle(_From, _Request, State) ->
    State.

boot_done(BootPid, Result, #{boot := {From, BootPid, Script}, kernel := Kernel} = State) ->
    %% The boot process started these and is their parent; kept newest
    %% first, the order init shuts them down in.
    Started = [{Name, Pid, BootPid} || {kernel_process, Name, _} <- Script,
                                       Pid <- [whereis(Name)], is_pid(Pid)],
    From ! {init, Result},
    maps:remove(boot, State#{kernel := lists:reverse(Started) ++ Kernel});
boot_done(_BootPid, _Result, State) ->
    State.

%% init.erl's shutdown/4 and shutdown_kernel_pid/4: each kernel process but
%% the logger gets {'EXIT', init, shutdown} and is awaited; the logger is
%% then killed.
shutdown_kernel(#{kernel := Kernel}, Timeout) ->
    Result = lists:foldl(
               fun({logger, _, _}, Acc) -> Acc;
                  ({_Name, Pid, BootPid}, ok) -> shutdown_kernel_pid(Pid, BootPid, Timeout);
                  (_, Acc) -> Acc
               end, ok, Kernel),
    [exit(Pid, kill) || {logger, Pid, _} <- Kernel],
    Result.

%% A kernel process treats {'EXIT', Parent, shutdown} from its boot process
%% as the order to terminate.
shutdown_kernel_pid(Pid, BootPid, Timeout) ->
    Ref = erlang:monitor(process, Pid),
    Pid ! {'EXIT', BootPid, shutdown},
    receive
        {'DOWN', Ref, process, Pid, _} -> ok
    after Timeout ->
        erlang:demonitor(Ref, [flush]),
        exit(Pid, kill),
        timeout
    end.

halt_status({stop, Status}) -> Status;
halt_status(_) -> 0.
