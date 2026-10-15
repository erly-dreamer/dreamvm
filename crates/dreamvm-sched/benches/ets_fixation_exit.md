# Selected ETS fixation-exit workload

`ets_fixation_exit` uses real BEAM `ets:safe_fixtable/2` producers and natural
selected process exits. One real BEAM owner creates one or 64 named/public set
tables, each containing all 64 compound objects
`{N,{value,N,[N,N+1],#{key=>N}}}`. Genuine background BEAM actors fix the tables
and remain alive. Their readiness messages occur after every fixing call has
returned `true`. No metadata vector, Task, table identifier or resident heap
authority is fabricated.

Build the normal library and thin driver with `ets-fixation-exit-bench` in both
peers. The candidate adds only the direct owning ETS `fixation-exit-presence`
feature. Keep `ordered-slot-rank` and other experimental policies off in both.
Reject library `cfg(test)` and every observer feature throughout the dependency
graph. The benchmark driver itself may have Cargo's benchmark test
classification; library artifact metadata must prove normal release profiles.

The 18 fixed rows are in `ets_fixation_exit_inputs.json`. Each full row has
1024 aggregate natural target exits or 1024 ordinary true/false fixation pairs,
divided exactly between one or four original SchedulerSet homes. Reduced runs
have four aggregate targets/pairs and preserve every table and background fixer.
Inputs are `DREAM_FIXATION_WORK` (`targets` or `pairs`),
`DREAM_FIXATION_TABLES`, `DREAM_FIXATION_FIXERS`, `DREAM_FIXATION_NESTING`,
`DREAM_FIXATION_TOTAL` and comma-separated `DREAM_FIXATION_CPUS`. Every CPU must
be distinct and allowed by the current Linux affinity mask.

One SchedulerSet supplies the original shared VM, environment, directory,
LiveSet and ETS registry. Every home claims and drops its actual Store on its
final affinity-verified 16 MiB thread. Each home continues ordinary scheduler
service between commands; genuine `Drained` uses the existing one-millisecond
parking adapter. Other scheduler outcomes remain actual variable service work,
not a fixed logical-operation counter.

The original owner creates the complete table before fixers start. Fixers are
distributed across homes, each fixing the same declared table names once.
Per-home observers return all actual fixer PID/table-count acknowledgements.
Only after every acknowledgement does a real fixture inspection verify the
complete compound rows and authoritative `ets:info(Table,safe_fixed)` PID/count
sets, with exactly one count per background fixer. Table `fixed` also agrees.
The clock tuple is observed, not replaced by a fabricated timestamp.

Each target executes zero, one or three actual successful fixing calls per
table, then returns its exact PID/nesting/table-count tuple. `run_entry` drives
the original selected natural exit; it then continues actual same-scheduler
service under the same phase deadline until the complete physical Store census
(including Closing) and owner/service/action queues settle. It verifies complete physical Store
census including retained Closing bodies, shared LiveSet absence and no exact
owner-exit/service holder or outstanding owner/action retry. Every original
normal completion is counted once. Reused numeric target IDs are rejected
across homes. Member rows retain 64 or 1024 background fixers; up to four target
members may overlap and cause legitimate revision retries. They do not promise
a constant 65/1025 copying length for every receipt. The nested-three row has
no background fixers; four-home targets may overlap, so only the last current
member performs final unfix, not necessarily every individual target. The ordinary-pairs control
uses one target per home, verifies its exact pair count, and returns after
removing its own fixation. Its fixed logical work is pairs, not 1024 exits.

After all target work, one common teardown deadline begins. Under that deadline,
a second real inspection requires exactly the original background fixer sets
and all compound rows. That same deadline is reused for every subsequent
operation: background fixers receive `stop`, return
normally, and release their own fixation through selected exit while the owner
retains all tables. After every fixer physically retires, the third inspection
requires full unchanged rows plus `fixed=false` and `safe_fixed=false`. Only
then may the owner delete its tables and return. All homes continue service
until every original birth has a normal completion, full physical absence and
no BEAM task, retry or action metadata. A global release checks the original
LiveSet and empty ETS registry before any scheduler drops.

Preparation, including setup and all readiness, uses one absolute 600-second
deadline. Work uses one 180-second deadline and teardown one 600-second deadline;
no command resets either. Both peers use a 1500-second outer TERM timeout with
ten seconds before KILL. Panics report failure; dropped command senders unblock
other homes. Failed packets must retain their original source, inputs and
output, without timeout calibration or reduced populations.
Checks between operations cannot preempt one synchronous `run_entry`; the
declared external bound remains necessary for a wedged call. Post-result
service uses the original normal-completion accounting for genuine background
actors, canonical Drained parking, known original PID yield/wait/action outcomes,
and rejects abnormal exits, exceptions, halt/node termination, capacity or
profile/trace waits and unknown actors. It never forces a resident halt or
restarts the phase deadline to obtain a retirement proof.

Whole-command CPU, instructions, cycles and RSS include code/table assembly,
real BIF fixing/copying, messages, metadata inspections, full row validation,
target work, all fixer exits, owner deletion and thread/Store retirement. This
is complete selected-component evidence, not isolated exit latency or
application throughput. Memory diagnostics must distinguish one table with
many genuine fixers from many tables with one genuine fixer, and report actual
allocation/requested-byte/retained-peak slopes. No allocator or memory saving
is inferred from an empty replacement Vec. Zero/tiny budgets, member positions,
stale/delete/replacement refusal, nested release and final deleted-anchor purge
remain separate owning laws. They do not inject allocator failure.

The fixture source requires pinned OTP generation, provenance registration and
exact oracle checks before the driver is runnable. This contract authorizes no
generation, build, profiling or timing itself.
