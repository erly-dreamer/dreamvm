%% Exercise a compiler-emitted heap reservation larger than the default heap.
%%
%% Keeping every element dynamic prevents the list from becoming a literal.
%% The compiler emits one heap check for the 120 cons cells (240 words), which
%% is larger than OTP's 233-word initial young heap. The returned heap fields
%% make it observable whether collection and resizing happened before the list
%% construction, while the list itself remains live.
-module(heap_need_probe).
-export([run/0, max_heap_kill/0]).

run() ->
    Parent = self(),
    spawn(fun() -> Parent ! {heap_need_probe, probe()} end),
    receive
        {heap_need_probe, Result} -> Result
    end.

%% The requested heap snaps to 376 words. OTP counts that prospective heap
%% block against max_heap_size before construction, even though this fresh
%% process has very little live data.
max_heap_kill() ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        process_flag(max_heap_size, #{
            size => 300,
            kill => true,
            error_logger => false
        }),
        Parent ! {unexpected_heap_need_result, probe()}
    end),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason;
        {unexpected_heap_need_result, _} -> survived
    end.

probe() ->
    X = self(),
    List = [
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X,
        X, X, X, X, X, X, X, X, X, X
    ],
    {heap_size, HeapSize} = process_info(self(), heap_size),
    {total_heap_size, TotalHeapSize} = process_info(self(), total_heap_size),
    {garbage_collection, GcInfo} = process_info(self(), garbage_collection),
    {length(List), HeapSize, TotalHeapSize, minor_gcs(GcInfo)}.

minor_gcs([{minor_gcs, Count} | _]) -> Count;
minor_gcs([_ | Rest]) -> minor_gcs(Rest);
minor_gcs([]) -> 0.
