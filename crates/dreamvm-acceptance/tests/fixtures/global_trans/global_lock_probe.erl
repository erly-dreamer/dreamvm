%% Driver for the `global:trans` / `global:set_lock` cross-node differential.
%%
%% Every function takes only atoms so it can be invoked through the
%% `dreamvm cluster rpc` control plane, whose `--arg` parser accepts atoms,
%% base-10 integers, and quoted strings (no tuples or funs).
%%
%% The lock identity is OTP's `{ResourceId, LockRequesterId}` pair
%% (`global.erl` `t:id/0`).  `LockRequesterId` is this node's name throughout,
%% so two different nodes are genuinely CONTENDING requesters and the third
%% argument of `global:set_lock/3` (`Retries = 0`) makes the answer immediate
%% rather than a blocking retry loop.
%%
%% OTP reference: `lib/kernel/src/global.erl` -- `set_lock/3` (:626-650),
%% `del_lock/2` (:658-665), `trans/4` (:693-707), `handle_set_lock/3` +
%% `can_set_lock/1` (:2084-2107).
-module(global_lock_probe).

-export([visible/0, locks/0,
         try_lock/2, try_lock_as/3, trans_on/2,
         hold/2, release/1, holding/1,
         holder/3]).

%% -------------------------------------------------------------------------
%% Observation
%% -------------------------------------------------------------------------

%% The node's own view of the cluster, as an ordered list.
visible() -> lists:sort([node() | nodes()]).

%% The raw `global_locks` rows this node holds a copy of.  OTP replicates a
%% granted lock's row onto every node named in the `set_lock` call, so this is
%% how a test sees a lock from a node that did not request it.
locks() ->
    try
        [{R, Owner, length(PidRefs)} || {R, Owner, PidRefs} <- ets:tab2list(global_locks)]
    catch _:_ -> unavailable
    end.

%% -------------------------------------------------------------------------
%% One-shot lock attempts
%% -------------------------------------------------------------------------

%% Take `{Res, node()}` across `[node(), Peer]` with no retries, then release.
%% `true` means this node was granted the lock; `false` means a different
%% requester holds it.
try_lock(Res, Peer) -> try_lock_as(Res, Peer, node()).

%% As `try_lock/2` but with an explicit `LockRequesterId`.  Passing the CURRENT
%% holder's requester id must be granted (OTP `can_set_lock/1` returns
%% `{true, PidRefs}` when the requester matches), which distinguishes real
%% OTP-shaped lock sharing from a lock that simply is not held.
try_lock_as(Res, Peer, Requester) ->
    Nodes = node_set(Peer),
    R = global:set_lock({Res, Requester}, Nodes, 0),
    %% Release only what we were granted.  `del_lock` is addressed by
    %% requester id, and OTP's `remove_lock/6` leaves a row alone when the
    %% calling pid is not among its holders, so this cannot free the contender's
    %% lock even when `R` is `false`.
    _ = global:del_lock({Res, Requester}, Nodes),
    R.

%% `global:trans/4` over `[node(), Peer]`: runs the fun under the lock and
%% returns `{ran_on, node()}`, or `aborted` when the lock is refused.
trans_on(Res, Peer) ->
    global:trans({Res, node()}, fun() -> {ran_on, node()} end, node_set(Peer), 0).

%% -------------------------------------------------------------------------
%% Long-lived holder
%% -------------------------------------------------------------------------

%% Spawn a process that takes `{Res, node()}` across `[node(), Peer]` and KEEPS
%% it until `release/1`.  A lock belongs to the requesting PROCESS (OTP
%% monitors it in `insert_lock/4`), so an `rpc` call cannot hold one: its
%% temporary process dies with the call and the lock goes with it.
%%
%% Returns the `set_lock` result.
hold(Res, Peer) ->
    Self = self(),
    Pid = spawn(?MODULE, holder, [Res, node_set(Peer), Self]),
    receive {Pid, R} -> R after 30000 -> timeout end.

holder(Res, Nodes, Reply) ->
    try erlang:register(reg_name(Res), self()) catch _:_ -> ok end,
    R = global:set_lock({Res, node()}, Nodes, 0),
    Reply ! {self(), R},
    receive
        release ->
            _ = global:del_lock({Res, node()}, Nodes),
            ok
    after 300000 -> ok
    end.

%% Release a lock taken by `hold/2`.
release(Res) ->
    case erlang:whereis(reg_name(Res)) of
        undefined -> no_holder;
        Pid -> Pid ! release, ok
    end.

%% Is this node still running a holder for `Res`?
holding(Res) -> erlang:whereis(reg_name(Res)) =/= undefined.

%% -------------------------------------------------------------------------
%% Internals
%% -------------------------------------------------------------------------

%% The explicit two-node lock set.  An explicit list (rather than
%% `[node() | nodes()]`) keeps the scenario independent of which other probe
%% nodes happen to be connected to the cluster at the time.
node_set(Peer) ->
    case Peer =:= node() of
        true -> [node()];
        false -> [node(), Peer]
    end.

reg_name(Res) -> list_to_atom("global_lock_holder_" ++ atom_to_list(Res)).
