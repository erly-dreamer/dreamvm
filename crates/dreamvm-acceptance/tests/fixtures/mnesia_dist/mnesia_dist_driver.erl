%% mnesia_dist_driver: the 2-node distributed-mnesia + spawn_request differential
%% driver. Each entry point takes simple args (atoms supplied via `cluster rpc
%% --arg`) and returns a printable term the harness substring-matches against the
%% OTP oracle. All complex term shapes (the `create_table` option lists, records)
%% live here in Erlang so the `cluster rpc` simple-arg surface (atoms/ints/
%% strings) is sufficient to drive the sequence.
%%
%% Compiled at test time by the pinned mise erlc into a temp ebin that is added
%% to each daemon's code path (the test self-skips if the toolchain is absent).
%%
%% Two surfaces:
%%
%%   * The irreducible spawn_request primitive (`sr_default` / `sr_customtag`):
%%     the OTP `erpc:multicall` -> `spawn_request(.., [{reply,error_only},
%%     {reply_tag,T},{monitor,[{tag,T}]}])` shape that distributed mnesia's
%%     `mnesia_monitor:negotiate_protocol/1` is built on. This is the narrowest
%%     reproduction of the cluster-form blocker.
%%
%%   * The full 2-node mnesia sequence (`start` / `join` / replicated tables /
%%     cross-node transactions / dirty ops / disc_copies).
%%
%% OTP source authority:
%%   lib/kernel/src/erpc.erl       mcall_send_request/5 (the {reply_tag,T} +
%%                                 {monitor,[{tag,T}]} spawn_request shape)
%%   lib/kernel/src/rpc.erl:878    multicall/5 -> erpc:multicall/5
%%   lib/mnesia/src/mnesia_monitor.erl:150  negotiate_protocol_impl/2 ->
%%                                 multicall/2 -> rpc:multicall/4
%%   lib/mnesia/src/mnesia_controller.erl:494  connect_nodes2/3 (change_config)
-module(mnesia_dist_driver).
-export([
    %% spawn_request primitive (cluster-form blocker, irreducible)
    sr_default/1, sr_customtag/1, erpc_multicall/1, rpc_multicall/1,
    %% mnesia 2-node sequence
    start/0, join/1, running_nodes/0,
    make_ram/1, make_disc_pair/2, schema_to_disc/0,
    twrite/3, tread/2, sync_twrite/3, dwrite/3, dread/2,
    wait_tables/1, tables/0, where_to_read/1, table_storage/2, stop/0,
    %% online schema-change replication + master-nodes + partition/heal
    make_local/0, add_copy/2, c_ram_nodes/0, cwrite/2, cread/1,
    set_master_all/2, set_master_tab/1, clear_master/0,
    disconnect/1, heal/1,
    %% multi-node fragmented table (mnesia_frag node_pool distribution)
    make_frag/2, frag_distribution/0, frag_write/0,
    frag_read_all/0, frag_sum/0, frag_write_one/2, frag_read_one/1,
    frag_placement/1
]).

-record(t, {k, v}).
-record(d, {k, v}).
-record(c, {k, v}).

%% --- spawn_request primitive -------------------------------------------------

%% Default-tagged spawn_request with {reply, error_only}: OTP sends NO success
%% spawn_reply; the result arrives as the monitor DOWN ({'DOWN', Ref, process,
%% Pid, normal}). OTP oracle: {down, Pid, normal}.
sr_default(Node) ->
    RID = spawn_request(Node, erlang, node, [], [{reply, error_only}, monitor]),
    receive
        {spawn_reply, RID, error, R} -> {spawn_reply_error, R};
        {'DOWN', RID, process, P, R} -> {down, P, R};
        Other -> {other, Other}
    after 5000 -> timeout
    end.

%% Custom-tagged spawn_request -- the exact erpc:multicall shape: {reply_tag, T}
%% renames the spawn_reply tag and {monitor, [{tag, T}]} renames the DOWN tag.
%% With {reply, error_only}, success -> custom-tagged DOWN {T, RID, process, Pid,
%% normal}. OTP oracle: {custom_down, Pid, normal}.
sr_customtag(Node) ->
    T = mytag,
    RID = spawn_request(Node, erlang, node, [],
                        [{reply, error_only}, {reply_tag, T}, {monitor, [{tag, T}]}]),
    receive
        {T, RID, error, R} -> {custom_spawn_reply_error, R};
        {T, RID, process, P, R} -> {custom_down, P, R};
        {'DOWN', RID, process, P, R} -> {wrong_default_down, P, R};
        {spawn_reply, RID, S, R} -> {wrong_default_reply, S, R};
        Other -> {other, Other}
    after 5000 -> timeout
    end.

