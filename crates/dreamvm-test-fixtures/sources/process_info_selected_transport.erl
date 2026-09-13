%% Real-BEAM endpoints for deterministic selected process-info transport tests.
%%
%% The Rust oracle owns process placement and scheduler order. It spawns
%% target/1 on one scheduler and a probe on another, then drives each requester
%% until its signal has been staged before deciding which target-side signal
%% comes next. This keeps cutoff, terminal, and caller-ingress assertions out
%% of a timing-sensitive all-Erlang driver.
%%
%% OTP 29.0.5 is the compatibility authority. The target starts receive-parked
%% after publishing {target_ready, Target}. An ordinary marker is acknowledged
%% as {target_marker, Target, Marker}, which lets the oracle prove whether it
%% was inside or after the process-info request cutoff. The marker protocol has
%% an explicit reply pid so the observer need not be the process that spawned
%% the target.
%%
%% probe/3 invokes the real erlang:process_info/2 BIF as a non-tail external
%% call and publishes the result only after the selected request/reply path has
%% resumed its caller. probe_tail/2 returns the same BIF directly, pinning the
%% tail external-call continuation. self_status/1 exercises both the singleton
%% and list forms against the running caller itself.
%%
%% probe_with_prequeued_marker/4 first queues an ordinary message to itself.
%% After process_info/2 resumes, a selective receive must recover that exact
%% message. The returned `preserved` atom proves the process-info reply did not
%% consume or discard the caller's already queued ordinary message.
%%
%% killer/2 and the paired ordering helpers preserve the real erlang:exit/2
%% shape for legacy/default parity coverage. Selected exit/2 is outside the
%% direct ProcessBIF continuation cut, whose closed and fatal tests instead
%% inject the production exit-signal shape at the scheduler owner boundary.
%%
%% hibernated_target/1 and suspend_then_probe/3 cover two targets that cannot
%% run ordinary user code to serve the request. sensitive_target/1 retains one
%% unmatched message plus one dictionary entry while the sensitive flag is set,
%% pinning OTP's combined-list scrubbing without losing the singleton physical
%% message_queue_len distinction.
%%
%% await_one/0 is a minimal observer. The Rust harness can spawn it on either
%% scheduler and pass its pid as ReadyTo or ReplyTo; its exit value is the first
%% message it receives.
-module(process_info_selected_transport).
-export([target/1, marker/3, probe/3, probe_tail/2, self_status/1,
         probe_with_prequeued_marker/4, killer/2,
         request_then_kill/3, kill_then_request/3, hibernated_target/1,
         hibernated_target_resume/1, suspend_then_probe/3,
         sensitive_target/1, gc_requester/1, await_one/0]).

target(ReadyTo) ->
    ReadyTo ! {target_ready, self()},
    target_loop().

target_loop() ->
    receive
        {marker, ReplyTo, Marker} ->
            ReplyTo ! {target_marker, self(), Marker},
            target_loop();
        {stop, ReplyTo} ->
            ReplyTo ! {target_stopped, self()},
            ok;
        stop ->
            ok
    end.

marker(ReplyTo, Target, Marker) ->
    Target ! {marker, ReplyTo, Marker},
    {marker_sent, self(), Target, Marker}.

probe(ReplyTo, Target, Items) ->
    Result = erlang:process_info(Target, Items),
    Envelope = {process_info_reply, self(), Target, Result},
    ReplyTo ! Envelope,
    Envelope.

probe_tail(Target, Item) ->
    erlang:process_info(Target, Item).

%% Force one real major collection while Target retains another ProcessBIF's
%% parked continuation. The literal request identifier avoids the separate
%% dynamic-ID detach path and gives the Rust harness one exact expected reply.
gc_requester(Target) ->
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, 93104, major}
    ),
    receive
        {garbage_collect, 93104, true} -> ok
    end.

self_status(ReplyTo) ->
    Singleton = erlang:process_info(self(), status),
    Listed = erlang:process_info(self(), [status]),
    Envelope = {self_status_reply, self(), Singleton, Listed},
    ReplyTo ! Envelope,
    Envelope.

probe_with_prequeued_marker(ReplyTo, Target, Items, Marker) ->
    Queued = {caller_marker, Marker},
    self() ! Queued,
    Result = erlang:process_info(Target, Items),
    Preserved = receive
                    Queued -> preserved
                after 0 ->
                    missing
                end,
    Envelope = {process_info_reply_with_caller_marker, self(), Target,
                Result, Marker, Preserved},
    ReplyTo ! Envelope,
    Envelope.

killer(ReplyTo, Target) ->
    Result = erlang:exit(Target, kill),
    Envelope = {kill_reply, self(), Target, Result},
    ReplyTo ! Envelope,
    Envelope.

request_then_kill(ReplyTo, Target, Items) ->
    InfoResult = erlang:process_info(Target, Items),
    KillResult = erlang:exit(Target, kill),
    Envelope = {request_then_kill_reply, self(), Target,
                InfoResult, KillResult},
    ReplyTo ! Envelope,
    Envelope.

kill_then_request(ReplyTo, Target, Items) ->
    KillResult = erlang:exit(Target, kill),
    InfoResult = erlang:process_info(Target, Items),
    Envelope = {kill_then_request_reply, self(), Target,
                KillResult, InfoResult},
    ReplyTo ! Envelope,
    Envelope.

hibernated_target(ReadyTo) ->
    ReadyTo ! {hibernated_ready, self()},
    erlang:hibernate(?MODULE, hibernated_target_resume, [ReadyTo]).

hibernated_target_resume(ReadyTo) ->
    erlang:hibernate(?MODULE, hibernated_target_resume, [ReadyTo]).

suspend_then_probe(ReplyTo, Target, Items) ->
    SuspendResult = erlang:suspend_process(Target),
    InfoResult = erlang:process_info(Target, Items),
    Envelope = {suspend_then_probe_reply, self(), Target,
                SuspendResult, InfoResult},
    ReplyTo ! Envelope,
    Envelope.

sensitive_target(ReadyTo) ->
    false = erlang:process_flag(sensitive, true),
    put(secret_key, secret_value),
    self() ! secret_message,
    ReadyTo ! {sensitive_ready, self()},
    receive
        stop -> ok
    end.

await_one() ->
    receive
        Message -> Message
    end.
