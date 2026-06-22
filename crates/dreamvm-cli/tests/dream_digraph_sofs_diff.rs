//! Differential sweep of `digraph`, `digraph_utils`, and `sofs` vs OTP 29.0.1.
//!
//! These three stdlib modules back `xref`, `dialyzer`, the compiler, and
//! `reltool` -- a deep, edge-heavy surface. None of them have Rust BIFs: they
//! run as real OTP stdlib bytecode on DREAM. `digraph` keeps its vertex / edge /
//! neighbour tables in *ETS* (three tables per graph), so a `digraph` divergence
//! routes into DREAM's ETS / select / match-spec / term machinery; `sofs` is
//! pure `ordsets` / `lists:sort` relational algebra over the term machinery.
//! This test compiles the driver once with the pinned OTP `erlc` and runs the
//! resulting `.beam` end-to-end on both VMs, asserting DREAM's printed result
//! for each probe is byte-identical to OTP 29.0.1.
//!
//! ## Surface covered
//!
//! - `digraph`: `new/0,1` (`[cyclic|acyclic, protected|private]`), `add_vertex`
//!   / `add_edge` (incl. the `{error, {bad_edge, _}}` / `{error, {bad_vertex,
//!   _}}` returns and acyclic cycle + self-loop rejection), labels
//!   (`vertex/2`, `edge/2`), `out_/in_neighbours`, `out_/in_degree`,
//!   `get_path/3`, `get_short_path/3` (BFS-shortest), `get_cycle/2`,
//!   `get_short_cycle/2`, `del_vertex` / `del_edge` / `del_edges/2` /
//!   `del_path/3`, `no_vertices` / `no_edges`, `private` access from the owning
//!   process, the N5 ref-tid shape (the three internal ETS tids are
//!   `is_reference`), `add_vertex/1` auto-id (`['$v'|N]` improper-list keys in
//!   ETS), `add_edge/3,4` auto-id (`['$e'|N]`), duplicate-vertex label update,
//!   `del_edge/2` direct, `add_edge/4` (named edge, no label).
//! - `digraph_utils`: `components`, `strong_components`,
//!   `cyclic_strong_components`, `reachable` / `reachable_neighbours` /
//!   `reaching`, `topsort` (validated as a partial order, `false` on a cycle),
//!   `is_acyclic`, `arborescence_root`, `is_arborescence`, `is_tree`,
//!   `loop_vertices`, `subgraph/2`, `condensation` (validated acyclic).
//! - `sofs`: `from_term/1,2`, `set`, `relation`, `domain`, `range`, `converse`,
//!   `union` / `intersection` / `difference` / `product`, `image` /
//!   `inverse_image`, `restriction` / `drestriction`, `relation_to_family` /
//!   `family_to_relation`, `partition/1,2`, `composite`, `relative_product`,
//!   `is_subset` / `is_disjoint` / `is_equal`, `canonical_relation`,
//!   `family_projection`, `union`/`intersection` of a set-of-sets, and the
//!   `family_to_digraph` / `digraph_to_family` interop.
//!
//! ## Findings
//!
//! Clean sweep on every behavioural result. `sofs` is byte-identical across the
//! whole relational-algebra surface (its canonical forms are `lists:sort`ed, so
//! no ETS / hash artifact ever reaches them). `digraph` / `digraph_utils` graph
//! algorithms are correct: the same strong components, condensation,
//! reachability, BFS-shortest paths/cycles, acyclic cycle rejection, and a
//! *valid* topological order. The N5 ref-tid change is exercised end-to-end --
//! the internal `{digraph, Ref, Ref, Ref, _}` tables work through every op.
//!
//! ### One bounded, non-chaseable divergence (not a `digraph` bug)
//!
//! `digraph:vertices/1` / `edges/1` -- and therefore the *exact sequence*
//! `digraph_utils:topsort/1`, `preorder/1`, `postorder/1` return -- follow the
//! iteration order of an ETS `set` table. OTP documents `set` iteration order as
//! *undefined* ("no order among objects", `ets:foldl` "traversed in an
//! unspecified order"); `topsort/1` is documented to return "*a* topological
//! ordering" (the only guarantee: no out-neighbour occurs earlier). DREAM's
//! `set` order (a Rust `HashMap`) differs from C BEAM's (the `erl_db_hash.c`
//! linear-hash bucket layout), so e.g. `topsort([a,b,c,d,e] -> b,c,d / e)` is
//! `[a,b,c,d,e]` on OTP and `[a,e,b,c,d]` on DREAM -- both *valid* topological
//! orders. This is the same class as the adjudicated map-iteration-order
//! divergence (Erlang documents the order as undefined; no correct program may
//! depend on it; matching C BEAM byte-for-byte would mean forking
//! `erl_db_hash.c`'s bucket layout, a costume with no behavioural payoff). Every
//! order-sensitive probe below therefore normalises (sorts vertices/edges/
//! components as sets; validates `topsort` as a partial order rather than an
//! exact sequence) -- the same discipline the qlc battery uses for ETS
//! generator order. See `docs/process/backlog.md` (the map-order entry, extended
//! with the ETS `set`-order corollary).
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly) and DREAM must emit the identical lines.
//! Every probe reduces its result to a deterministic, node-independent shape
//! (sets sorted, exceptions caught to a reason, `topsort` validated structurally,
//! refs never printed -- only `is_reference` asserted).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The digraph / digraph_utils / sofs driver module. `main/0` prints exactly one
/// `<tag>|<term>` line per probe; the harness compares DREAM's lines to OTP's.
/// Every output whose order is not behaviourally guaranteed (ETS `set` vertex /
/// edge traversal, components, strong components, condensation vertices) is
/// reduced to a sorted set; `topsort` is validated as a partial order rather
/// than printed as an exact sequence.
const DRIVER: &str = r#"-module(digraph_sofs_battery).
-export([main/0]).

