# Buffer write fixed work

`prim_buffer_write` executes the actual registered `prim_buffer:write/2`
provider through the committed `fun_call_test:apply_sequence/3` fixture. Its
private alias changes only the registration name. Original cases perform 32
writes per process and must return 32 `ok` values. The separate `large-cohort`
case performs one write of 64 large binaries, retaining one complete producer
cohort before its append decision.

Build the normal owning library and benchmark with:

```sh
cargo build --release -p dreamvm-bif-erlang --bench prim_buffer_write \
  --features prim-buffer-write-bench --message-format=json-render-diagnostics
```

The workload uses the benchmark-only scheduler helper, which returns an owned
argument through the existing VM lease and resolver. Collected binaries use the
canonical owned-chunk producer and resource append protocol. Test or observer
scheduler libraries are refused. Frozen build metadata must independently confirm normal
`dreamvm-bif-erlang` and `dreamvm-sched` libraries, identical release profiles,
and the intended source comparison; the benchmark target's Cargo test
classification does not establish either library's configuration.

Run the frozen executable with these variables:

| Variable | Meaning |
| --- | --- |
| `DREAM_BUFFER_CASE` | One case from the table below. |
| `DREAM_BUFFER_TOPOLOGY` | `independent` for separate VMs/resources, or `shared` for four homes of one VM and one buffer. |
| `DREAM_BUFFER_ROUNDS` | Positive aggregate batches, at most 65536, divisible by worker count. |
| `DREAM_BUFFER_REPEAT` | Optional, defaults to 32. Only 1 or 32 is accepted; `large-cohort` requires 1 and every original case requires 32. |
| `DREAM_BUFFER_CPUS` | One or four distinct allowed Linux CPU numbers, comma separated. |

| Case | Input per write |
| --- | --- |
| `small` | One 8-byte binary. |
| `flush` | One 700-byte binary, repeatedly crossing the small-write flush boundary. |
| `below` | One 1023-byte binary. |
| `seeded` | One 1024-byte binary after real 4096-byte then 1024-byte setup writes. |
| `direct` | One 2048-byte binary. |
| `large` | One 65536-byte binary, spanning bounded collection slices. |
| `large-cohort` | 64 binaries of 65536 bytes, one 4 MiB commit. Independent topology only. |
| `partial` | 65 eight-byte binaries, crossing the 64-element commit boundary. |

Independent controls own separate VMs and resources. Workers pin and validate singleton
affinity, use the scheduler's interpreter stack size, and retain their owned
input roots through every execution bank. Batches divide the aggregate count;
four-worker results do not establish shared-VM or application throughput.

The supplemental large-cohort rows use eight aggregate batches: 32 MiB of
checked target bytes for either one or four independent owners. Each process
holds only its one 4 MiB output until verification/discard. This control covers
the live capacity of a complete 64-input producer cohort; the one-binary
`large` case does not cover that peak.
The selected producer freezes each such large input immediately, before another
is collected. This control checks that early capacity shedding bounds the live
producer cohort; retaining all 64 spare Vec capacities was the rejected shape.

The separate shared controls accept only `direct` and `large`, with four real
`SchedulerSet` homes sharing one original resource. Every home is first driven
on its final pinned thread. The leader activates the fixture there and lends
its actual activated owner to the other homes before all workers become ready.
Before readiness, each worker checks its actual scheduler ID, original VM
identity domain and original Environment Arc. The receipt contains observed
home IDs. Shared directory/live-set wiring follows `SchedulerSet::build`'s
constructor contract; the driver introduces no alternate lookup or getter.
They construct their own same-VM input roots and run the same registered write
provider. They never discard the shared buffer while writing. After every
worker reports completion, the parent verifies the entire all-7-byte FIFO,
global length and exact commit generation, then discards and lets workers
retire their input and execution owners on their homes. Retained output is
capped at 64 MiB; planned rows retain 32 MiB, with the same retention on both peers.
This measures the direct-freeze mutex boundary and makes no memory-saving
claim from its different cleanup topology.

