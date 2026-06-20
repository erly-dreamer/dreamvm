%% gss_worker: a feature-rich gen_server callback module used by the COMPOSED
%% gen_server / sys / proc_lib stress driver (gss_composed_driver). It is built
%% to be driven through interleaved sys:suspend / sys:get_state /
%% sys:replace_state / sys:resume / sys:trace / sys:get_status flows while it
%% processes calls, casts, infos, handle_continue chains, hibernation, deferred
%% replies, and a deliberate crash for the supervised-restart leg.
%%
%% State is a map so sys:replace_state can surgically rewrite one key and the
%% driver can observe the effect via a later call. format_status/1 overrides
%% BOTH the {state, _} and {message, _} groups so the get_status leg can assert
%% the override fired (OTP 29 uses the map-arg format_status/1 callback).
%%
%% OTP source (pinned 29.0.1, lib/stdlib/src/gen_server.erl):
%%   - handle_continue/2 chain: a {noreply, S, {continue, C}} return drives
%%     Mod:handle_continue(C, S) before the next message (try_dispatch ->
%%     handle_common_reply via the continue tag).
%%   - {stop, Reason, Reply, S} replies THEN terminates; {stop, Reason, S}
%%     terminates with no reply.
%%   - gen_server:reply(From, Reply) lets a *different* process answer a call,
%%     so a handler can stash From and reply later (deferred reply).
%%   - {noreply, S, hibernate} parks the process in proc_lib:hibernate; the
%%     next message wakes it and re-enters the loop with state intact.
%%   - format_status/1 (arity 1, map arg) is preferred over the deprecated
%%     format_status/2 in OTP 27+; it receives a map with :state and :message
%%     keys and returns a map with the (possibly scrubbed) overrides.
-module(gss_worker).
-behaviour(gen_server).

-export([start_link/0, start_link/1]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2,
         handle_continue/2, terminate/2, code_change/3, format_status/1]).

start_link() ->
    start_link([]).

start_link(Opts) ->
    gen_server:start_link(?MODULE, Opts, []).

init(Opts) ->
    Base = #{count => 0, log => [], secret => initial, last_continue => none},
    case lists:member(continue_on_init, Opts) of
        true ->
            %% init can request an immediate handle_continue before any message.
            {ok, Base, {continue, {seed, 100}}};
        false ->
            {ok, Base}
    end.

%% --- calls ---

%% A plain synchronous increment.
handle_call(increment, _From, S) ->
    {reply, ok, bump(S)};

%% Read the whole state map.
handle_call(get, _From, S) ->
    {reply, S, S};

%% Read just the secret key (so sys:replace_state edits are observable).
handle_call(get_secret, _From, S) ->
    {reply, maps:get(secret, S), S};

%% Read the recorded continue trail.
handle_call(get_last_continue, _From, S) ->
    {reply, maps:get(last_continue, S), S};

%% A call that returns {reply, R, S, {continue, C}}: reply immediately, THEN run
%% a handle_continue chain. The chain records each step into `log`.
handle_call(reply_then_continue, _From, S) ->
    {reply, replied, S, {continue, {step, a}}};

%% A call that defers its reply: stash From, spawn a task that answers later via
%% gen_server:reply/2, and return {noreply, S} so the server keeps serving.
handle_call(defer_reply, From, S) ->
    spawn(fun() ->
        %% The deferred answerer is a *different* process; it replies to the
        %% original caller's From tag. No sleep needed under the cooperative
        %% scheduler -- the reply lands in the caller's mailbox.
        gen_server:reply(From, deferred_answer)
    end),
    {noreply, S};

%% A call that hibernates after replying: {reply, R, S, hibernate}.
handle_call(reply_and_hibernate, _From, S) ->
    {reply, hibernating, S, hibernate};

%% A call that stops the server WITH a reply: {stop, Reason, Reply, S}.
handle_call(stop_with_reply, _From, S) ->
    {stop, normal, stopped_with_reply, S};

%% A call that stops the server WITHOUT a reply: {stop, Reason, S}. The caller's
%% gen_server:call sees the server exit and raises (caught by the driver).
handle_call(stop_no_reply, _From, S) ->
    {stop, normal, S};

%% A call that crashes the handler (for the supervised-restart leg).
handle_call(crash, _From, _S) ->
    error(deliberate_handle_call_crash);

%% A call that takes "forever" (blocks) -- used for the call-timeout leg. It
%% returns {noreply, S} and never replies, so the caller's gen_server:call
%% times out.
handle_call(never_reply, _From, S) ->
    {noreply, S}.

%% --- casts ---

handle_cast({set_secret, V}, S) ->
    {noreply, S#{secret => V}};

handle_cast(bump, S) ->
    {noreply, bump(S)};

%% A cast that hibernates: {noreply, S, hibernate}.
handle_cast(hibernate_now, S) ->
    {noreply, S, hibernate};

%% A cast that starts a handle_continue chain.
handle_cast(start_continue_chain, S) ->
    {noreply, S, {continue, {step, a}}}.

%% --- infos ---

handle_info({bump_info, N}, S) ->
    {noreply, S#{count => maps:get(count, S) + N}};

handle_info(hibernate_now, S) ->
    {noreply, S, hibernate};

handle_info(_Other, S) ->
    {noreply, S}.

%% --- handle_continue chain ---
%% {step, a} -> records `a`, continues to {step, b}
%% {step, b} -> records `b`, continues to {step, c}
%% {step, c} -> records `c`, stops continuing (plain noreply)
%% {seed, N} -> sets count to N (the init continue)
handle_continue({seed, N}, S) ->
    {noreply, S#{count => N, last_continue => {seed, N}}};
handle_continue({step, a}, S) ->
    {noreply, push_log(a, S#{last_continue => a}), {continue, {step, b}}};
handle_continue({step, b}, S) ->
    {noreply, push_log(b, S#{last_continue => b}), {continue, {step, c}}};
handle_continue({step, c}, S) ->
    {noreply, push_log(c, S#{last_continue => c})}.

terminate(_Reason, _S) ->
    ok.

code_change(_OldVsn, S, _Extra) ->
    {ok, S}.

%% format_status/1: override BOTH the state group (scrub the secret) and the
%% message group. OTP 29 passes a map with :state and (optionally) :message
%% keys; we return a map with our overrides merged in.
format_status(Status) ->
    State = maps:get(state, Status, #{}),
    Scrubbed = State#{secret => redacted},
    Status#{state => Scrubbed, message => format_status_message_override}.

%% --- helpers ---

bump(S) ->
    S#{count => maps:get(count, S) + 1}.

push_log(X, S) ->
    S#{log => maps:get(log, S) ++ [X]}.
