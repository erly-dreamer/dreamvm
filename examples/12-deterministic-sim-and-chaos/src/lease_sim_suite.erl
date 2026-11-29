%% The walkthrough and the simulation scenarios for the job lease.
%%
%% `walkthrough/0` (run by `dreamvm run`) replays the two network histories
%% on the pure lease modules with explicit timestamps, so each step is easy to
%% follow. `run_buggy_cluster/0` and `run_fenced_cluster/0` (run by
%% `dreamvm test --sim`) play the same story with real processes on three
%% simulated nodes, where the network split and the clock are under the
%% simulator's control.
-module(lease_sim_suite).
-export([walkthrough/0, timeline/2]).
-export([run_buggy_cluster/0, run_fenced_cluster/0, run_fenced_story/0]).
-export([sim_peer_entry/0, start_peer/0]).

-define(TTL_MS, 60000).

walkthrough() ->
    %% Step 1: Healthy network. worker_b renews every 20 s, so at 65 s
    %% worker_c is told the lease is busy and only worker_b commits.
    {CBusy, BOk, Healthy} = timeline(job_lease_buggy, healthy),
    io:format("Step 1: healthy network: worker_c asks at 65 s -> ~w; "
              "worker_b commits -> ~w; results ~w~n", [CBusy, BOk, Healthy]),
    %% Step 2: One-way split. worker_b's renewals never arrive, the lease
    %% expires, worker_c takes it, and then worker_b commits late anyway.
    {CGranted, BLate, SplitBrain} = timeline(job_lease_buggy, split),
    io:format("Step 2: renewals lost: worker_c asks at 65 s -> ~w; "
              "worker_b's late commit -> ~w; results ~w (two writers)~n",
              [CGranted, BLate, SplitBrain]),
    %% Step 3: Same split with epoch fencing: the late commit is refused.
    {_, BRefused, Fenced} = timeline(job_lease_fenced, split),
    io:format("Step 3: with fencing: worker_b's late commit -> ~w; results ~w~n",
              [BRefused, Fenced]),
    ok.

%% Replays one history on lease module `Mod` and returns
%% `{WorkerCAcquire, WorkerBCommit, AcceptedResults}`.
timeline(Mod, Network) ->
    {{granted, EpochB}, L0} = Mod:acquire(worker_b, 0, Mod:new(?TTL_MS)),
    L1 = renew_at(60000, Mod, Network, renew_at(40000, Mod, Network,
             renew_at(20000, Mod, Network, L0))),
    {CReply, L2} = Mod:acquire(worker_c, 65000, L1),
    L3 = case CReply of
             {granted, EpochC} -> element(2, Mod:commit(worker_c, EpochC, L2));
             {busy, _} -> L2
         end,
    {BReply, L4} = Mod:commit(worker_b, EpochB, L3),
    {CReply, BReply, Mod:commits(L4)}.

%% During the split worker_b's renewal is lost before it reaches the lease.
renew_at(_Now, _Mod, split, Lease) -> Lease;
renew_at(Now, Mod, healthy, Lease) -> element(2, Mod:renew(worker_b, Now, Lease)).

%% ---------------------------------------------------------------------------
%% Simulation scenarios. `run_buggy_cluster/0` and `run_fenced_cluster/0`
%% return `ok`, or `{error, Why}` when the invariant "at most one worker
%% commits the report" is broken. They hold under random faults too.
%% `run_fenced_story/0` runs without random faults, where every reply is
%% known in advance, and checks each one.
%% ---------------------------------------------------------------------------

run_buggy_cluster() -> check_one_writer(story(job_lease_buggy)).
run_fenced_cluster() -> check_one_writer(story(job_lease_fenced)).

run_fenced_story() ->
    Expected = {[{granted, 1},                 % worker_b takes the lease
                 {granted, 2},                 % worker_c takes it after expiry
                 {error, enospc},              % disk full: commit refused...
                 [],                           % ...and nothing recorded
                 ok,                           % worker_c's retry commits
                 {error, {stale_epoch, 1, 2}}], % worker_b's late commit refused
                [{'node_c@sim', 2}]},
    case story(job_lease_fenced) of
        Expected -> ok;
        Got -> {error, {unexpected_replies, Got}}
    end.

%% The simulator runs this on node_b@sim and node_c@sim as `sim_peer`.
sim_peer_entry() -> lease_cluster:worker(none).

%% For Rust tests that start the workers themselves.
start_peer() ->
    true = register(sim_peer, spawn(?MODULE, sim_peer_entry, [])),
    ok.

%% Plays the story on lease module `Mod` and returns `{Replies, Commits}`.
story(Mod) ->
    Coordinator = spawn(lease_cluster, coordinator, [Mod, Mod:new(?TTL_MS)]),
    B = 'node_b@sim',
    C = 'node_c@sim',
    %% worker_b on node_b takes the lease (epoch 1) and starts renewing.
    BLease = ask(B, {take_lease, Coordinator}),
    %% One-way split: node_b can still hear node_a, but nothing node_b sends
    %% reaches node_a, so its renewals are lost.
    ok = dreamvm_sim:partition([B], [node()], #{asymmetric => true}),
    %% Skip 65 virtual seconds at once. Every timer due in that window fires
    %% at the new time; worker_b's renewals are dropped either way.
    skip_ahead(65000),
    %% The lease has expired, so worker_c on node_c gets epoch 2.
    CLease = ask(C, {take_lease, Coordinator}),
    %% The report disk on node_a is full, so worker_c's first commit fails.
    ok = dreamvm_sim:inject_fs_fault(node(), <<"/sim/data/reports">>, enospc),
    CDiskFull = ask(C, commit),
    AfterDiskFull = commits(Coordinator),
    %% Space is freed and worker_c's retry commits.
    ok = dreamvm_sim:clear_fs_faults(),
    CCommit = ask(C, commit),
    %% The network heals and worker_b, still holding epoch 1, commits too.
    ok = dreamvm_sim:heal_network(),
    BLate = ask(B, commit),
    Commits = commits(Coordinator),
    [{sim_peer, Node} ! stop || Node <- [B, C]],
    {[BLease, CLease, CDiskFull, AfterDiskFull, CCommit, BLate], Commits}.

ask(Node, Command) -> lease_cluster:call({sim_peer, Node}, Command).

commits(Coordinator) -> lease_cluster:call(Coordinator, commits).

%% The clock jump takes effect when this process next waits, so wait for a
%% moment before carrying on; the next request then starts at the new time.
skip_ahead(Ms) ->
    ok = dreamvm_sim:advance_time(Ms),
    receive after 1 -> ok end.

check_one_writer({_Replies, [_, _ | _] = Commits}) -> {error, {split_brain, Commits}};
check_one_writer({_Replies, timeout}) -> {error, coordinator_silent};
check_one_writer({_Replies, _Commits}) -> ok.
