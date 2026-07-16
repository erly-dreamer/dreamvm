%% Exercise a compiler-emitted heap reservation larger than the default heap.
%%
%% Keeping every element dynamic prevents the list from becoming a literal.
%% The compiler emits one heap check for the 120 cons cells (240 words), which
%% is larger than OTP's 233-word initial young heap. The returned heap fields
%% make it observable whether collection and resizing happened before the list
%% construction, while the list itself remains live.
-module(heap_need_probe).
-export([
    run/0,
    max_heap_kill/0,
    deep_stack_max_heap_kill/0,
    ordinary_alloc_stack_max_heap_kill/0,
    explicit_gc_stack_max_heap_kill/0
]).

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

%% A non-tail recursive chain consumes the combined heap/stack segment even
%% though it allocates almost no heap data. Each frame keeps N across the
%% recursive call, forcing a Y slot plus its continuation-pointer word.
deep_stack_max_heap_kill() ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        process_flag(max_heap_size, #{
            size => 300,
            kill => true,
            error_logger => false
        }),
        Parent ! {unexpected_deep_stack_result, deep(400)}
    end),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason;
        {unexpected_deep_stack_result, _} -> survived
    end.

deep(0) -> done;
deep(N) -> keep(N, deep(N - 1)).

keep(_N, Result) -> Result.

%% A BIF-produced tuple crosses the shared block boundary while its 201 physical
%% heap words remain below the 233-word max. Unlike the compiler-emitted
%% Allocate/TestHeap probes above, make_tuple/2 carries no DREAM heap
%% reservation. The explicit GC after construction makes OTP's observable
%% result unambiguously `killed`; in DREAM the pressure yield happens
%% immediately after the allocating BIF, before that call, so this exercises
%% the scheduler's ordinary no-reservation boundary with the recursive stack
%% still open.
ordinary_alloc_stack_max_heap_kill() ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        process_flag(max_heap_size, #{
            size => 233,
            kill => true,
            error_logger => false
        }),
        Parent ! {unexpected_ordinary_alloc_result,
                  deep_alloc(40, <<0:960>>)}
    end),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason;
        {unexpected_ordinary_alloc_result, _} -> survived
    end.

deep_alloc(0, _Bin) ->
    Value = erlang:make_tuple(200, ok),
    garbage_collect(),
    Value;
deep_alloc(N, Bin) -> {N, deep_alloc(N - 1, Bin)}.

%% Grow the stack before installing the max. No allocation-pressure collection
%% can enforce that not-yet-present limit; the explicit GC at the bottom must
%% count the open stack even though the physical heap is nearly empty.
explicit_gc_stack_max_heap_kill() ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        Parent ! {unexpected_explicit_gc_result, deep_explicit_gc(200)}
    end),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason;
        {unexpected_explicit_gc_result, _} -> survived
    end.

deep_explicit_gc(0) ->
    process_flag(max_heap_size, #{
        size => 300,
        kill => true,
        error_logger => false
    }),
    garbage_collect(),
    done;
deep_explicit_gc(N) -> {N, deep_explicit_gc(N - 1)}.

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