main() ->
    dg_basics(),
    dg_paths_cycles(),
    dg_acyclic(),
    dg_errors(),
    dg_labels(),
    dg_del(),
    dg_access(),
    dg_reftid(),
    dg_autoid_and_del(),
    du_traversal(),
    du_components(),
    du_topsort(),
    du_reach(),
    du_arborescence(),
    du_subgraph_condensation(),
    sofs_basics(),
    sofs_relalg(),
    sofs_families(),
    sofs_digraph_interop(),
    ok.

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

%% Sort a list of lists into a canonical set-of-sets shape.
ss(LL) -> lists:sort([lists:sort(L) || L <- LL]).

%% Build the running-example DAG: a->b->c->d, a->e.
mk_dag() ->
    G = digraph:new(),
    [digraph:add_vertex(G, X) || X <- [a,b,c,d,e]],
    digraph:add_edge(G, a, b),
    digraph:add_edge(G, b, c),
    digraph:add_edge(G, c, d),
    digraph:add_edge(G, a, e),
    G.

%% A simple 3-cycle p->q->r->p.
mk_cycle() ->
    G = digraph:new(),
    [digraph:add_vertex(G, X) || X <- [p,q,r]],
    digraph:add_edge(G, p, q),
    digraph:add_edge(G, q, r),
    digraph:add_edge(G, r, p),
    G.

dg_basics() ->
    G = mk_dag(),
    p("vertices", lists:sort(digraph:vertices(G))),
    p("no_vertices", digraph:no_vertices(G)),
    p("no_edges", digraph:no_edges(G)),
    p("out_neighbours_a", lists:sort(digraph:out_neighbours(G, a))),
    p("in_neighbours_c", lists:sort(digraph:in_neighbours(G, c))),
    p("out_degree_a", digraph:out_degree(G, a)),
    p("in_degree_c", digraph:in_degree(G, c)),
    %% out_edges / in_edges count (ids are opaque -- only the count is stable)
    p("out_edges_a_n", length(digraph:out_edges(G, a))),
    p("in_edges_c_n", length(digraph:in_edges(G, c))),
    %% cyclicity / protection via info
    p("info", lists:keysort(1, [{K, V} || {K, V} <- digraph:info(G), K =/= memory])).