Every batch verifies the complete FIFO byte pattern, length and mutation
generation before invoking the resource's original `discard_prefix` primitive.
The seeded case first checks an actual queued segment and 1024 accumulated bytes.
All input binaries are nonempty: each complete 64-element prefix and final
nonempty suffix commits once; work-only yields do not commit. Resource discard
does not increment generation. Retained backing and destination-refusal laws
are separate functional tests, not simulated benchmark outcomes.

The whitespace-free `work_digest` includes aggregate target write count, target
byte count and each worker's complete byte fingerprint. Seed writes are common
setup work in the seeded case; their bytes and generation are also checked.
Shared controls instead emit one actual final global FIFO fingerprint, after
all writers have stopped. They do not fabricate per-worker buffer projections.
Counters include VM setup, process/input/result publication, actual continuation
execution, byte verification, resource cleanup and destruction. The benchmark
does not isolate freezing or establish an allocation, memory or application
speed claim. Source binaries are copied through the original active buffer. Inputs of at
least 2048 bytes freeze immediately, shedding spare Vec capacity before another
binary is collected. Smaller inputs remain owned until current resource geometry
selects direct publication or accumulator copying. An already-frozen retry chunk
is not a normal zero-copy source path.

Compare matched frozen binaries with seven A/A and seven interleaved A/B pairs,
reporting instructions, cycles, total child CPU and peak RSS. Retain populated
and multiworker controls, all digests, source/fixture hashes and build metadata.

# Selected call-profile admission

`selected_call_profile_admission` runs the committed `profile_admission_probe`
fixture through the ordinary BIF scheduler. Build the baseline and candidate
with the same command and ordinary release profile; enable only the owning
crate's `selected-call-profile-demand-marks` feature for the candidate:

```sh
cargo build --release -p dreamvm-bif-erlang \
  --bench selected_call_profile_admission --message-format=json-render-diagnostics
cargo build --release -p dreamvm-bif-erlang \
  --bench selected_call_profile_admission \
  --features selected-call-profile-demand-marks \
  --message-format=json-render-diagnostics
```

Run one fixed row per invocation, with one CPU per scheduler driver in
`DREAM_PROFILE_CPUS`:

| Row | Work and profile setup |
| --- | --- |
| `off` | One worker, no profile session. |
| `count` | One worker, one unassociated `call_count` session. |
| `unassociated` | One worker, active `call_time` and `call_memory` patterns without process association. |
| `time` | One worker, one associated `call_time` session. |
| `memory` | One worker, one associated `call_memory` session. |
| `mixed` | One worker, associated time and memory plus an unassociated call-count session. |
| `threaded-mixed` | Four Erlang workers with mixed sessions in one four-home `SchedulerSet` VM. DREAM's selected `spawn_opt/4` `{scheduler, N}` option places one worker on each home; each reports and checks its actual scheduler ID. |

Every row makes exactly 4,097 calls to the same allocating `work/2` recursion
per worker. The fixture checks the complete worker results, exact profile call
counts, positive memory words for associated memory sessions, session
destruction, and normal worker exits. In the threaded row, each call-count
session observes all four workers, while each time/memory session observes its
associated worker. Each worker reports its `system_info(scheduler_id)` result,
which the Rust receipt checks against its requested SchedulerSet home. The
command prints exact stable profile-count arrays and a
count-only `work_digest`; it omits volatile PIDs, elapsed time, and allocated
word totals. Setup, profile readback/destruction, stop/reap, VM construction,
fixture activation, and scheduler drain remain included in child CPU and RSS.

Compare the baseline against the feature-enabled candidate on the same CPU
set. Retain all seven rows, exact stdout, 7 A/A and 7 interleaved A/B pairs,
instructions, cycles, child CPU, peak RSS, and full ordinary build bindings.
