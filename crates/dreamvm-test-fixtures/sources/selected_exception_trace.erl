%% Selected exception-trace ordering differential.
%%
%% Every caught continuation sends its marker as its first observable action.
%% The tracer also monitors each worker, so nested exception_from events must
%% precede both a caught handler and an uncaught process terminal.
-module(selected_exception_trace).
-export([
    run/0,
    tracer/3,
    caught_worker/1,
    class_worker/1,
    uncaught_worker/0,
    caught_outer/0,
    caught_inner/0,
    class_target/1,
    uncaught_outer/0,
    uncaught_inner/0
]).

caught_inner() ->
    erlang:error(caught_reason).

caught_outer() ->
    Value = caught_inner(),
    {unreachable, Value}.

class_target(error) ->
    erlang:error(class_error);
class_target(throw) ->
    erlang:throw(class_throw);
class_target(exit) ->
    erlang:exit(class_exit).

uncaught_inner() ->
    erlang:error(uncaught_reason).

uncaught_outer() ->
    Value = uncaught_inner(),
    {unreachable, Value}.

caught_worker(Tracer) ->
    receive
        go ->
            try caught_outer() of
                Value -> Tracer ! {unexpected_return, self(), Value}
            catch
                error:caught_reason -> Tracer ! {continued, self(), nested}
            end
    end.

class_worker(Tracer) ->
    receive
        go ->
            try class_target(error)
            catch error:class_error -> Tracer ! {continued, self(), error}
            end,
            try class_target(throw)
            catch throw:class_throw -> Tracer ! {continued, self(), throw}
            end,
            try class_target(exit)
            catch exit:class_exit -> Tracer ! {continued, self(), exit}
            end
    end.

uncaught_worker() ->
    receive
        go -> uncaught_outer()
    end.

tracer(Parent, Events, Watched) ->
    receive
        {watch, From, Pid} when Watched =:= none ->
            Ref = erlang:monitor(process, Pid),
            From ! {watching, Pid},
            tracer(Parent, Events, {Ref, Pid});
        {trace, _Pid, call, _Mfa} ->
            tracer(Parent, Events, Watched);
        {trace, Pid, exception_from, Mfa, ClassReason} ->
            tracer(
                Parent,
                [{exception_from, Pid, Mfa, ClassReason} | Events],
                Watched
            );
        {continued, Pid, Kind} ->
            tracer(Parent, [{continued, Pid, Kind} | Events], Watched);
        {unexpected_return, Pid, Value} ->
            tracer(Parent, [{unexpected_return, Pid, Value} | Events], Watched);
        {'DOWN', Ref, process, Pid, Reason} when Watched =:= {Ref, Pid} ->
            Parent ! {observed, Pid},
            tracer(Parent, [{down, Pid, Reason} | Events], none);
        {result, From, Caught, Classes, Uncaught} ->
            From ! classify(lists:reverse(Events), Caught, Classes, Uncaught)
    end.

classify([
    {exception_from, Caught, {?MODULE, caught_inner, 0}, {error, caught_reason}},
    {exception_from, Caught, {?MODULE, caught_outer, 0}, {error, caught_reason}},
    {continued, Caught, nested},
    {down, Caught, normal},
    {exception_from, Classes, {?MODULE, class_target, 1}, {error, class_error}},
    {continued, Classes, error},
    {exception_from, Classes, {?MODULE, class_target, 1}, {throw, class_throw}},
    {continued, Classes, throw},
    {exception_from, Classes, {?MODULE, class_target, 1}, {exit, class_exit}},
    {continued, Classes, exit},
    {down, Classes, normal},
    {exception_from, Uncaught, {?MODULE, uncaught_inner, 0}, {error, uncaught_reason}},
    {exception_from, Uncaught, {?MODULE, uncaught_outer, 0}, {error, uncaught_reason}},
    {down, Uncaught, _Reason}
], Caught, Classes, Uncaught) ->
    exception_from_before_continuation_and_exit;
classify(_, _, _, _) ->
    wrong_order.

install_patterns() ->
    Match = [{'_', [], [{exception_trace}]}],
    Targets = [
        {?MODULE, caught_inner, 0},
        {?MODULE, caught_outer, 0},
        {?MODULE, class_target, 1},
        {?MODULE, uncaught_inner, 0},
        {?MODULE, uncaught_outer, 0}
    ],
    [1 = erlang:trace_pattern(Target, Match, [local]) || Target <- Targets],
    ok.

watch_and_run(Tracer, Worker) ->
    Tracer ! {watch, self(), Worker},
    receive
        {watching, Worker} -> ok
    end,
    1 = erlang:trace(Worker, true, [call, arity, {tracer, Tracer}]),
    Worker ! go,
    receive
        {observed, Worker} -> ok
    end.

run() ->
    Parent = self(),
    Tracer = spawn(?MODULE, tracer, [Parent, [], none]),
    install_patterns(),
    Caught = spawn(?MODULE, caught_worker, [Tracer]),
    watch_and_run(Tracer, Caught),
    Classes = spawn(?MODULE, class_worker, [Tracer]),
    watch_and_run(Tracer, Classes),
    Uncaught = spawn(?MODULE, uncaught_worker, []),
    watch_and_run(Tracer, Uncaught),
    Tracer ! {result, Parent, Caught, Classes, Uncaught},
    receive
        Result -> Result
    end.