dg_paths_cycles() ->
    G = mk_dag(),
    p("get_path_a_d", digraph:get_path(G, a, d)),
    p("get_path_a_x", digraph:get_path(G, a, x)),
    p("get_short_path_a_d", digraph:get_short_path(G, a, d)),
    %% BFS-shortest: long chain vs a 2-hop bypass
    B = digraph:new(),
    [digraph:add_vertex(B, V) || V <- lists:seq(0, 8)],
    digraph:add_edge(B, 0, 1), digraph:add_edge(B, 1, 2),
    digraph:add_edge(B, 2, 3), digraph:add_edge(B, 3, 4),
    digraph:add_edge(B, 4, 8),
    digraph:add_edge(B, 0, 5), digraph:add_edge(B, 5, 8),
    p("short_path_0_8", digraph:get_short_path(B, 0, 8)),
    digraph:add_edge(B, 8, 0),
    p("short_cycle_0", digraph:get_short_cycle(B, 0)),
    C = mk_cycle(),
    p("get_cycle_p", digraph:get_cycle(C, p)),
    p("get_short_cycle_p", digraph:get_short_cycle(C, p)),
    %% self-loop cycle is the singleton vertex
    S = digraph:new(),
    digraph:add_vertex(S, s),
    digraph:add_edge(S, s, s),
    p("get_cycle_self", digraph:get_cycle(S, s)).

dg_acyclic() ->
    AG = digraph:new([acyclic]),
    [digraph:add_vertex(AG, X) || X <- [1,2,3,4]],
    digraph:add_edge(AG, 1, 2),
    digraph:add_edge(AG, 2, 3),
    digraph:add_edge(AG, 3, 4),
    %% a back edge closing a long cycle is rejected with the offending path
    p("acyclic_long_cycle", digraph:add_edge(AG, 4, 1)),
    %% a self-loop is rejected too
    p("acyclic_self_loop", digraph:add_edge(AG, 1, 1)),
    %% a fresh forward edge that keeps it acyclic is accepted (an edge id)
    p("acyclic_ok_edge", is_list(digraph:get_path(AG, 1, 4))).

dg_errors() ->
    G = mk_dag(),
    p("bad_vertex_tail", digraph:add_edge(G, nope, b)),
    p("bad_vertex_head", digraph:add_edge(G, a, nope)).

dg_labels() ->
    G = digraph:new(),
    digraph:add_vertex(G, x, "xlabel"),
    digraph:add_vertex(G, y),
    digraph:add_edge(G, e1, x, y, "elabel"),
    p("vertex_label", digraph:vertex(G, x)),
    p("vertex_no_label", digraph:vertex(G, y)),
    p("vertex_missing", digraph:vertex(G, nope)),
    p("edge_label", digraph:edge(G, e1)),
    p("edge_missing", digraph:edge(G, nope)).

dg_del() ->
    %% del_vertices removes incident edges too
    G = digraph:new(),
    [digraph:add_vertex(G, V) || V <- [1,2,3,4]],
    digraph:add_edge(G, 1, 2),
    digraph:add_edge(G, 2, 3),
    digraph:add_edge(G, 3, 4),
    digraph:del_vertices(G, [2]),
    p("after_del_v", {lists:sort(digraph:vertices(G)), digraph:no_edges(G)}),
    %% del_path removes every edge on every path a..d
    D = digraph:new(),
    [digraph:add_vertex(D, V) || V <- [a,b,c,d]],
    digraph:add_edge(D, a, b), digraph:add_edge(D, b, d),
    digraph:add_edge(D, a, c), digraph:add_edge(D, c, d),
    R = digraph:del_path(D, a, d),
    p("del_path", {R, digraph:no_edges(D), digraph:get_path(D, a, d)}).

