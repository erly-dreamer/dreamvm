%% run_queue_probe.erl -- probe for erlang:statistics run-queue keys.
%%
%% Pins the OTP 29.0.1 SHAPES and INVARIANTS for the run-queue statistics
%% surface:
%%
%%   erlang:statistics(run_queue)
%%     -> non_neg_integer() : total across all schedulers
%%
%%   erlang:statistics(run_queue_lengths)
%%     -> [non_neg_integer()] : per-scheduler list (one entry per normal queue)
%%
%%   erlang:statistics(run_queue_lengths_all)
%%     -> [non_neg_integer()] : per-scheduler+dirty-cpu+dirty-io list
%%
%%   erlang:statistics(total_run_queue_lengths)
%%     -> non_neg_integer() : sum of run_queue_lengths
%%
%%   erlang:statistics(total_run_queue_lengths_all)
%%     -> non_neg_integer() : sum of run_queue_lengths_all
%%
%% Key invariants verified by the differential oracle:
%%   (a) run_queue == total_run_queue_lengths
%%   (b) run_queue == lists:sum(run_queue_lengths)
%%   (c) total_run_queue_lengths_all >= total_run_queue_lengths
%%       (the _all variants include dirty queues; single-scheduler: equal)
%%   (d) none of the values should equal the total process count
%%       (run_queue is NOT process_info(self(), process_count))
%%
%% OTP 29.0.1 on a 32-scheduler host with a single escript process:
%%   run_queue = 1  (the escript process itself, just scheduled)
%%   run_queue_lengths = [0,1,0,...,0]  (32 normal queues)
%%   run_queue_lengths_all = [0,1,0,...,0]  (34 total: 32 + dirty-cpu + dirty-io)
%%   total_run_queue_lengths = 1
%%   total_run_queue_lengths_all = 1
%%
%% DREAM single-scheduler equivalent:
%%   run_queue = 0..1   (0 or 1 -- the currently-executing process)
%%   run_queue_lengths = [0] or [1]  (single queue)
%%   run_queue_lengths_all = [0] or [1]
%%   total_run_queue_lengths = 0..1
%%   total_run_queue_lengths_all = 0..1
%%
%% Authority: OTP `erts/emulator/beam/bif.c::statistics_1`,
%%   `erts/preloaded/src/erlang.erl::statistics/1`.
-module(run_queue_probe).
-export([shapes/0]).

%% Return a proplist of shape-assertable values for the differential oracle.
%%
%% All values that cannot be compared exactly are collapsed to their SHAPE
%% (is_integer / is_list / element counts) and the INVARIANTS that must hold.
shapes() ->
    RQ   = erlang:statistics(run_queue),
    RQL  = erlang:statistics(run_queue_lengths),
    RQLA = erlang:statistics(run_queue_lengths_all),
    TRQL = erlang:statistics(total_run_queue_lengths),
    TRQLA = erlang:statistics(total_run_queue_lengths_all),
    ProcCount = erlang:system_info(process_count),
    [
     {rq_is_integer,   is_integer(RQ)},
     {rq_non_negative, RQ >= 0},
     %% run_queue must NOT equal the total process count (that was the bug).
     %% We check it is less than process_count -- which is always true because
     %% there are never more processes in the run queue than there are processes,
     %% and a sane proxy is <= process_count - 1 (exclude the current process).
     {rq_lt_proc_count, RQ < ProcCount},
     %% Mathematical invariant: run_queue == total_run_queue_lengths.
     {rq_eq_trql,       RQ =:= TRQL},
     %% run_queue == lists:sum(run_queue_lengths).
     {rq_eq_sum_rql,    RQ =:= lists:sum(RQL)},
     %% run_queue_lengths is a non-empty list of non-negative integers.
     {rql_is_list,      is_list(RQL)},
     {rql_nonempty,     RQL =/= []},
     {rql_all_non_neg,  lists:all(fun(N) -> is_integer(N) andalso N >= 0 end, RQL)},
     %% run_queue_lengths_all is a non-empty list.
     {rqla_is_list,     is_list(RQLA)},
     {rqla_nonempty,    RQLA =/= []},
     {rqla_all_non_neg, lists:all(fun(N) -> is_integer(N) andalso N >= 0 end, RQLA)},
     %% _all variants have >= as many entries (dirty queues).
     {rqla_ge_rql_len,  length(RQLA) >= length(RQL)},
     %% total_run_queue_lengths_all >= total_run_queue_lengths.
     {trqla_ge_trql,    TRQLA >= TRQL},
     %% total_run_queue_lengths_all == lists:sum(rqla).
     {trqla_eq_sum_rqla, TRQLA =:= lists:sum(RQLA)}
    ].
