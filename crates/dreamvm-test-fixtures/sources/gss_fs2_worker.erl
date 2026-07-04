%% gen_server exporting ONLY the legacy format_status/2 (arity 2), NOT
%% format_status/1. Exercises the {false, true} branch of gen:format_status/4
%% (lib/stdlib/src/gen.erl): Mod:format_status(Opt, [PDict, State]) is invoked
%% and its return is spliced into the sys:get_status Misc section as '$status'.
%% The callback scrubs a secret key to 'GONE' so a driver can prove the /2
%% callback actually fired.
-module(gss_fs2_worker).
-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, format_status/2]).

start_link() ->
    gen_server:start_link(?MODULE, [], []).

init([]) ->
    {ok, #{secret => "TOPSECRET", n => 1}}.

handle_call(get, _From, S) ->
    {reply, S, S};
handle_call(_Req, _From, S) ->
    {reply, ok, S}.

handle_cast(_Msg, S) ->
    {noreply, S}.

%% Legacy format_status/2 (OTP 27-deprecated, still dispatched when /1 is
%% absent). Opt :: normal | terminate; StatusData :: [PDict, State].
%% Returns the old-form term list; scrubs the secret.
format_status(_Opt, [_PDict, State]) ->
    Scrubbed = maps:put(secret, 'GONE', State),
    [{data, [{"State", Scrubbed}]}].