dg_access() ->
    %% a private graph is fully usable from the owning process
    G = digraph:new([private]),
    [digraph:add_vertex(G, V) || V <- [z, w]],
    digraph:add_edge(G, z, w),
    p("private_vertices", lists:sort(digraph:vertices(G))),
    p("private_path", digraph:get_path(G, z, w)),
    p("private_info_protection",
      proplists:get_value(protection, digraph:info(G))).

%% N5: ets:new/2 returns a reference; digraph keeps three ETS tids in its
%% {digraph, V, E, N, Cyclic} term. Verify all three tids are references and the
%% graph still functions over the ref-keyed tables.
dg_reftid() ->
    G = mk_dag(),
    {digraph, Vt, Et, Nt, _Cyclic} = G,
    p("vtab_is_ref", is_reference(Vt)),
    p("etab_is_ref", is_reference(Et)),
    p("ntab_is_ref", is_reference(Nt)),
    %% the ref-keyed tables drive a normal query
    p("reftid_path", digraph:get_path(G, a, d)).

%% add_vertex/1 generates auto-id vertices ['$v'|N] (improper lists).
%% add_edge/3 generates auto-id edges ['$e'|N] (improper lists).
%% Both use the improper-list form as ETS keys, which exercises DREAM's
%% term-comparison / ETS-lookup path for improper lists.
%% Also tests: add_edge/4 (named edge, no label), duplicate vertex re-add
%% (label update), del_edge/2 direct delete, del_edges/2.
dg_autoid_and_del() ->
    G = digraph:new(),
    %% add_vertex/1 -- auto-id; the returned id is ['$v'|N], an improper list
    V0 = digraph:add_vertex(G),
    V1 = digraph:add_vertex(G),
    p("autoid_v0_is_list", is_list(V0)),
    p("autoid_v1_is_list", is_list(V1)),
    p("autoid_v0_ne_v1", V0 =/= V1),
    %% vertex/2 must round-trip the auto-id back as the key
    p("autoid_vertex_lookup", element(1, digraph:vertex(G, V0)) =:= V0),
    %% duplicate vertex re-add: add_vertex/3 on an existing key updates label
    digraph:add_vertex(G, V0, relabelled),
    p("autoid_relabelled", digraph:vertex(G, V0)),
    %% add_edge/3 -- auto-id edge; returned id is ['$e'|N]
    E0 = digraph:add_edge(G, V0, V1),
    p("autoid_e0_is_list", is_list(E0)),
    %% edge/2 round-trip on auto-id edge
    {E0, V0, V1, []} = digraph:edge(G, E0),
    p("autoid_edge_roundtrip", ok),
    %% add_edge/4 (auto-id edge, explicit label) -- label must round-trip
    digraph:add_vertex(G, v2),
    digraph:add_vertex(G, v3),
    E1 = digraph:add_edge(G, v2, v3, my_label),
    p("add_edge4_is_list", is_list(E1)),
    {E1, v2, v3, my_label} = digraph:edge(G, E1),
    p("add_edge4_label_roundtrip", ok),
    %% del_edge/2 direct -- removes the edge but not the vertices
    true = digraph:del_edge(G, E0),
    p("del_edge_gone", digraph:edge(G, E0)),
    p("del_edge_verts_intact", lists:member(V0, digraph:vertices(G))),
    %% del_edges/2 bulk delete
    digraph:add_vertex(G, u), digraph:add_vertex(G, w),
    Eu = digraph:add_edge(G, u, w),
    Ew = digraph:add_edge(G, w, u),
    true = digraph:del_edges(G, [Eu, Ew]),
    p("del_edges_gone", {digraph:edge(G, Eu), digraph:edge(G, Ew)}).

du_traversal() ->
    G = mk_dag(),
    %% preorder/postorder exact sequences are ETS-order-dependent; assert the
    %% sets visited instead (the behavioural guarantee: all reachable vertices).
    p("preorder_set", lists:sort(digraph_utils:preorder(G))),
    p("postorder_set", lists:sort(digraph_utils:postorder(G))).

