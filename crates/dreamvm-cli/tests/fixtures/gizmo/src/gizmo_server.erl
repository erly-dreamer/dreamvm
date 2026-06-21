%%% gizmo_server: the workhorse gen_server.
%%%
%%% make_widget/1 records a widget in the shared ETS table, bumps the
%%% counters metrics array, and notifies the gen_event manager. It reads the
%%% persistent_term config for the max_widgets cap, so it ties together ETS +
%%% counters + persistent_term + gen_event in one call path. crash/0 forces an
%%% abnormal exit to exercise the top supervisor's one_for_one restart.
-module(gizmo_server).
-behaviour(gen_server).

-export([start_link/0, make_widget/1, widget_count/0, crash/0]).
-export([init/1, handle_call/3, handle_cast/2]).

-define(PT_CONFIG, {gizmo, config}).
-define(METRICS, {gizmo, metrics}).
-define(ETS_TABLE, gizmo_registry).
-define(METRIC_WIDGETS, 1).

-record(state, {made = 0 :: non_neg_integer()}).

start_link() ->
    gen_server:start_link({local, ?MODULE}, ?MODULE, [], []).

%% Create a named widget. Returns {ok, Id} or {error, capacity} when the
%% configured max_widgets cap is hit.
make_widget(Name) ->
    gen_server:call(?MODULE, {make_widget, Name}).

widget_count() ->
    gen_server:call(?MODULE, widget_count).

crash() ->
    gen_server:cast(?MODULE, crash).

init([]) ->
    {ok, #state{}}.

handle_call({make_widget, Name}, _From, #state{made = Made} = State) ->
    #{max_widgets := Max} = persistent_term:get(?PT_CONFIG),
    case Made >= Max of
        true ->
            {reply, {error, capacity}, State};
        false ->
            Id = Made + 1,
            true = ets:insert(?ETS_TABLE, {Name, Id}),
            counters:add(persistent_term:get(?METRICS), ?METRIC_WIDGETS, 1),
            %% Tell the gen_event manager a widget was made. The state machine
            %% also listens via the same event stream.
            gizmo_events:widget_made(Name, Id),
            {reply, {ok, Id}, State#state{made = Id}}
    end;
handle_call(widget_count, _From, #state{made = Made} = State) ->
    {reply, Made, State}.

handle_cast(crash, State) ->
    {stop, deliberate_server_crash, State}.
