%% `init` for an embedded VM that does not boot OTP's own init.
%%
%% Answers the request protocol of OTP 29's init.erl (`init ! {From, Req}`,
%% replies `{init, Reply}`) from the arguments the host configured, so OTP
%% library code that reads arguments or waits for startup works. There is no
%% boot script, so the system counts as started and answers the started-state
%% requests as init.erl's `do_handle_msg/2` does. The runtime answers
%% `fetch_loaded` itself. `init:stop/0,1`, `reboot/0`, and
%% `restart/0,1` stop the VM with the halt status, as init halts after
%% shutdown; there is no in-place restart without a boot script.
%%
%% This surrogate stands in for OTP's `init:boot/1`, which the `erl` launcher
%% runs. Converging the embedded host on the same boot (a generated boot
%% script, `erl_init:start/2`, and these extensions as boot-time applies) would
%% retire it; until then it answers init's protocol for a scriptless boot.
-module(dreamvm_host_init).
-export([start/2, boot/1, shutdown/1]).

%% Flags: [{Flag :: atom(), [Value :: string()]}] in command-line order.
%% Plain: [string()] after -extra.
%% Returns once `init` is registered, so the host starts user code after it.
%% Raises badarg, leaving no process behind, when `init` is already registered.
start(Flags, Plain) ->
    Init = spawn(fun() -> init(Flags, Plain) end),
    try register(init, Init) of
        true -> {ok, Init}
    catch
        error:badarg:Stack ->
            exit(Init, kill),
            erlang:raise(error, badarg, Stack)
    end.

%% Runs a dreamvm_boot_driver script in a boot process that init spawns, as
%% OTP's do_boot does, while init keeps answering requests. Returns
%% ok | {error, Reason}, and {error, already_booting} while another boot runs.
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

init(Flags, Plain) ->
    process_flag(trap_exit, true),
    loop(#{flags => Flags, plain => Plain, kernel => [], configfd => #{},
           script_name => {[], []}, status => {started, started},
           subscribed => []}).

loop(State) ->
    receive
        {stop, Reason} ->
            _ = shutdown_kernel(State, infinity),
            %% The host stops the VM, this process included.
            ok = '__dreamvm_host':halt_vm(halt_status(Reason)),
            receive after infinity -> ok end;
        {boot_done, BootPid, Result} ->
            loop(boot_done(BootPid, Result, State));
        {'DOWN', MRef, process, BootPid, Reason} ->
            loop(boot_down(MRef, BootPid, Reason, State));
        {'EXIT', _, _} ->
            loop(State);
        {From, Request} when is_pid(From) ->
            loop(handle(From, Request, State));
        Io when element(1, Io) =:= io_request ->
            forward_io(Io),
            loop(State);
        _ ->
            loop(State)
    end.

