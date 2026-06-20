%% gen_event ADVANCED differential driver: supervised-handler crash semantics,
%% handler-crash isolation, and the remove_handler return form.
%%
%% Proves on DREAM exactly as on C BEAM (OTP 29.0.1):
%%  1. add_sup_handler supervises the CALLING process; when that handler
%%     crashes the caller receives {gen_event_EXIT, Handler, Reason} where
%%     Reason = {'EXIT', {ErrReason, Stacktrace}} for a handle_event error.
%%  2. handler-crash ISOLATION: a sibling plain handler installed in the same
%%     manager survives the crash and stays in which_handlers.
%%  3. the manager itself stays alive after a handler crash (still answers).
%%  4. a handler returning `remove_handler` from handle_event is removed and
%%     does NOT send a gen_event_EXIT (it was a plain add_handler).
%%
%% run/0 returns `ok` on full success; any divergence is a badmatch crash
%% naming the failed step (same self-asserting style as r2_sys_chain_driver).
-module(ge_sup_driver).
-export([run/0]).
-behaviour(gen_event).
-export([init/1, handle_event/2, handle_call/2, handle_info/2, terminate/2, code_change/3]).

run() ->
    {ok, Mgr} = gen_event:start(),
    %% sup1 is SUPERVISED: run/0's process is the supervisor of this handler.
    ok = gen_event:add_sup_handler(Mgr, {?MODULE, sup1}, [sup1]),
    %% plain is a vanilla handler that must survive sup1 crashing.
    ok = gen_event:add_handler(Mgr, {?MODULE, plain}, [plain]),

    %% Crash sup1 only.
    ok = gen_event:notify(Mgr, {crash, sup1}),

    %% (1) the gen_event_EXIT signal: exact id, EXIT-wrapped reason class.
    receive
        {gen_event_EXIT, {?MODULE, sup1}, {'EXIT', {{deliberate_crash, sup1}, _ST}}} -> ok
    after 2000 ->
        error(no_gen_event_exit)
    end,

    %% (2)+(3) the manager survived and the plain handler is isolated/alive.
    [{?MODULE, plain}] = gen_event:which_handlers(Mgr),
    %% manager still answers a call routed to the plain handler.
    pong = gen_event:call(Mgr, {?MODULE, plain}, ping),

    %% (4) remove_handler return form on the plain handler -> removed silently.
    ok = gen_event:notify(Mgr, {please_remove, plain}),
    %% notify is async; sync_notify guarantees the handle_event ran.
    ok = sync_drain(Mgr),
    [] = gen_event:which_handlers(Mgr),

    ok = gen_event:stop(Mgr),
    ok.

%% A sync_notify with no handlers is still ok; used to flush the async notify.
sync_drain(Mgr) ->
    gen_event:sync_notify(Mgr, drain).

init([Id]) -> {ok, Id}.

handle_event({crash, Which}, Id) when Which =:= Id ->
    erlang:error({deliberate_crash, Which});
handle_event({please_remove, Which}, Id) when Which =:= Id ->
    remove_handler;
handle_event(_E, Id) ->
    {ok, Id}.

handle_call(ping, Id) -> {ok, pong, Id};
handle_call(_R, Id) -> {ok, ok, Id}.
handle_info(_I, Id) -> {ok, Id}.
terminate(_A, _Id) -> ok.
code_change(_O, Id, _E) -> {ok, Id}.
