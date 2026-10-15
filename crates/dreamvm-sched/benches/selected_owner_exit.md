# Selected owner exit workload

`selected_owner_exit` runs the committed `jit_tailchain:run(0)` BEAM function
in real Scheduler owners. Every original target reaches natural selected exit.
The driver verifies the zero result, complete original Store census (including
closing bodies) and LiveSet absence, retired
registered name, no owner-exit/service/action retry, no remaining BEAM tasks,
and exact absence of its inbound name bindings before reusing key slots.

The direct `selected-owner-exit-bench` feature supplies the same normal-library
consumer in both peers. It requires ordinary library `test=false` and no
`test-observability`; the thin benchmark driver may itself have Cargo's bench
test classification. All runtime libraries must be matched normal release
artifacts. Select exactly one direct Process policy per comparison:
`inbound-name-monitor-index` with `exact-owner-exit-root-reserve` absent in both,
or `exact-owner-exit-root-reserve` with `inbound-name-monitor-index` absent in
both. The original feature-off implementation is the baseline.

The fixed 18 rows are in `selected_owner_exit_inputs.json`. Each full row has
1024 aggregate natural exits, divided exactly across one or four homes. Reduced
semantic runs have four exits and retain the complete declared populations.
Input environment is `DREAM_NAME_EXIT_WORK` (`exit`, `demonitor`, `peer`),
`DREAM_NAME_EXIT_RETAINED`, `DREAM_NAME_EXIT_PREFILL`,
`DREAM_NAME_EXIT_TARGET_KEYS`, `DREAM_NAME_EXIT_TOTAL`, and the comma-separated
`DREAM_NAME_EXIT_CPUS`. CPUs must be distinct, currently allowed Linux CPUs.
Ready, preparation, work, and teardown each use one parent absolute deadline;
budgets are respectively 600, 600, 180, and 600 seconds. No timeout or population
calibration is performed by the driver. The declared outer bound is 2100
seconds, covering all four budgets (1980 seconds) plus assembly and drop margin.
Both peers use the same outer TERM timeout and ten-second KILL grace.

One actual SchedulerSet shares the original VM, environment, PID directory,
LiveSet, and production inbound registry. Each scheduler claims and drops its
Store on its final affinity-verified 16 MiB thread. The parent keeps the shared
environment and runtime context alive through all joins. Original SchedulerSet
construction supplies the shared inbound registry; complete retained-binding
lookups on every home additionally check cross-owner visibility.

Retained populations count **bindings**, not processes. At most 64 actual
taskless background residents are published across the homes and registered
under distinct names. Binding setup resolves those names and calls the existing
fallible `prepare_inbound_dist_name_monitor_bind`, commits the admitted receipt,
and drains the original exact-target pending-bind filter. Stable external
references carry a wire node different from the transport peer. Sparse rows
prepare 65536 bindings, then demonitor the suffix down to 4096 through the exact
production metadata operation. No synthetic Inbox, Task chain, raw index write,
network request, incoming Monitor signal, or distribution daemon is substituted.
These are constructed binding-component populations on real runtime owners;
they are not a DOP/network replay or a complete remote-monitor lifecycle.

Each target is actually published, registered, and checked live before any
binding. Positive exit rows bind one or 64 exact keys; the natural selected
cleanup must remove them. Demonitor rows exercise bind/commit/pending observation
and exact demonitor before the same real exit. Peer rows admit two transport
peers with the same stable reference; actual peer cancellation removes only
the first, and exact demonitor removes the survivor. Peer names are distinct
between workers and from retained populations. The driver verifies every known
retained key before and after all target exits, and counts distinct actual
numeric target PIDs and exact removed/reused key slots.

After every home finishes, owner zero calls the existing distribution-incarnation
clear producer. Every home checks that the full retained key cohort is absent,
then physically halts its background residents and verifies names and LiveSet
absence. Background halt is teardown, separate from selected natural target
exit. No scheduler drops while another home still writes or checks bindings.
Failure reports and dropped command senders release waiting peers; bounded
parent receives do not multiply deadlines by the number of workers.
After Done, each worker waits for the common teardown deadline under the
original work deadline. Clear, Retire and Stop all reuse that one teardown
deadline, without resetting it between commands. Work targets neither spawn
nor block and constructed name-binding metadata generates no actual monitor
fanout; completing another home therefore requires no service from a waiting
worker. Complete physical census checks cover each work target and the entire
original helper cohort after teardown.
After `run_entry` returns, bounded physical-close service accepts only `Drained`
or `ResidentActionWait` for that same target. A second completion, abnormal
exit, exception, halt, node termination, capacity/profile/trace wait, unrelated
resident wait or other bytecode progress fails the control. Background taskless
residents perform no unrelated terminal work.

Whole-command CPU, instructions, cycles and RSS include module activation,
resident/name/binding admission, validation, sparse cancellation, execution,
clear and retirement. Setup elapsed receipts are diagnostics only. Results
therefore describe this complete runtime component, with no application
throughput or steady-state exit-only claim. Normal untraced targets exercise
the zero-root reservation case. Abnormal reasons, sequential tracing, queued
system tasks, dynamic PID equality collisions, rollback and refusal remain
separate owning functional laws, not claims from this scalar fixture.

Allocation diagnostics must use these actual normal binaries and distinguish
many bindings on bounded targets from a separate many-target slope. Count
requested bytes and retained peaks as well as allocations; no allocator hook
or memory-saving claim follows from the scalar index representation alone.