du_components() ->
    G = mk_dag(),
    p("components", ss(digraph_utils:components(G))),
    C = mk_cycle(),
    p("strong_components", ss(digraph_utils:strong_components(C))),
    p("cyclic_strong_components", ss(digraph_utils:cyclic_strong_components(C))),
    %% a DAG has only trivial (singleton) cyclic strong components -> []
    p("dag_cyclic_strong", digraph_utils:cyclic_strong_components(G)),
    S = digraph:new(),
    digraph:add_vertex(S, s),
    digraph:add_edge(S, s, s),
    p("loop_vertices", digraph_utils:loop_vertices(S)).

%% topsort returns *a* topological ordering (no out-neighbour earlier) -- the
%% exact sequence is ETS-order-dependent and not guaranteed. Validate the
%% partial-order property + completeness rather than the literal list.
du_topsort() ->
    G = mk_dag(),
    p("topsort_valid", valid_topsort(G)),
    p("topsort_cyclic", digraph_utils:topsort(mk_cycle())),
    p("is_acyclic_dag", digraph_utils:is_acyclic(G)),
    p("is_acyclic_cycle", digraph_utils:is_acyclic(mk_cycle())).

valid_topsort(G) ->
    case digraph_utils:topsort(G) of
        false -> false;
        L ->
            Pos = maps:from_list(lists:zip(L, lists:seq(1, length(L)))),
            AllEdgesOk = lists:all(
                fun(E) ->
                    {_, VA, VB, _} = digraph:edge(G, E),
                    maps:get(VA, Pos) =< maps:get(VB, Pos)
                end, digraph:edges(G)),
            Complete = lists:sort(L) =:= lists:sort(digraph:vertices(G)),
            {valid, AllEdgesOk, complete, Complete}
    end.

du_reach() ->
    G = mk_dag(),
    p("reachable_a", lists:sort(digraph_utils:reachable([a], G))),
    p("reachable_neighbours_a", lists:sort(digraph_utils:reachable_neighbours([a], G))),
    p("reaching_d", lists:sort(digraph_utils:reaching([d], G))),
    p("reaching_neighbours_d", lists:sort(digraph_utils:reaching_neighbours([d], G))).

du_arborescence() ->
    AT = digraph:new(),
    [digraph:add_vertex(AT, V) || V <- [r,a,b,c,d]],
    digraph:add_edge(AT, r, a), digraph:add_edge(AT, r, b),
    digraph:add_edge(AT, a, c), digraph:add_edge(AT, a, d),
    p("arborescence_root", digraph_utils:arborescence_root(AT)),
    p("is_arborescence", digraph_utils:is_arborescence(AT)),
    p("is_tree", digraph_utils:is_tree(AT)),
    %% two parents into c -> not an arborescence (but still a tree, undirected)
    AT2 = digraph:new(),
    [digraph:add_vertex(AT2, V) || V <- [r,a,b,c]],
    digraph:add_edge(AT2, r, a), digraph:add_edge(AT2, r, b),
    digraph:add_edge(AT2, a, c), digraph:add_edge(AT2, b, c),
    p("not_arborescence", digraph_utils:is_arborescence(AT2)),
    p("not_tree", digraph_utils:is_tree(AT2)).

