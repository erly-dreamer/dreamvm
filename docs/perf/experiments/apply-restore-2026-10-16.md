# Same-VM apply restoration consumer

This private normal HostRuntime binary compares the Scheduler's immutable
apply-result classification policy. The direct Sched decision is
`apply-restore-classification`; both peers leave `callback-ancestry-walk` and
`native-caller-reverse` off. No feature is forwarded by HostRuntime.

Build with `cargo build --release -p dreamvm-host-runtime --bin
apply_restore_consumer --features apply-restore-consumer-bench`, adding
`dreamvm-sched/apply-restore-classification` only for the candidate. Capture
Cargo JSON and require HostRuntime, Sched and Process libraries and the binary
to be normal `test=false`, optimized, with identical release profiles and no
observers. No builds or runtime qualification have been performed for this draft.

The twelve predeclared rows each perform 128 aggregate target calls; reduced
semantic smokes use four. Async and Fiber have depth 0/8 and retained populations
0/4096 on one home. Two mixed rows use four homes of ONE actual SchedulerSet,
with async owners on homes 1/3 and Fiber owners on homes 2/4, at depth 0/8 with
4096 retained cells per owner. Two one-home ordinary BEAM controls have depth
0/8. Four-home work is 32 target calls per home, never 128 per home.

The existing committed convergence fixtures and original process-aware
`nested_bridge` drive actual callback admission and restoration. No opcode,
Task, apply parent, native-entry invocation or classification is fabricated.
`lists:seq` creates each positive retained list once through ordinary apply,
and the original dictionary holds it across every target call. Every full
result checks the original PID, all 256-cell outer graphs at every nested level,
returned dictionary graph and ordered structure. The final dictionary read
checks the whole retained value again. Setup additionally performs real dictionary
and list calls; it is part of whole-command cost in both peers.

One existing topology-aware SchedulerRuntime owns all scheduler threads and
shutdown. Its original worker-service hook publishes Node handles assembled
from each worker's original handles. Before shared Go, the original target PID
must be observed alive by that exact local Scheduler. Same-VM domain and shared
Environment pointer readbacks are asserted on every home. IDs 1 through N are
observed exactly once, rather than inferred from the number of producer threads.

Native preparation has one shared absolute 600-second bound, work has a new
shared 600-second bound only after every prepared owner is acknowledged, and
normal teardown has one shared 600-second bound after all fixed work finishes.
Every owner remains alive awaiting its original finish message. Polling the
public monitor future before finish-send preserves exact normal DOWN semantics.
All homes continue ordinary runtime service through checked completion and
shutdown. The external runner must bound the entire command with fixed GNU
`timeout --signal=TERM --kill-after=10s 2100s`; this also bounds setup panics or
blocked scope joins. Inputs and bounds are fixed before data, not calibrated.

Finish callbacks check no original PID remains active, no BEAM task remains,
and no hosted retirement remains. They do not claim the mandatory taskless
runtime helper is already absent, nor inspect raw Closing rows or pending queue
lengths. Physical lifetime qualification is the canonical successful runtime
shutdown AND join of every scheduler thread: each closure returns and drops its
owned Scheduler/Store before `shutdown_with_timeout` returns success. Every
service finish is counted before the final receipt. Direct BEAM controls also
construct the runtime before the first drive and execute their real spawn/run_one loops in its original owning-thread boot closure, under one absolute600s work deadline. Each exact normal PID/full graph is checked there before canonical shutdown/join. A previously driven/claimed Scheduler is never moved to another thread. This boundary
includes helper and runtime composition cost.

The inherited affinity applies to the whole command, including original Tokio,
scheduler and producer threads. Full setup, validation, home observations and
teardown contribute to CPU, wall and RSS. This is whole-consumer evidence, not
isolated classification throughput or an application/scaling claim. The peer
and consumer remain unselected and unqualified until owning functional laws,
real reduced smokes, normal graph bindings and matched measurements pass.
