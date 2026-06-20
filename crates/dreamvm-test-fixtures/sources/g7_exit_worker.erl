%% G7 supervisor-semantics fixture: a gen_server worker that exits on
%% command with a caller-chosen reason class.
%%
%% Drives the restart-type decision matrix in supervisor.erl: the
%% supervisor classifies a child's exit reason as normal-class
%% (`normal`, `shutdown`, `{shutdown, _}`) or abnormal, and that
%% classification -- crossed with the child's restart type
%% (`permanent` | `transient` | `temporary`) -- determines whether the
%% child is restarted, left as an `undefined` placeholder, or removed.
%%
%% The worker takes its exit reason as a `cast` so the supervisor sees
%% the gen_server terminate with exactly that reason. `{stop, Reason, S}`
%% from `handle_cast/2` makes gen_server exit with `Reason`:
%%   - cast `{exit, normal}`   -> exit reason `normal`   (normal-class)
%%   - cast `{exit, shutdown}` -> exit reason `shutdown` (normal-class)
%%   - cast `{exit, boom}`     -> exit reason `boom`     (abnormal)
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl restart/2 + child_exit semantics:
%%     a `transient` child is restarted only on abnormal termination;
%%     `normal`, `shutdown`, `{shutdown, _}` are NOT abnormal.
%%   lib/stdlib/src/gen_server.erl handle_common_reply/{stop} path.
-module(g7_exit_worker).
-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2, terminate/2]).

start_link() ->
    gen_server:start_link(?MODULE, [], []).

init([]) ->
    {ok, alive}.

handle_call(_Request, _From, State) ->
    {reply, ok, State}.

handle_cast({exit, Reason}, State) ->
    {stop, Reason, State};
handle_cast(_Msg, State) ->
    {noreply, State}.

handle_info(_Info, State) ->
    {noreply, State}.

terminate(_Reason, _State) ->
    ok.
