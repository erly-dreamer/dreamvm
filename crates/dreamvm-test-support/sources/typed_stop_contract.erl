%% BEAM-side contract for how a Rust typed service stops.
%%
%% The host-runtime test starts the service under Name; this bytecode
%% observes it only through stock OTP `gen_server` calls and monitors.
-module(typed_stop_contract).
-behaviour(gen_server).
-export([unknown_call/1, stop_reason/2, stop_order/1, call_crash/2, start_reference/1]).
-export([parent_shutdown/1, parent_start_timeout/0, start_linked_reference/1,
         native_parent_shutdown/1]).
-export([suspended_parent_shutdown/1, native_suspended_parent_shutdown/1]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).

%% An unhandled request stops the server with {bad_call, Request}, the reason
%% both the caller's exit and the monitor see.
unknown_call(Name) ->
    Ref = erlang:monitor(process, Name),
    {'EXIT', {CallReason, {gen_server, call, _}}} =
        (catch gen_server:call(Name, not_a_request)),
    {CallReason, down(Ref)}.

%% A stop-with-reply keeps its full reason term.
stop_reason(Name, Request) ->
    Ref = erlang:monitor(process, Name),
    Reply = gen_server:call(Name, Request),
    {Reply, down(Ref)}.

down(Ref) ->
    receive
        {'DOWN', Ref, process, _, Reason} -> Reason
    after 1000 -> no_down
    end.

%% A stop-with-reply runs terminate before it replies: gen_server.erl handles
%% {stop, Reason, Reply, State} with `try terminate(...) after reply(From,
%% Reply) end`. The server's terminate messages the caller, so the caller's
%% mailbox after the server's DOWN shows which went first.
stop_order(Name) ->
    Pid = whereis(Name),
    Ref = erlang:monitor(process, Pid),
    Tag = make_ref(),
    Pid ! {'$gen_call', {self(), Tag}, {finish, self()}},
    Down = receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 2000 -> no_down
    end,
    {Down, arrivals(Tag, [])}.

arrivals(Tag, Acc) ->
    receive
        {Tag, Reply} -> arrivals(Tag, [{reply, Reply} | Acc]);
        Other -> arrivals(Tag, [Other | Acc])
    after 0 -> lists:reverse(Acc)
    end.

%% A server that crashes inside handle_call fails the caller with
%% {Reason, {gen_server, call, _}} and its monitors see Reason.
call_crash(Name, Request) ->
    Ref = erlang:monitor(process, Name),
    {'EXIT', {CallReason, {gen_server, call, _}}} =
        (catch gen_server:call(Name, Request)),
    {CallReason, down(Ref)}.

%% A server whose parent exits with `shutdown`. gen_server.erl runs terminate
%% on its parent's `EXIT` only once it traps exits (`decode_msg/6`); without
%% trap_exit the exit signal ends it at once. `Start(Observer)` starts the
%% server linked to its caller; its terminate tells `Observer`, so the
%% observer's mailbox after the server's DOWN shows whether terminate ran.
parent_shutdown(Start) ->
    parent_shutdown(Start, running, 5000).

%% `parent_shutdown/1` for a server `sys:suspend/1` suspended first. Its
%% suspended loop still takes the parent's `EXIT` and terminates (sys.erl
%% `suspend_loop/6`), while other messages wait for `sys:resume/1`.
suspended_parent_shutdown(Start) ->
    parent_shutdown(Start, suspended, 5000).

%% `StartBudget` is the readiness deadline; it stays inside the host's budget
%% for the whole contract so this diagnostic is the one that surfaces.
parent_shutdown(Start, Mode, StartBudget) ->
    Self = self(),
    {Parent, ParentRef} = spawn_monitor(fun() ->
                           {ok, Pid} = Start(Self),
                           Self ! {server, self(), Pid},
                           receive stop -> exit(shutdown) end
                   end),
    Pid = receive
        {server, Parent, P} -> P;
        {'DOWN', ParentRef, process, Parent, StartFailure} ->
            error({parent_start_failed, StartFailure})
    after StartBudget ->
        exit(Parent, kill),
        receive {'DOWN', ParentRef, process, Parent, _} -> ok
        after 1000 -> ok
        end,
        error(parent_start_timeout)
    end,
    erlang:demonitor(ParentRef, [flush]),
    Ref = erlang:monitor(process, Pid),
    case Mode of
        suspended -> ok = sys:suspend(Pid);
        running -> ok
    end,
    Parent ! stop,
    Down = receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 2000 -> no_down
    end,
    {Down, arrivals(none, [])}.

%% Control: a parent whose `Start` never answers fails the contract at its
%% readiness deadline and is retired, not left running.
parent_start_timeout() ->
    Stuck = fun(_Observer) ->
        register(typed_stop_stuck_parent, self()),
        receive never -> ok end
    end,
    Outcome = try parent_shutdown(Stuck, running, 100)
              catch error:Reason -> Reason
              end,
    io:format("~0p", [{Outcome, whereis(typed_stop_stuck_parent)}]).

%% Starts the stock server linked to its caller, trapping exits when
%% `TrapExit` is true.
start_linked_reference(TrapExit) ->
    fun(Observer) -> gen_server:start_link(?MODULE, {linked, TrapExit, Observer}, []) end.

%% `parent_shutdown/1` for the Rust service the test registered as `Type`,
%% which `dreamvm_native:spawn_link/2` links to its caller.
native_parent_shutdown(Type) ->
    parent_shutdown(fun(Observer) -> dreamvm_native:spawn_link(Type, Observer) end).

%% `suspended_parent_shutdown/1` for the Rust service registered as `Type`.
native_suspended_parent_shutdown(Type) ->
    suspended_parent_shutdown(fun(Observer) -> dreamvm_native:spawn_link(Type, Observer) end).

%% The stock OTP server the Rust service is compared against.
start_reference(Name) ->
    {ok, _} = gen_server:start({local, Name}, ?MODULE, [], []),
    ok.

init([]) -> {ok, no_observer};
init({linked, TrapExit, Observer}) ->
    process_flag(trap_exit, TrapExit),
    {ok, Observer}.

handle_call({finish, Observer}, _From, _State) -> {stop, normal, stopped, Observer};
handle_call(explode, _From, _State) -> exit({rust_panic, <<"call callback panicked">>}).

handle_cast(_Msg, State) -> {noreply, State}.

terminate(_Reason, Observer) when is_pid(Observer) -> Observer ! terminated;
terminate(_Reason, _State) -> ok.
