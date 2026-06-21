%% G6 advanced gen_statem probe: format_status/1 state redaction.
%%
%% The OTP 25+ map-form format_status/1 callback lets a gen_statem scrub
%% sensitive data from the reported state. sys:get_status/1 must route the
%% Data section through format_status/1, so a secret value held in the live
%% Data is replaced by a redaction marker in the status report -- the secret
%% must NOT appear, the marker MUST.
%%
%% sys:get_status/1 returns
%%   {status, Pid, {module, gen_statem},
%%    [PDict, SysState, Parent, Dbg,
%%     [{header, _}, {data, _ProcInfo}, {data, [{"State", FormattedState}]}]]}
%% and FormattedState is the format_status/1-massaged {State, Data}.  This probe
%% reaches into that Misc list structurally (no io_lib) and asserts the live
%% Data map's `secret` was scrubbed from "TOPSECRET" to 'GONE'.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   The "State" entry's data map carries secret => 'GONE' (never "TOPSECRET").
%%
%% OTP citations:
%%   format_status/1 (map form) -- lib/stdlib/src/gen_statem.erl
%%     format_status/2 -> Module:format_status(Status) when exported; the
%%     returned map's `data` key replaces the reported Data section.
%%   sys:get_status -> gen_statem:format_status -- gen_statem.erl system_get_state
%%     / format_status wiring invoked by sys:get_status/1.
-module(g6_statem_adv_format_status).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, handle_event/4, terminate/3, format_status/1]).

run() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    {status, _Pid, {module, gen_statem}, Items} = sys:get_status(Pid),
    [_PDict, _SysState, _Parent, _Dbg, Misc] = Items,
    %% Misc holds two {data, _} sections; the State section is the one whose
    %% list has a "State" key. Pull the formatted {State, Data} from it.
    {st, ReportedData} = find_state(Misc),
    %% The secret must have been scrubbed by format_status/1.
    'GONE' = maps:get(secret, ReportedData),
    1 = maps:get(n, ReportedData),
    ok = gen_statem:stop(Pid),
    pass.

find_state([{data, KVs} | Rest]) ->
    case lists:keyfind("State", 1, KVs) of
        {"State", FormattedState} -> FormattedState;
        false -> find_state(Rest)
    end;
find_state([_ | Rest]) ->
    find_state(Rest).

init([]) ->
    {ok, st, #{secret => "TOPSECRET", n => 1}}.

callback_mode() -> handle_event_function.

handle_event(_T, _C, _State, Data) ->
    {keep_state, Data}.

terminate(_R, _S, _D) -> ok.

%% Map-form format_status/1: scrub the secret from the reported Data.
format_status(Status = #{data := Data}) ->
    Status#{data => Data#{secret => 'GONE'}}.
