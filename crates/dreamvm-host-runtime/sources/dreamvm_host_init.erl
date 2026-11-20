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
-export([start/2]).

%% Flags: [{Flag :: atom(), [Value :: string()]}] in command-line order.
%% Plain: [string()] after -extra.
%% Returns once `init` is registered, so the host starts user code after it.
start(Flags, Plain) ->
    Starter = self(),
    Init = spawn(fun() -> init(Starter, Flags, Plain) end),
    receive
        {Init, registered} -> {ok, Init}
    end.

init(Starter, Flags, Plain) ->
    true = register(init, self()),
    process_flag(trap_exit, true),
    Starter ! {self(), registered},
    loop(#{flags => Flags, plain => Plain}).

loop(State) ->
    receive
        {stop, Reason} ->
            %% The host stops the VM, this process included.
            ok = '__dreamvm_host':halt_vm(halt_status(Reason)),
            receive after infinity -> ok end;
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
handle(_From, _Request, State) ->
    State.

halt_status({stop, Status}) -> Status;
halt_status(_) -> 0.
