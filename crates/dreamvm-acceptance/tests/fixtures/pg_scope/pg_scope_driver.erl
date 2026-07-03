%% Cross-node, multi-scope `pg` differential driver.
%%
%% Run on a host node via `cluster rpc <host> pg_scope_driver <Fun> --arg ...`.
%% DREAM serves `pg` as the REAL OTP `pg.beam` bytecode (the native
%% `PgHostBifDispatch` substrate is deliberately unwired), so this driver
%% exercises the live path: every probe is a plain `pg:*` call into the loaded
%% `pg` module, and its reply is a term of atoms / ints only so the DREAM-host
%% and C-BEAM-host runs render byte-identically for a direct comparison.
%%
%% The headline property is per-scope cross-node convergence: a member joined
%% to group `g` in scope `alpha` on one node must appear in the OTHER node's
%% `pg:get_members(alpha, g)` -- observed over the real dist wire -- while a
%% member in a DIFFERENT scope `beta` stays isolated (it never leaks into
%% `alpha`, and vice versa). This is exactly the "per-scope host isolation --
%% cross-node multi-scope routing" behaviour, driven end to end on bytecode.
%%
%% Probes return `node(P)` for each member (a stable node-name atom), never the
%% pid itself, so the two hosts' renders match whenever membership converged to
%% the same node set.
%%
%% OTP references:
%%   - `pg:start_link/1` registers a per-scope `gen_server` under the scope
%%     atom; `pg.erl` init calls `net_kernel:monitor_nodes(true)` and broadcasts
%%     `discover` to already-connected nodes, replying to a peer's `discover`
%%     with its full `local_data` snapshot and broadcasting `update` deltas on
%%     local join/leave (`pg.erl` / `data_publisher.erl`). Each scope is an
%%     independent process -> per-scope isolation is structural.
%%   - `pg:get_members/2` returns the merged local + remote overlay
%%     (`pg.erl::get_members/2`).
-module(pg_scope_driver).

-export([connect_peer/1, start_scope/1, join_local/2, member_nodes/2, holder/0]).

%% Force a dist connection to `Peer` and report `pong`/`pang`. DREAM has no
%% BEAM-triggered auto-connect for a bare `!`, so the harness drives this from
%% the real OTP node (`net_adm:ping/1` actively dials) to establish the
%% connection before the convergence probes. `pg`'s own `nodeup` handler then
%% runs the discover/local_data exchange.
connect_peer(Peer) ->
    net_adm:ping(Peer).

%% Idempotently start (and register) a `pg` scope under the atom `Scope`.
start_scope(Scope) ->
    case whereis(Scope) of
        undefined ->
            {ok, _} = pg:start_link(Scope),
            ok;
        _Pid ->
            already
    end.

%% Spawn a durable LOCAL holder pid and join it to `{Scope, Group}`. The holder
%% lives (blocked in `receive`) so it stays a member; the reply is a bare `ok`
%% so the render is host-independent.
join_local(Scope, Group) ->
    Pid = spawn(?MODULE, holder, []),
    ok = pg:join(Scope, Group, Pid),
    ok.

%% A durable member pid: blocks forever (until the node dies).
holder() ->
    receive
        stop -> ok
    end.

%% The sorted node-name set of the members of `{Scope, Group}` -- the merged
%% local + remote overlay projected onto node identity. Comparable across hosts.
member_nodes(Scope, Group) ->
    lists:sort([node(P) || P <- pg:get_members(Scope, Group)]).