%% The library primitive mnesia is built on. OTP oracle: [{ok, Node}].
erpc_multicall(Node) ->
    erpc:multicall([Node], erlang, node, []).

%% rpc:multicall -> erpc:multicall. OTP oracle: {[Node], []}.
rpc_multicall(Node) ->
    {R, Bad} = rpc:multicall([Node], erlang, node, []),
    {R, Bad}.

%% --- mnesia 2-node sequence --------------------------------------------------

start() ->
    application:set_env(mnesia, dir, mnesia_dir()),
    case mnesia:start() of
        ok -> ok;
        {error, {already_started, mnesia}} -> ok;
        Other -> {start_error, Other}
    end.

%% A per-node schema dir under MNESIA_DIST_BASE (set by the harness to a
%% throwaway tempdir), keyed on the node name so the two daemons never share a
%% schema. Falls back to /tmp when the base is unset (manual invocation).
mnesia_dir() ->
    Base = case os:getenv("MNESIA_DIST_BASE") of
               false -> "/tmp";
               B -> B
           end,
    [NamePart | _] = string:split(atom_to_list(node()), "@"),
    filename:join(Base, "mnesia_" ++ NamePart).

join(Node) when is_atom(Node) ->
    case mnesia:change_config(extra_db_nodes, [Node]) of
        {ok, Ns} -> {ok, lists:sort(Ns)};
        Err -> Err
    end.

running_nodes() ->
    lists:sort(mnesia:system_info(running_db_nodes)).

make_ram(both) ->
    create(t, record_info(fields, t), {ram_copies, lists:sort([node() | nodes()])}).

schema_to_disc() ->
    case mnesia:change_table_copy_type(schema, node(), disc_copies) of
        {atomic, ok} -> ok;
        {aborted, {already_exists, schema, _, disc_copies}} -> already_disc;
        Other -> Other
    end.

make_disc_pair(N1, N2) when is_atom(N1), is_atom(N2) ->
    create(d, record_info(fields, d), {disc_copies, [N1, N2]}).

create(Tab, Fields, StorageOpt) ->
    case mnesia:create_table(Tab, [{attributes, Fields}, StorageOpt]) of
        {atomic, ok} -> ok;
        {aborted, {already_exists, Tab}} -> already_exists;
        Other -> Other
    end.

twrite(Tab, K, V) ->
    Fun = fun() -> mnesia:write(Tab, mkrec(Tab, K, V), write) end,
    case mnesia:transaction(Fun) of {atomic, ok} -> ok; E -> E end.

sync_twrite(Tab, K, V) ->
    Fun = fun() -> mnesia:write(Tab, mkrec(Tab, K, V), write) end,
    case mnesia:sync_transaction(Fun) of {atomic, ok} -> ok; E -> E end.

tread(Tab, K) ->
    Fun = fun() -> mnesia:read(Tab, K) end,
    case mnesia:transaction(Fun) of
        {atomic, [Rec]} -> {ok, element(3, Rec)};
        {atomic, []} -> not_found;
        E -> E
    end.

dwrite(Tab, K, V) -> mnesia:dirty_write(Tab, mkrec(Tab, K, V)).

dread(Tab, K) ->
    case mnesia:dirty_read(Tab, K) of
        [Rec] -> {ok, element(3, Rec)};
        [] -> not_found
    end.

mkrec(t, K, V) -> #t{k = K, v = V};
mkrec(d, K, V) -> #d{k = K, v = V};
mkrec(c, K, V) -> #c{k = K, v = V}.

%% --- online schema-change replication: create-here-then-add_table_copy -------
%%
%% The create-time placement path (`make_ram(both)`) replicates by listing both
%% nodes in the storage option at create time. This is the OTHER replication
%% path: create the table on THIS node only, then `add_table_copy/3` materialises
%% a second copy on a peer that is already in the cluster -- mnesia's online
%% schema-change op (it copies the existing rows + keeps the new copy in sync).

%% Create `c` as ram_copies on THIS node only (single-node placement). OTP:
%% {atomic, ok} -> ok; idempotent re-create -> already_exists.
make_local() ->
    case mnesia:create_table(c, [{attributes, record_info(fields, c)}, {ram_copies, [node()]}]) of
        {atomic, ok} -> ok;
        {aborted, {already_exists, c}} -> already_exists;
        Other -> Other
    end.

