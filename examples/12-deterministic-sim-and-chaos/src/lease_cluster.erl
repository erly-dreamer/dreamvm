%% The lease as running processes: one coordinator and one worker per node.
%%
%% `lease_sim_suite` starts the coordinator on `node_a@sim` and a worker on
%% `node_b@sim` and `node_c@sim`, then sends the workers commands. All
%% messages between nodes cross the simulated network, so partitions, delays,
%% and dropped links injected by the simulator affect them exactly as a real
%% network fault would.
%%
%% These processes call only Erlang built-in functions, because a simulated
%% node loads just the modules the scenario needs.
-module(lease_cluster).
-export([coordinator/2, worker/1]).

%% Workers renew every 20 seconds; the lease lasts 60 seconds.
-define(RENEW_MS, 20000).
%% How long anyone waits for a reply before giving up.
-define(REPLY_MS, 5000).

%% The coordinator owns the lease state. `Mod` is `job_lease_buggy` or
%% `job_lease_fenced`; the clock is the node's monotonic clock, which the
%% simulator controls.
coordinator(Mod, Lease) ->
    receive
        {acquire, Worker, From} ->
            {Reply, Next} = Mod:acquire(Worker, now_ms(), Lease),
            From ! {lease, Reply},
            coordinator(Mod, Next);
        {renew, Worker} ->
            {_, Next} = Mod:renew(Worker, now_ms(), Lease),
            coordinator(Mod, Next);
        {commit, Worker, Epoch, From} ->
            %% Saving the report can fail when the disk is full. The
            %% simulator injects that fault; the coordinator answers with the
            %% error instead of crashing.
            case dreamvm_sim:check_fs_fault(<<"/sim/data/reports/daily">>) of
                ok ->
                    {Reply, Next} = Mod:commit(Worker, Epoch, Lease),
                    From ! {commit_reply, Reply},
                    coordinator(Mod, Next);
                {error, Reason} ->
                    From ! {commit_reply, {error, Reason}},
                    coordinator(Mod, Lease)
            end;
        {commits, From} ->
            From ! {commits, Mod:commits(Lease)},
            coordinator(Mod, Lease)
    end.

%% A worker remembers `{Coordinator, Epoch}` while it believes it holds the
%% lease. It only learns about expiry by being refused, so a worker whose
%% renewals are lost keeps believing it holds the lease.
worker(Held) ->
    receive
        {take_lease, Coordinator, From} ->
            Coordinator ! {acquire, node(), self()},
            Reply = await(lease),
            From ! {node(), Reply},
            case Reply of
                {granted, Epoch} ->
                    erlang:send_after(?RENEW_MS, self(), renew),
                    worker({Coordinator, Epoch});
                _ ->
                    worker(Held)
            end;
        renew when is_tuple(Held) ->
            {Coordinator, _} = Held,
            Coordinator ! {renew, node()},
            erlang:send_after(?RENEW_MS, self(), renew),
            worker(Held);
        renew ->
            worker(Held);
        {commit, From} when is_tuple(Held) ->
            {Coordinator, Epoch} = Held,
            Coordinator ! {commit, node(), Epoch, self()},
            From ! {node(), await(commit_reply)},
            worker(none);
        {commit, From} ->
            From ! {node(), not_holding},
            worker(Held);
        stop ->
            ok
    end.

await(Tag) ->
    receive
        {Tag, Reply} -> Reply
    after ?REPLY_MS -> timeout
    end.

now_ms() ->
    erlang:monotonic_time(millisecond).
