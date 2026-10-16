-module(dreamvm_native_get_state_mailbox).

-export([
    tail1/1,
    tail2/2,
    nontail/3,
    ordered/3,
    waiting_caller1/2,
    waiting_caller/3,
    waiting_caller_many/4,
    self1/0,
    self2/1,
    target/1,
    collect1/0,
    collect2/0,
    kill/1,
    kill_monitored/1,
    gc_requester/1,
    otp_sys/2
]).

tail1(Target) ->
    dreamvm_native:get_state(Target).

tail2(Target, Timeout) ->
    dreamvm_native:get_state(Target, Timeout).

nontail(Target, Timeout, Observer) ->
    Result = dreamvm_native:get_state(Target, Timeout),
    Observer ! {continued, self(), Result},
    {done, Result}.

ordered(Target, Timeout, Observer) ->
    self() ! {unrelated, before},
    Result = dreamvm_native:get_state(Target, Timeout),
    self() ! {unrelated, 'after'},
    First = receive
        {unrelated, _} = Message1 -> Message1
    end,
    Second = receive
        {unrelated, _} = Message2 -> Message2
    end,
    Observer ! {ordered, self(), Result, First, Second},
    {done, Result, First, Second}.

waiting_caller(Target, Timeout, Observer) ->
    Result = dreamvm_native:get_state(Target, Timeout),
    wait_after_result(Result, Observer).

waiting_caller1(Target, Observer) ->
    Result = dreamvm_native:get_state(Target),
    wait_after_result(Result, Observer).

%% Owning scan qualification retains every unmatched source until this real
%% caller consumes it. No receive pattern may skip an out-of-order message.
waiting_caller_many(Target, Timeout, Observer, Count) ->
    Result = dreamvm_native:get_state(Target, Timeout),
    TokenInfo = {erlang:seq_trace_info(label), erlang:seq_trace_info(serial)},
    Observer ! {result_token, self(), Result, TokenInfo},
    receive
        {finish, Token, Owner, Round, Ref} ->
            Count = drain_unrelated(Count, Ref, Owner, Round, 0),
            receive
                Extra -> error({unexpected_after_await, Extra})
            after 0 ->
                {done, Result, Token, Count, Owner, Round, TokenInfo}
            end
    end.

drain_unrelated(0, _Ref, _Owner, _Round, Count) -> Count;
drain_unrelated(Remaining, Ref, Owner, Round, Index) ->
    receive
        Message ->
            {Ref, {unrelated, Owner, Round, Index}} = Message,
            drain_unrelated(Remaining - 1, Ref, Owner, Round, Index + 1)
    after 0 ->
        error({missing_unrelated, Index})
    end.

wait_after_result(Result, Observer) ->
    Observer ! {result, self(), Result},
    receive
        {check, Token} ->
            Observation = receive
                Message -> {message, Message}
            after 0 ->
                empty
            end,
            Observer ! {mailbox, self(), Token, Observation},
            {done, Result, Observation}
    end.

self1() ->
    dreamvm_native:get_state(self()).

self2(Timeout) ->
    dreamvm_native:get_state(self(), Timeout).

target(Observer) ->
    Observer ! {target_ready, self()},
    target_loop(Observer, 0).

target_loop(Observer, Count) ->
    receive
        {system, From, get_state} ->
            Next = next_count(Count),
            Observer ! {request_seen, self(), Next},
            target_wait(Observer, From, Next);
        {get_count, ReplyTo, Token} ->
            ReplyTo ! {request_count, self(), Token, Count},
            target_loop(Observer, Count);
        stop ->
            ok
    end.

next_count(0) -> 1;
next_count(1) -> 2;
next_count(2) -> many;
next_count(many) -> many.

target_wait(Observer, From, Count) ->
    receive
        {reply_traced, Payload, Label} ->
            erlang:seq_trace(label, Label),
            erlang:seq_trace(send, true),
            erlang:seq_trace('receive', true),
            send_reply(From, Payload),
            target_loop(Observer, Count);
        {reply, Payload} ->
            send_reply(From, Payload),
            target_loop(Observer, Count);
        {reply_exit, Payload, Reason} ->
            send_reply(From, Payload),
            exit(Reason);
        {exit, Reason} ->
            exit(Reason);
        {get_count, ReplyTo, Token} ->
            ReplyTo ! {request_count, self(), Token, Count},
            target_wait(Observer, From, Count)
    end.

collect2() ->
    receive
        First ->
            receive
                Second -> {First, Second}
            end
    end.

collect1() ->
    receive
        Message -> Message
    end.

send_reply({_Pid, [alias | Alias] = Tag}, Payload) when is_reference(Alias) ->
    Alias ! {Tag, Payload};
send_reply({Pid, Tag}, Payload) ->
    Pid ! {Tag, Payload}.

kill(Pid) ->
    exit(Pid, kill).

kill_monitored(Pid) ->
    Ref = monitor(process, Pid),
    true = exit(Pid, kill),
    receive
        {'DOWN', Ref, process, Pid, killed} -> true
    end.

gc_requester(Pid) ->
    ok = erts_internal:request_system_task(
        Pid,
        normal,
        {garbage_collect, 93107, major}
    ),
    receive
        {garbage_collect, 93107, true} -> ok
    end.

otp_sys(Target, Timeout) ->
    sys:get_state(Target, Timeout).
