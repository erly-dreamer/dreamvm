# Original Scheduler signal readiness workload

Build the canonical ordinary replay with `cargo bench -p dreamvm-sched
--bench signal_readiness --features signal-readiness-bench --no-run`. There is
no Process decision feature or forwarding. Freeze the new actual normal release
Scheduler and Process libraries (opt3, debug0, `test=false`, no optional
observers), the linked bench artifact, exact source, committed fixtures, inputs
and execution environment. The bench target's Cargo classification does not
establish the library profile. A fresh semantic replay uses this newly built
ordinary artifact; the historical measured pair remains immutable.

The maintained input interface is `DREAM_SIGNAL_ITER_WORK`, `PREFIX`, `TOTAL`
and `CPUS`, each with the `DREAM_SIGNAL_ITER_` prefix. `CPUS` supplies one CPU
or four distinct allowed CPUs. Workers pin and read back individual masks.
One SchedulerSet supplies the original shared environment, identity domain,
LiveSet and PID directory; each home is claimed, driven and dropped on its
final worker with the canonical interpreter stack size. Root identity checks
precede every Ready receipt. Parent-controlled Ready/Prepared/Done phases have
bounded receives and panic reports; sender drop releases waiting workers.
Ready and actual fixed work each have a 60-second global phase budget.
Preparation has a separate 600-second global budget, shared with homes waiting
for permission to start fixed work. Each parent phase uses one absolute deadline
for all homes, rather than a fresh timeout per receipt. Prefix publication checks
the preparation deadline between imports and after the final drain; it cannot
interrupt an individual production import. The external semantic replay bound is 900
seconds for every invocation. Per-home `preparation_elapsed_ns` reports spawning and
prefix preparation only, as setup diagnostics; it does not replace whole-command
CPU, PMU or RSS accounting.

[Fixed inputs](signal_readiness.inputs.json) contain fourteen controls with these
exact case shapes:

| Work | Prefix | Aggregate total | Homes |
| --- | --- | --- | --- |
| ordinary | 0, 1, 1024, 100000 | 4194304 | 1 and 4 |
| system | 1024 | 4194304 | 1 and 4 |
| kill | 1024 | 4194304 | 1 and 4 |
| idle | 0 | 8192 | 1 and 4 |

For ordinary and system, Total is completed aggregate arithmetic work. Kill
configures the same target input but asserts its earlier killed terminal; it
claims no completed arithmetic count. Idle Total counts empty Scheduler calls.
Ordinary/system semantic smokes keep the arithmetic input unchanged so their
more-than-64-slot assertion continues to qualify the real repeated path.

Each ordinary home executes the real `jit_tailchain:run/1` bytecode, with
aggregate arithmetic work divided across homes. Prefix is per home, so four
homes at Prefix 100000 retain 400000 messages in total. Its unmatched prefix arrives
through the same original envelope publication used by `mailbox_await`.
Each envelope is synchronously imported into the stopped resident under
`RootCountPlan` and complete root-inventory admission. It is not queued for a
later arrival conversion. Before fixed dispatch, the original stopped-resident
Service drain is retained; with no arrival claim it returns without an import.
An independent resident observation requires exactly Prefix mailbox messages,
zero signals and no staged ingress. The compute fixture has not executed any
instructions during that preparation. Parent Prepared receipts hold every
original target until all homes finish this same preparation. Fixed dispatch
checks retained message count, more than 64 actual logical slots and the exact
final arithmetic result; it never
consumes a prefix message or substitutes a constructed Task chain.

`system` spawns the committed `dreamvm_native_get_state_mailbox:gc_requester/1`
against that actual target. Its registered `request_system_task` BIF admits the
request, collects the original target and returns only after the real reply.
`kill` uses the same module's `kill_monitored/1`: the caller first creates a
real process monitor, requires `exit(Pid, kill)` to return `true`, and returns
`true` only after receiving `{'DOWN', Ref, process, Pid, killed}` for that exact
monitor and original target. Both kill controls include this monitor/receive
work in both peers. An unselected target can retire without an active
`RunResult::Exited`; any emitted target terminal must nevertheless be exactly
`killed`. Prefix checks retain `Some(Prefix)` whenever the original resident
exists. Only kill permits absence before its control finishes, with existing
pending-owner-exit evidence or physical Store and LiveSet absence. Completion
requires the monitor-certified caller return and complete resident, Store and
LiveSet absence; the driver keeps running under the same absolute work deadline
until physical close. Kill still claims no completed target arithmetic.
These are complete sparse
positive-admission/service controls, not isolated measurements with a signal
artificially held pending. Unit mutation laws separately cover first-signal
versus any-kill semantics and rooted signal withdrawal/restoration. Idle controls
require the actual empty Scheduler result on every logical entry.

All measurements include construction, bytecode activation, prefix publication,
scheduling, graph checks and lifecycle teardown. They do not isolate the iterator
or establish steady-state arithmetic or application throughput. The selected iterator skips the signal-free prefix in the immutable root
plan and both original expected signal-root censuses. The measured large-prefix
gain was dominated by synchronous preparation, rather than isolated arithmetic
or steady-state scheduler throughput. Independently, every import allocates and initializes complete-root
scratch and enumerates/adopts all existing message roots. Thus setup contains
quadratic work that remains after skipping empty signal scans. Setup grows with Prefix;
the emitted prepared-prefix proof does not remove setup from CPU/PMU/RSS
scope. Whole-command CPU uses descendant user plus system time; instructions and
cycles retain their declared PMU scope. This maintained replay validates the
canonical source and full fixed semantic inputs, without a new comparison or
performance claim. Any future decision requires a fresh matched A/A and
interleaved A/B qualification with signs, ranges and positive controls; the
ordinary replay alone does not establish a performance result.
