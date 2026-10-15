# Sequence admission workload

The private `dreamvm-sched` `lists_seq_admission` consumer runs the committed
`lists_seq_admission_perf` BEAM module through real `SchedulerSet` homes and
ordinary BIF dispatch. It compares the direct Lists `small-seq-admission`
feature only. Both peers include the canonical fixnum endpoint correction;
`subtract-retire-roots` remains off in both. Fixture generation, pinned OTP
qualification, normal release graph checks and measurements are pending.

Build the harness with `cargo bench -p dreamvm-sched --bench lists_seq_admission
--features lists-seq-admission-bench --no-run`. Add the direct dependency feature
`dreamvm-bif-lists/small-seq-admission` for the candidate; there is no facade
forwarding. Same-VM identity, environment, PID directory and LiveSet Arc
identities are read back before any worker is published. Use normal libraries without `test-observability`. Actual Cargo
artifacts must establish matching library profiles and this sole decision delta
before measurement. The bench driver is a harness-free Cargo bench target.

The adjacent input JSON fixes twelve rows before data: empty and singleton
small calls, length-32 calls, a length-4096 construction control, both sequence
directions, bignum endpoints, a bignum increment, and two four-home controls.
`DREAM_LISTS_SEQ_CASE`, `DREAM_LISTS_SEQ_TOTAL` and `DREAM_LISTS_SEQ_CPUS` select
one row. Totals are aggregate calls across one or four homes in the same VM;
four-home totals divide evenly. Reduced semantic replays use aggregate total4
without changing the authored sequence shapes. Workers use the production
16MiB stack and one declared CPU per actual one-based scheduler home.

The real fixture builds its expectation once from independently authored
length/first/step constants, checks every complete result for exact equality,
and returns the whole final list. Rust additionally checks all final values,
PID, case and count. All owners remain alive and service their actual scheduler
until every original task completes normally and its kernel, complete physical
Store and global LiveSet membership are absent. Only `Drained` calls the
canonical park adapter with a fixed1ms cap; busy results continue service.
Reported service/poll/park counts are variable and are not equal-work claims.

Preparation has one shared absolute600s bound. Every original normal return
and complete final graph must reach the controller within the shared180s work
bound. Only then does one controller BeginTeardown command start a shared600s
cleanup bound for all homes; physical Done cannot precede that command. The external
controller must bound each entire invocation with TERM1500s/KILL5s. Channel
disconnection propagates worker failure; no unbounded barrier is used. Whole
command CPU/RSS includes activation, expected-graph construction, dispatch,
sequence construction, complete validation, OS threads and normal teardown.
This is not isolated admission throughput, application speed or VM scaling.

Separate functional qualification retains zero-step/error/argument-precedence
semantics, the real physical-fixnum and i64 boundary oracle, and existing
scheduled sequence interleaving and reduction laws. These are not timed rows.
The Lists root-retirement experiment and its laws are a separate decision.
