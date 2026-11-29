%% The Erlang bridge between the Gleam app and the Rust scorer.
%%
%% It holds the standard OTP pieces Gleam does not write itself: the
%% application callback, the supervisor, and plain `gen_server:call`s.
-module(doc_search_ffi).
-behaviour(application).
-behaviour(supervisor).

-export([start/2, stop/1, init/1]).
-export([start_app/0, call/1, stop_app/0]).

-define(SCORER, rust_bm25_scorer).
-define(EVENTS, doc_search_events).

%% OTP application callback: start the supervisor.
start(_Type, _Args) ->
    supervisor:start_link({local, doc_search_sup}, ?MODULE, []).

stop(_State) ->
    ok.

%% Supervisor callback. The scorer's start function is
%% `dreamvm_native:spawn_link(Type, Options, Name)`, which starts the Rust
%% service linked to this supervisor and registers it as `rust_bm25_scorer`.
init([]) ->
    Scorer = #{
        id => ?SCORER,
        start => {dreamvm_native, spawn_link, [bm25_scorer, {scorer_options, ?EVENTS}, ?SCORER]},
        restart => permanent,
        shutdown => 5000,
        type => worker
    },
    {ok, {#{strategy => one_for_one}, [Scorer]}}.

%% Start the application (and with it the scorer).
start_app() ->
    {ok, _} = application:ensure_all_started(doc_search),
    nil.

%% Send one request to the scorer and return its reply. The Gleam types on
%% both sides describe the tuples that travel through here.
call(Request) ->
    gen_server:call(?SCORER, Request).

%% Stop the application, wait for the scorer to exit, and return the stats it
%% sent from `terminate`. A process's messages arrive before its exit
%% notice, so the stats are already in the mailbox when the `'DOWN'` arrives.
stop_app() ->
    true = register(?EVENTS, self()),
    Scorer = whereis(?SCORER),
    Ref = monitor(process, Scorer),
    try
        ok = application:stop(doc_search),
        receive
            {'DOWN', Ref, process, Scorer, shutdown} -> ok
        after 5000 ->
            error(scorer_shutdown_timeout)
        end
    after
        unregister(?EVENTS)
    end,
    receive
        {scorer_stopped, _Documents, _Queries} = Stats -> Stats
    after 0 ->
        error(no_final_stats)
    end.
