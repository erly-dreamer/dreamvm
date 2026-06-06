%% gen_event verification probe.
%%
%% Exercises the full gen_event lifecycle in dependency order:
%%   1. start      -- gen_event:start/0 -> {ok, Mgr}
%%   2. add        -- gen_event:add_handler(Mgr, ?MODULE, []) -> ok
%%   3. which      -- gen_event:which_handlers(Mgr) -> [?MODULE]
%%   4. notify     -- gen_event:notify(Mgr, test_event) -> ok
%%   5. sync_notify-- gen_event:sync_notify(Mgr, {sync, self()}) -> ok
%%                    handler sends self() a confirmation message
%%   6. call       -- gen_event:call(Mgr, ?MODULE, get_count) -> N
%%   7. swap       -- gen_event:swap_handler(Mgr, {?MODULE, swap_args},
%%                      {gen_event_probe_h2, []}) -> ok
%%                    (h2 = same module but a second handler via tuple id)
%%   8. delete     -- gen_event:delete_handler(Mgr, gen_event_probe_h2, del_args) -> ok
%%   9. stop       -- gen_event:stop(Mgr) -> ok
%%
%% Scenario 10: logger:*  (not tested here; logger smoke is in phase4_user_handler_fires.rs)
%%
%% Handler state: integer event counter, incremented on every handle_event.
%% sync_notify handler sends {confirmed, N} to the driver so the driver can
%% do a real receive, exercising the selective-receive substrate.
%%
%% OTP source citations:
%%   gen_event:start/0           gen_event.erl:641
%%   gen_event:add_handler/3     gen_event.erl:850
%%   gen_event:notify/2          gen_event.erl:900
%%   gen_event:sync_notify/2     gen_event.erl:914
%%   gen_event:call/3            gen_event.erl:919
%%   gen_event:swap_handler/3    gen_event.erl:1507
%%   gen_event:delete_handler/3  gen_event.erl:1471
%%   gen_event:stop/1            gen_event.erl:1542
-module(gen_event_probe).
-behaviour(gen_event).

-export([run/0]).

%% gen_event callbacks
-export([init/1, handle_event/2, handle_call/2, handle_info/2,
         terminate/2, code_change/3]).

%% -------------------------------------------------------------------------
%% Driver
%% -------------------------------------------------------------------------

run() ->
    %% Step 1: start
    {ok, Mgr} = gen_event:start(),

    %% Step 2: add_handler
    ok = gen_event:add_handler(Mgr, ?MODULE, []),

    %% Step 3: which_handlers
    [?MODULE] = gen_event:which_handlers(Mgr),

    %% Step 4: notify (async)
    ok = gen_event:notify(Mgr, test_event),

    %% Step 5: sync_notify (synchronous; handler sends confirmation)
    ok = gen_event:sync_notify(Mgr, {sync, self()}),
    %% The handler sends {gen_event_probe_confirmed, Count} after the sync event.
    receive
        {gen_event_probe_confirmed, _N} -> ok
    after 5000 ->
        error(sync_notify_confirmation_timeout)
    end,

    %% Step 6: call
    Count = gen_event:call(Mgr, ?MODULE, get_count),
    true = is_integer(Count),
    true = Count >= 2,   %% at least notify + sync_notify

    %% Step 7: swap_handler -- replace ?MODULE with gen_event_probe_h2 (same
    %% module but with an {?MODULE, h2} tuple-id handler for disambiguation).
    ok = gen_event:swap_handler(Mgr, {?MODULE, swap_args}, {?MODULE, {swap_init, Count}}),

    %% After swap, which_handlers must list the new handler id.
    %% gen_event:swap_handler installs the NewHandler as specified.
    %% When NewHandler is a module atom, it appears as just the atom.
    Handlers = gen_event:which_handlers(Mgr),
    true = lists:member(?MODULE, Handlers),

    %% Step 8: delete_handler
    ok = gen_event:delete_handler(Mgr, ?MODULE, del_args),

    %% After delete, no handlers remain.
    [] = gen_event:which_handlers(Mgr),

    %% Step 9: stop
    ok = gen_event:stop(Mgr),

    ok.

%% -------------------------------------------------------------------------
%% gen_event callbacks
%% -------------------------------------------------------------------------

%% init/1 -- called by add_handler or as swap target.
%% InitArgs for fresh add: [].
%% InitArgs for swap target: {Args2, TerminateReturnValue} per OTP gen_event.erl spec.
%%   gen_event:swap_handler(Mgr, {OldH, Args1}, {NewH, Args2}) calls
%%   NewMod:init({Args2, Term}) where Term = OldMod:terminate(Args1, State).
%%   Here Args2 = {swap_init, PrevCount} and Term = swapped_ok.
init([]) ->
    {ok, 0};
init({{swap_init, PrevCount}, _PrevTerm}) ->
    {ok, PrevCount}.

%% handle_event/2 -- called by notify and sync_notify
handle_event({sync, DriverPid}, Count) ->
    NewCount = Count + 1,
    DriverPid ! {gen_event_probe_confirmed, NewCount},
    {ok, NewCount};
handle_event(_Event, Count) ->
    {ok, Count + 1}.

%% handle_call/2 -- called by gen_event:call/3
handle_call(get_count, Count) ->
    {ok, Count, Count}.

%% handle_info/2 -- handle stray messages (optional callback)
handle_info(_Info, Count) ->
    {ok, Count}.

%% terminate/2 -- called by delete_handler or swap_handler
terminate(swap_args, _Count) ->
    %% Return value passed as 2nd element of {swap_init, Term} to new handler.
    swapped_ok;
terminate(_Args, _Count) ->
    ok.

%% code_change/3 -- required for hot-upgrade; no-op here.
code_change(_OldVsn, Count, _Extra) ->
    {ok, Count}.
