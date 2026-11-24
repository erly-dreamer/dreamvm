%% Collected heap objects count at OTP's size. For each kind of boxed term,
%% a worker holds 40 of them through a full sweep and then a minor collection,
%% which promotes them to the old heap. The parent reads the waiting worker's
%% heap_size, total_heap_size and garbage_collection_info heap_size,
%% old_heap_size and recent_size after each collection.
%%
%% External identities are built from hand-written external term format for a
%% node that is not connected: NEW_PID_EXT, V4_PORT_EXT and NEWER_REFERENCE_EXT
%% with one to five ids.
-module(gc_heap_object_sizes).
-export([run/0, worker/2]).

-define(N, 40).
-define(NODE, <<119, 9, "peer@host">>).

run() ->
    [measure(K) || K <- [tuple, float, bignum, heap_bin, refc_bin, flatmap,
                         local_fun, local_ref, sub_bin, ext_pid, ext_port,
                         ext_ref1, ext_ref2, ext_ref3, ext_ref4, ext_ref5]].

measure(Kind) ->
    Pid = spawn(?MODULE, worker, [self(), Kind]),
    Major = step(Pid),
    Minor = step(Pid),
    Pid ! next,
    {Kind, Major, Minor}.

step(Pid) ->
    receive {Pid, collected} -> ok after 30000 -> exit(timeout) end,
    [{heap_size, H}, {total_heap_size, T}, {garbage_collection_info, G}] =
        process_info(Pid, [heap_size, total_heap_size, garbage_collection_info]),
    Pid ! next,
    {H, T, [proplists:get_value(K, G) || K <- [heap_size, old_heap_size, recent_size]]}.

%% A full sweep keeps every term on the young heap as mature data; the minor
%% collection after it promotes them to the old heap.
worker(Parent, Kind) ->
    Terms = [term(Kind, I) || I <- lists:seq(1, ?N)],
    erlang:garbage_collect(),
    Parent ! {self(), collected},
    receive next -> ok end,
    erlang:garbage_collect(self(), [{type, minor}]),
    Parent ! {self(), collected},
    receive next -> ok end,
    receive next -> length(Terms) end.

term(tuple, I) -> {I};
term(float, I) -> I * 1.5;
term(bignum, I) -> I + (1 bsl 70);
term(heap_bin, I) -> <<I:64, I:64>>;
term(refc_bin, I) -> binary:copy(<<I:8>>, 100);
term(flatmap, I) -> #{a => I, b => I};
term(local_fun, I) -> fun() -> I end;
term(local_ref, _) -> make_ref();
term(sub_bin, I) -> binary:part(binary:copy(<<I:8>>, 200), 1, 150);
term(ext_pid, I) -> binary_to_term(<<131, 88, ?NODE/binary, I:32, 0:32, 7:32>>);
term(ext_port, I) -> binary_to_term(<<131, 120, ?NODE/binary, I:64, 7:32>>);
term(ext_ref1, I) -> ext_ref([I]);
term(ext_ref2, I) -> ext_ref([I, 2]);
term(ext_ref3, I) -> ext_ref([I, 2, 3]);
term(ext_ref4, I) -> ext_ref([I, 2, 3, 4]);
term(ext_ref5, I) -> ext_ref([I, 2, 3, 4, 5]).

ext_ref(Ids) ->
    binary_to_term(<<131, 90, (length(Ids)):16, ?NODE/binary, 7:32,
                     << <<Id:32>> || Id <- Ids >>/binary>>).