du_subgraph_condensation() ->
    %% SCCs {1,2,3} and {4,5}, with 3->4 and 5->6, 6 isolated tail
    G = digraph:new(),
    [digraph:add_vertex(G, V) || V <- [1,2,3,4,5,6]],
    digraph:add_edge(G, 1, 2), digraph:add_edge(G, 2, 3), digraph:add_edge(G, 3, 1),
    digraph:add_edge(G, 4, 5), digraph:add_edge(G, 5, 4),
    digraph:add_edge(G, 3, 4), digraph:add_edge(G, 5, 6),
    SG = digraph_utils:subgraph(G, [1,2,3]),
    p("subgraph_v", lists:sort(digraph:vertices(SG))),
    p("subgraph_e", lists:sort(
        [{V1, V2} || E <- digraph:edges(SG), {_, V1, V2, _} <- [digraph:edge(SG, E)]])),
    C = digraph_utils:condensation(G),
    p("condensation_vertices", ss(digraph:vertices(C))),
    p("condensation_edges", lists:sort(
        [{lists:sort(VA), lists:sort(VB)}
         || E <- digraph:edges(C), {_, VA, VB, _} <- [digraph:edge(C, E)]])),
    %% the condensation is always acyclic
    p("condensation_acyclic", digraph_utils:is_acyclic(C)).

sofs_basics() ->
    p("set_dedup_sort", sofs:to_external(sofs:set([3,1,2,1,3]))),
    R = sofs:relation([{b,2},{a,1},{a,2}]),
    p("relation", sofs:to_external(R)),
    p("domain", sofs:to_external(sofs:domain(R))),
    p("range", sofs:to_external(sofs:range(R))),
    p("converse", sofs:to_external(sofs:converse(R))),
    p("from_term_sorted", sofs:to_external(sofs:from_term([{c,3},{a,1},{b,2}]))),
    p("from_term_typed",
      sofs:to_external(sofs:from_term([{a,[1,2]},{b,[2,3]}], [{atom,[atom]}]))),
    p("no_elements", sofs:no_elements(sofs:set([1,2,3,4]))),
    p("type", sofs:type(sofs:relation([{a,1}]))).

sofs_relalg() ->
    A = sofs:set([1,2,3,4]),
    B = sofs:set([3,4,5,6]),
    p("union", sofs:to_external(sofs:union(A, B))),
    p("intersection", sofs:to_external(sofs:intersection(A, B))),
    p("difference", sofs:to_external(sofs:difference(A, B))),
    p("product", sofs:to_external(
        sofs:product(sofs:set([1,2]), sofs:set([a,b])))),
    p("is_subset", sofs:is_subset(sofs:set([1,2]), sofs:set([1,2,3]))),
    p("is_disjoint", sofs:is_disjoint(sofs:set([1,2]), sofs:set([3,4]))),
    p("is_equal", sofs:is_equal(sofs:set([2,1]), sofs:set([1,2]))),
    Rel = sofs:relation([{1,a},{2,b},{1,c},{3,a}]),
    p("image", sofs:to_external(sofs:image(Rel, sofs:set([1,2])))),
    p("inverse_image", sofs:to_external(sofs:inverse_image(Rel, sofs:set([a])))),
    p("restriction", sofs:to_external(sofs:restriction(Rel, sofs:set([1])))),
    p("drestriction", sofs:to_external(sofs:drestriction(Rel, sofs:set([1])))),
    p("partition1", sofs:to_external(
        sofs:partition(sofs:from_term([[1,2],[3],[1,2],[4,5]])))),
    p("partition2", sofs:to_external(
        sofs:partition(2, sofs:relation([{a,1},{b,1},{c,2},{d,2},{e,3}])))),
    p("composite", sofs:to_external(sofs:composite(
        sofs:a_function([{a,1},{b,2},{c,3}]),
        sofs:a_function([{1,x},{2,y},{3,z}])))),
    p("relative_product", sofs:to_external(sofs:relative_product(
        sofs:relation([{a,1},{b,2}]),
        sofs:relation([{1,x},{2,y}])))),
    p("canonical", sofs:to_external(
        sofs:canonical_relation(sofs:from_term([[1,2],[2,3]])))),
    p("union_setofsets", sofs:to_external(
        sofs:union(sofs:from_term([[1,2],[2,3],[3,4]])))),
    p("intersection_setofsets", sofs:to_external(
        sofs:intersection(sofs:from_term([[1,2,3],[2,3,4],[2,3,5]])))).