%% Add a ram_copies copy of `c` to Node (the online replication op). OTP:
%% {atomic, ok} -> ok; a copy that already exists -> {aborted, {already_exists,
%% c, Node}} -> already_exists.
add_copy(Node, Storage) when is_atom(Node), is_atom(Storage) ->
    case mnesia:add_table_copy(c, Node, Storage) of
        {atomic, ok} -> ok;
        {aborted, {already_exists, c, Node}} -> already_exists;
        Other -> Other
    end.

%% The sorted ram_copies residency of `c` -- before add it is [ThisNode], after
%% add it is both nodes. OTP renders the node-name atoms.
c_ram_nodes() -> lists:sort(mnesia:table_info(c, ram_copies)).

cwrite(K, V) ->
    Fun = fun() -> mnesia:write(c, mkrec(c, K, V), write) end,
    case mnesia:transaction(Fun) of {atomic, ok} -> ok; E -> E end.

cread(K) ->
    Fun = fun() -> mnesia:read(c, K) end,
    case mnesia:transaction(Fun) of
        {atomic, [Rec]} -> {ok, element(3, Rec)};
        {atomic, []} -> not_found;
        E -> E
    end.

%% --- master-nodes: conflict-resolution policy for the partition/merge path ---
%%
%% `set_master_nodes` records which copy wins when mnesia detects a table loaded
%% on diverged nodes after a partition (the release-handler / forced-load shape).
%% Each form returns the bare atom `ok` on OTP.

set_master_all(N1, N2) when is_atom(N1), is_atom(N2) ->
    mnesia:set_master_nodes([N1, N2]).

set_master_tab(Node) when is_atom(Node) ->
    mnesia:set_master_nodes(c, [Node]).

clear_master() ->
    mnesia:set_master_nodes([]).

%% --- partition + heal --------------------------------------------------------
%%
%% A net split (`erlang:disconnect_node/1` -> true) drops the peer from each
%% node's mnesia `running_db_nodes` (the partition is observed). A bare net
%% reconnect does NOT remerge mnesia -- the documented bring-up/remerge path is
%% `change_config(extra_db_nodes, [Peer])`, which reconnects the dist link AND
%% re-establishes the mnesia db_node membership so `running_db_nodes` reconverges
%% to both nodes. OTP: disconnect -> true; heal -> {ok, [Peer]}.

disconnect(Node) when is_atom(Node) -> erlang:disconnect_node(Node).

heal(Node) when is_atom(Node) ->
    case mnesia:change_config(extra_db_nodes, [Node]) of
        {ok, Ns} -> {ok, lists:sort(Ns)};
        Err -> Err
    end.

%% A generous load budget: a healthy replica loads in ms, but under
%% full-workspace parallel load (a dozen sibling daemons starving the
%% schedulers) the replica's table load can lag. A larger budget costs nothing
%% on an idle box and only changes how long we wait, not the result -- OTP
%% returns `ok` here too. A genuinely unloadable table still surfaces
%% `{timeout, [_]}` and fails the caller's `ok` assertion.
wait_tables(ram) -> mnesia:wait_for_tables([t], 60000);
wait_tables(disc) -> mnesia:wait_for_tables([d], 60000);
wait_tables(c) -> mnesia:wait_for_tables([c], 60000);
wait_tables(all) -> mnesia:wait_for_tables([t, d], 60000).

tables() -> lists:sort(mnesia:system_info(tables)).

where_to_read(Tab) -> mnesia:table_info(Tab, where_to_read).

table_storage(Tab, Node) ->
    Ram = mnesia:table_info(Tab, ram_copies),
    Disc = mnesia:table_info(Tab, disc_copies),
    case {lists:member(Node, Ram), lists:member(Node, Disc)} of
        {true, _} -> ram_copies;
        {_, true} -> disc_copies;
        _ -> none
    end.

stop() -> mnesia:stop().

