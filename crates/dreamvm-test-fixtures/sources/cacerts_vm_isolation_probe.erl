%% Drives the native public_key CA-cache leaves through real bytecode.
%%
%% The cache belongs to the VM. Tests keep two scheduler runtimes alive and
%% interleave these calls to prove that clearing one cache cannot clear the
%% other.
-module(cacerts_vm_isolation_probe).
-export([
    load/1,
    clear/0,
    load_with_progress/1,
    get_with_progress/0,
    cancelled_load_preserves/2
]).

load(Path) ->
    public_key:cacerts_load(Path).

clear() ->
    public_key:cacerts_clear().

load_with_progress(Path) ->
    with_ticker(fun() -> public_key:cacerts_load(Path) end).

get_with_progress() ->
    with_ticker(fun() -> length(public_key:cacerts_get()) end).

cancelled_load_preserves(SeedPath, ReplacementPath) ->
    ok = public_key:cacerts_load(SeedPath),
    %% The killer and loader share a runnable lane. A high-priority loader
    %% can otherwise exclude its normal-priority parent before exit/2 runs.
    process_flag(priority, high),
    Parent = self(),
    {Loader, Ref} = spawn_monitor(fun() ->
        process_flag(priority, high),
        Parent ! loader_started,
        public_key:cacerts_load(ReplacementPath)
    end),
    receive loader_started -> ok end,
    exit(Loader, kill),
    receive {'DOWN', Ref, process, Loader, killed} -> ok end,
    length(public_key:cacerts_get()).

with_ticker(Operation) ->
    Parent = self(),
    process_flag(priority, high),
    Ticker = spawn(fun() -> ticker(Parent, 0) end),
    Ticker ! go,
    Result = Operation(),
    Ticker ! {stop, self()},
    receive
        {ticks, Count} -> {Result, Count}
    end.

ticker(Parent, Count) ->
    receive
        go -> ticker_running(Parent, Count)
    end.

ticker_running(Parent, Count) ->
    receive
        {stop, Parent} -> Parent ! {ticks, Count}
    after 0 ->
        ticker_running(Parent, Count + 1)
    end.
