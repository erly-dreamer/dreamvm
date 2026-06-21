%%% gizmo_worker: a minimal supervised gen_server used under the rest_for_one
%%% nested supervisor. Each worker is named (alpha | beta) and bumps a
%%% generation counter keyed {worker_gen, Name} in the shared ETS table every
%%% time it inits. A test crashes a worker and reads the generations back to
%%% prove the rest_for_one restart shape.
-module(gizmo_worker).
-behaviour(gen_server).

-export([start_link/1, crash/1, ping/1]).
-export([init/1, handle_call/3, handle_cast/2]).

-define(ETS_TABLE, gizmo_registry).

start_link(Name) ->
    gen_server:start_link({local, reg_name(Name)}, ?MODULE, Name, []).

%% Force an abnormal exit so the supervisor restarts per its strategy.
crash(Name) ->
    gen_server:cast(reg_name(Name), crash).

%% Synchronous liveness probe.
ping(Name) ->
    gen_server:call(reg_name(Name), ping).

init(Name) ->
    %% Bump this worker's start generation. update_counter with a default
    %% seeds the row at 0 then adds 1 on the first init.
    _ = ets:update_counter(?ETS_TABLE, {worker_gen, Name}, {2, 1}, {{worker_gen, Name}, 0}),
    {ok, Name}.

handle_call(ping, _From, Name) ->
    {reply, {pong, Name}, Name}.

handle_cast(crash, Name) ->
    %% Abnormal stop: the supervisor sees a non-normal reason and restarts.
    {stop, {deliberate_crash, Name}, Name}.

reg_name(alpha) -> gizmo_worker_alpha;
reg_name(beta) -> gizmo_worker_beta.