%% --- multi-node fragmented table (mnesia_frag node_pool distribution) --------
%%
%% mnesia_frag spreads a fragmented table's N physical fragments across a
%% `node_pool` of real nodes. With `n_fragments = 4`, `node_pool = [N1, N2]` and
%% `n_ram_copies = 1`, each fragment's single ram copy is placed round-robin
%% across the pool, so the 4 fragments distribute 2-per-node. Every probe below
%% runs the real `mnesia_frag` activity-access-module over the (now 2-node) DREAM
%% substrate; a divergence routes into the dist / add_table_copy / replicated-ETS
%% layer, never `mnesia_frag.beam`. Results are node-name-PORTABLE (counts +
%% cross-node values, not embedded node atoms) so the recorded OTP oracle holds
%% regardless of the concrete node names.

%% Run a fun through the mnesia_frag activity-access-module (the frag router).
fragtx(F) -> mnesia:activity(transaction, F, [], mnesia_frag).

%% Create `ftab` fragmented across the node_pool [N1, N2], 1 ram copy per
%% fragment. OTP: {atomic, ok} -> ok; idempotent re-create -> already_exists.
make_frag(N1, N2) when is_atom(N1), is_atom(N2) ->
    case mnesia:create_table(ftab, [{attributes, [k, v]},
            {frag_properties, [{n_fragments, 4}, {node_pool, [N1, N2]},
                               {n_ram_copies, 1}]}]) of
        {atomic, ok} -> ok;
        {aborted, {already_exists, ftab}} -> already_exists;
        Other -> Other
    end.

%% The per-node fragment-replica distribution (inside a frag activity). Returns
%% the sorted {Node, Count} list, filtered to nodes that actually hold a copy.
frag_dist() ->
    D = fragtx(fun() -> mnesia:table_info(ftab, frag_dist) end),
    lists:sort([{N, C} || {N, C} <- D, is_atom(N), C > 0]).

%% Summarise the multi-node distribution as a clean ATOM so the harness
%% substring-matches an atom (not a Debug-rendered integer). `balanced_across_2`
%% iff BOTH pool nodes hold a fragment copy AND the 4 fragments split evenly
%% (2 per node). Any other shape returns a diagnostic tuple that fails the match.
%% OTP with node_pool [N1, N2], n_fragments 4, n_ram_copies 1: balanced_across_2.
frag_distribution() ->
    Dist = frag_dist(),
    Counts = lists:sort([C || {_N, C} <- Dist]),
    case {length(Dist), Counts} of
        {2, [2, 2]} -> balanced_across_2;
        _ -> {unbalanced, Dist}
    end.

%% Write 1..20 through the frag router. OTP: ok.
frag_write() ->
    fragtx(fun() -> [mnesia:write({ftab, K, K * 10}) || K <- lists:seq(1, 20)], ok end).

%% Read every key back through the frag router. Run on the PEER node this proves
%% a cross-node frag read reaches every fragment wherever it physically lives.
%% OTP: the 20 {ftab, K, K*10} records, sorted.
frag_read_all() ->
    lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ftab, K) || K <- lists:seq(1, 20)]) end)).

%% Node-name-portable scalar proof that a cross-node frag read sees every record:
%% sum of the values. OTP: sum(K*10, K<-1..20) = 2100.
frag_sum() ->
    fragtx(fun() -> mnesia:foldl(fun({ftab, _, V}, A) -> A + V end, 0, ftab) end).

%% Write one key/value through the frag router (run on the peer to prove a write
%% routes cross-node into the correct fragment). OTP: ok.
frag_write_one(K, V) ->
    fragtx(fun() -> mnesia:write({ftab, K, V}) end),
    ok.

%% Read one key's value through the frag router. OTP: {ok, V} | not_found.
frag_read_one(K) ->
    case fragtx(fun() -> mnesia:read(ftab, K) end) of
        [{ftab, K, V}] -> {ok, V};
        [] -> not_found
    end.

%% Does the fragment a key HASHES to equal the fragment it physically lives in?
%% The hash is node-independent bytecode, so this must hold from EITHER node even
%% though the fragment tables live on different nodes (the dirty_read reaches the
%% remote copy). OTP: {match, FragNumber}.
frag_placement(K) ->
    HS = element(5, mnesia:table_info(ftab, frag_hash)),
    Predicted = mnesia_frag_hash:key_to_frag_number(HS, K),
    FragName = fun(1) -> ftab;
                  (N) -> list_to_atom("ftab_frag" ++ integer_to_list(N)) end,
    Actual = [N || N <- lists:seq(1, 4), mnesia:dirty_read({FragName(N), K}) =/= []],
    case Actual of
        [Predicted] -> {match, Predicted};
        _ -> {mismatch, Predicted, Actual}
    end.