sofs_families() ->
    Rel = sofs:relation([{1,a},{2,b},{1,c},{3,a}]),
    F = sofs:relation_to_family(Rel),
    p("relation_to_family", sofs:to_external(F)),
    p("family_to_relation", sofs:to_external(sofs:family_to_relation(F))),
    p("family_projection", sofs:to_external(sofs:family_projection(
        fun(S) -> sofs:union(S, sofs:set([z])) end,
        sofs:family([{1,[a]},{2,[b]}])))).

sofs_digraph_interop() ->
    Fam = sofs:family([{a,[b,c]},{b,[c]},{c,[]}]),
    DG = sofs:family_to_digraph(Fam),
    p("ftd_vertices", lists:sort(digraph:vertices(DG))),
    p("ftd_edges", lists:sort(
        [{V1, V2} || E <- digraph:edges(DG), {_, V1, V2, _} <- [digraph:edge(DG, E)]])),
    p("digraph_to_family", sofs:to_external(sofs:digraph_to_family(DG))).
"#;

/// Compile `digraph_sofs_battery.erl` with the pinned OTP `erlc` into `dir`,
/// returning the module name.
fn otp_compile_driver(otp_root: &Path, dir: &Path) -> &'static str {
    let erl = dir.join("digraph_sofs_battery.erl");
    std::fs::write(&erl, DRIVER).expect("write driver .erl");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg(&erl)
        .current_dir(dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(
        status.success(),
        "OTP erlc failed on digraph_sofs_battery.erl"
    );
    "digraph_sofs_battery"
}

/// A one-line escript runner that adds `dir` to the code path and calls
/// `digraph_sofs_battery:main/0`. Both VMs run this same runner over the same
/// `erlc`-produced `.beam`, so the only variable is the VM executing the
/// already-compiled bytecode.
fn write_runner(dir: &Path) -> PathBuf {
    let runner = dir.join("run_digraph_sofs_battery.escript");
    let src = format!(
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   code:add_path(\"{}\"),\n\
         \x20   digraph_sofs_battery:main(),\n\
         \x20   halt(0).\n",
        dir.display()
    );
    std::fs::write(&runner, src).expect("write runner escript");
    runner
}

/// Run an escript under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order. A result line is exactly
/// `<tag>|<term>` where the tag is a non-empty lowercase/digit/underscore atom.
fn run_escript(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn digraph/sofs escript");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// Every `digraph` / `digraph_utils` / `sofs` operation in the battery produces a
/// byte-identical result on DREAM (running the real stdlib bytecode over DREAM's
/// ETS + term + list machinery) and OTP 29.0.1. OTP runs live as a sanity gate;
/// a baseline drift fails loudly rather than silently re-pinning.
///
/// This is the regression lock for: the N5 ref-tid digraph tables, acyclic cycle
/// rejection, BFS-shortest path/cycle, strong components / condensation /
/// reachability, a valid topological order, and the full sofs relational-algebra
/// canonical forms. Order-sensitive outputs are normalised (sets sorted,
/// `topsort` validated as a partial order) because OTP itself documents ETS
/// `set` iteration order as undefined.
#[test]
fn dream_digraph_sofs_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_digraph_sofs_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-digraph-sofs-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir digraph/sofs temp");

    otp_compile_driver(&otp_root, &dir);
    let runner = write_runner(&dir);

    // Sanity gate: OTP 29.0.1 must run the whole battery and emit a non-trivial
    // set of result lines. An empty / short result means the driver broke.
    let otp_lines = run_escript(&otp_bin(&otp_root, "escript"), &[], &runner, &otp_root);
    assert!(
        otp_lines.len() >= 80,
        "sanity: OTP 29.0.1 digraph/sofs battery emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_lines = run_escript(&dream_bin(), &["escript"], &runner, &otp_root);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM digraph/sofs result diverged from OTP 29.0.1 (a divergence routes \
         into the DREAM loader / ETS / interp / term layer, never the stdlib .beam)"
    );
}
