%%% gizmo_events: the gen_event manager wrapper.
%%%
%%% Owns a single registered event manager. start_link/0 starts the manager
%%% and installs the gizmo_event_logger handler. widget_made/2 notifies the
%%% manager; tally/0 reads the handler's running count back via a synchronous
%%% gen_event call. Started first in the supervision tree so its handler is in
%%% place before gizmo_server emits its first event.
-module(gizmo_events).

-export([start_link/0, widget_made/2, tally/0]).

-define(MANAGER, ?MODULE).

start_link() ->
    case gen_event:start_link({local, ?MANAGER}) of
        {ok, Pid} ->
            ok = gen_event:add_handler(?MANAGER, gizmo_event_logger, []),
            {ok, Pid};
        Other ->
            Other
    end.

%% Fire-and-forget notification that a widget was made.
widget_made(Name, Id) ->
    gen_event:notify(?MANAGER, {widget_made, Name, Id}).

%% Synchronous read of how many widget_made events the handler has seen.
tally() ->
    gen_event:call(?MANAGER, gizmo_event_logger, tally).