%% Processes whose group leader is init print through `user`.
forward_io(Io) ->
    case whereis(user) of
        undefined -> ok;
        User -> User ! Io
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
handle(From, get_status, #{status := Status} = State) ->
    From ! {init, Status},
    State;
handle(From, {notify_when_started, Pid}, #{boot := _, subscribed := Subscribed} = State) ->
    From ! {init, ok},
    State#{subscribed := [Pid | Subscribed]};
handle(From, {notify_when_started, _Pid}, State) ->
    From ! {init, started},
    State;
handle(From, script_id, State) ->
    From ! {init, {"Erlang/OTP", erlang:system_info(otp_release)}},
    State;
handle(From, {ensure_loaded, _Module}, State) ->
    From ! {init, not_allowed},
    State;
handle(From, {get_configfd, Id}, #{configfd := Fds} = State) ->
    From ! {init, maps:get(Id, Fds, none)},
    State;
handle(From, {set_configfd, Id, Config}, #{configfd := Fds} = State) ->
    From ! {init, ok},
    State#{configfd := Fds#{Id => Config}};
handle(From, get_script_name, #{script_name := Name} = State) ->
    From ! {init, Name},
    State;
handle(From, {set_script_name, Name}, State) ->
    From ! {init, ok},
    State#{script_name := Name};
handle(From, {make_permanent, Boot, Config}, #{flags := Flags} = State) ->
    case set_flags([{boot, Boot}, {config, Config}], Flags) of
        {ok, NewFlags} ->
            From ! {init, ok},
            State#{flags := NewFlags};
        Error ->
            From ! {init, Error},
            State
    end;
handle(From, {boot, _Script}, #{boot := _} = State) ->
    From ! {init, {error, already_booting}},
    State;
handle(From, {boot, Script}, State) ->
    Init = self(),
    %% The monitor answers the caller when the boot process dies before it
    %% reports, as from an apply that kills it.
    {BootPid, MRef} = spawn_monitor(fun() ->
                            Result = try dreamvm_boot_driver:run(Script) of
                                         _ -> ok
                                     catch
                                         exit:{boot_failed, Reason} -> {error, Reason};
                                         Class:Reason:Stack -> {error, {Class, Reason, Stack}}
                                     end,
                            Init ! {boot_done, self(), Result}
                    end),
    State#{boot => {From, BootPid, MRef, Script}};
handle(From, {shutdown, Timeout}, State0) ->
    {Result, State} = shutdown_kernel(State0, Timeout),
    %% As init's kill_all_pids/2 before halt: the VM is ending, so every
    %% other process goes, including the preloaded-process stand-ins.
    [exit(Pid, kill) || Pid <- erlang:processes(), Pid =/= self(), Pid =/= From],
    From ! {init, Result},
    State#{kernel := []};
handle(_From, _Request, State) ->
    State.

boot_done(BootPid, Result,
          #{boot := {From, BootPid, MRef, Script},
            kernel := Kernel,
            subscribed := Subscribed} = State) ->
    erlang:demonitor(MRef, [flush]),
    %% The boot process started these and is their parent; kept newest
    %% first, the order init shuts them down in.
    Started = [{Name, Pid, BootPid} || {kernel_process, Name, _} <- Script,
                                       Pid <- [whereis(Name)], is_pid(Pid)],
    From ! {init, Result},
    [Pid ! {init, started} || Pid <- lists:reverse(Subscribed)],
    maps:remove(boot, State#{kernel := lists:reverse(Started) ++ Kernel, subscribed := []});
boot_done(_BootPid, _Result, State) ->
    State.

boot_down(MRef, BootPid, Reason,
          #{boot := {From, BootPid, MRef, _Script},
            subscribed := Subscribed} = State) ->
    From ! {init, {error, {boot_process_exit, Reason}}},
    [Pid ! {init, started} || Pid <- lists:reverse(Subscribed)],
    maps:remove(boot, State#{subscribed := []});
boot_down(_MRef, _BootPid, _Reason, State) ->
    State.

%% init.erl's shutdown/4 and shutdown_kernel_pid/4: each kernel process but
%% the logger gets {'EXIT', init, shutdown} and is awaited; the logger is
%% then killed. As init's single shutdown timer, Timeout bounds the whole
%% walk, and the processes not yet reached when it expires get no request.
%% From here on init reports the status {stopping, started}, as init.erl's
%% stop/2 does. Returns {ok | timeout, State}.
shutdown_kernel(#{kernel := Kernel} = State0, Timeout) ->
    Deadline = case Timeout of
                   infinity -> infinity;
                   _ -> erlang:monotonic_time(millisecond) + Timeout
               end,
    {Result, State} =
        lists:foldl(
          fun({logger, _, _}, Acc) -> Acc;
             ({_Name, Pid, BootPid}, {ok, S}) -> shutdown_kernel_pid(Pid, BootPid, Deadline, S);
             (_, Acc) -> Acc
          end, {ok, State0#{status := {stopping, started}}}, Kernel),
    [exit(Pid, kill) || {logger, Pid, _} <- Kernel],
    {Result, State}.

%% A kernel process treats {'EXIT', Parent, shutdown} from its boot process
%% as the order to terminate.
shutdown_kernel_pid(Pid, BootPid, Deadline, State) ->
    Ref = erlang:monitor(process, Pid),
    Pid ! {'EXIT', BootPid, shutdown},
    shutdown_wait(Pid, Ref, Deadline, State).

%% init.erl's shutdown_loop/4: a process on its way out may still ask init
%% something, so requests are answered while it is awaited. Another stop
%% request changes nothing. Boot and shutdown requests from the host wait
%% for the loop. Once the deadline passes, the process is killed even while
%% requests keep arriving.
shutdown_wait(Pid, Ref, Deadline, State) ->
    case remaining(Deadline) of
        0 ->
            receive
                {'DOWN', Ref, process, Pid, _} -> {ok, State}
            after 0 ->
                erlang:demonitor(Ref, [flush]),
                exit(Pid, kill),
                {timeout, State}
            end;
        Remaining ->
            receive
                {'DOWN', Ref, process, Pid, _} ->
                    {ok, State};
                {stop, _} ->
                    shutdown_wait(Pid, Ref, Deadline, State);
                {From, Request} when is_pid(From),
                                      (not is_tuple(Request) orelse
                                       (element(1, Request) =/= boot andalso
                                        element(1, Request) =/= shutdown)) ->
                    shutdown_wait(Pid, Ref, Deadline, handle(From, Request, State));
                Io when element(1, Io) =:= io_request ->
                    forward_io(Io),
                    shutdown_wait(Pid, Ref, Deadline, State)
            after Remaining ->
                shutdown_wait(Pid, Ref, Deadline, State)
            end
    end.

remaining(infinity) -> infinity;
remaining(Deadline) -> max(0, Deadline - erlang:monotonic_time(millisecond)).

%% init.erl's make_permanent/4: `false` keeps a flag, a file name replaces it.
set_flags([], Flags) ->
    {ok, Flags};
set_flags([{_Flag, false} | Rest], Flags) ->
    set_flags(Rest, Flags);
set_flags([{Flag, Value} | Rest], Flags) when is_list(Value) ->
    Encoding = file:native_name_encoding(),
    case catch unicode:characters_to_list(Value, Encoding) of
        Chars when is_list(Chars) ->
            set_flags(Rest, lists:keystore(Flag, 1, Flags, {Flag, [Chars]}));
        _ ->
            {error, badarg}
    end;
set_flags(_, _Flags) ->
    {error, badarg}.

halt_status({stop, Status}) -> Status;
halt_status(_) -> 0.
