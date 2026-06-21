%%% gizmo_event_logger: a gen_event handler that tallies widget_made events.
%%%
%%% Keeps a running count of widget_made notifications in its handler state.
%%% A `tally` call returns the count. Exercises the gen_event handler contract:
%%% init/1, handle_event/2 (the async notify path), and handle_call/2 (the sync
%%% read path).
-module(gizmo_event_logger).
-behaviour(gen_event).

-export([init/1, handle_event/2, handle_call/2]).

init([]) ->
    {ok, 0}.

handle_event({widget_made, _Name, _Id}, Count) ->
    {ok, Count + 1};
handle_event(_Other, Count) ->
    {ok, Count}.

handle_call(tally, Count) ->
    {ok, Count, Count}.
