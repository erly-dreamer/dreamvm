# Reply-fence ownership transfer

Select `Option` custody for the introspection, liveness and suspension ACK
owners. Conversion takes the existing owner into the unchanged ingress fence,
removing one strong `Arc` increment/decrement pair. Early ACK drop still settles
undefined, false or cancelled, respectively. Fences retain their original result,
identity, completion and drop behavior. This is a private representation change;
no public API or behavior change needs user documentation.

## Method and limits

The owning `cross_sched::reply_fence_perf::fixed_work` workload constructs actual
channels, polls each wait Pending to register its waker, executes normal
completion or ACK/fence retirement, validates the exact result and checks one
wake per operation. Introspection constructs a populated trace-info snapshot
with flags, a canonical session atom and a Vec entry, validating every field.
That common payload setup dilutes the ownership cost. These are complete cell
lifecycles, not isolated atomic-operation timings or whole BIF queries.

Local controls use one/four independent owners pinned to CPU 2 or CPUs 2–5.
Paired controls use one/four persistent caller/worker pairs on CPUs 2–3 or 0–7:
a bounded channel sends each ACK to its worker, which converts, selects and
settles it. A registered waker unparks the caller; bounded parks await its result.
Workers are joined before verifying wake totals, covering ready-before-wake
races. These are cross-thread custody/wakeup stress controls, not ProcessTable
request replay. Production generally prepares a fence on the issuing owner
before target publication. Local controls cover that conversion placement;
focused real consumers separately cover routing and settlement. No application,
whole-query, latency or universal concurrent gain follows from this packet.

All executables use the ordinary default release profile and System allocator,
with the same dependencies/features/toolchain. The private test-only peer was
committed before measurement; after qualification the same ownership change
replaced production and the temporary module/imports were deleted. The final
build retains the maintained workload and semantic tests. Every row has seven
alternating A/A pairs followed by seven alternating A/B pairs on the same
cpu_core PMU. Builds and measurements are serialized. CPU is wait4 child user
plus system time; userspace instructions/cycles include the common launcher.
Raw perf task-clock, environments, outputs and ranges remain in the packet.

Exact source trees, executable hashes, commands, digests, counter samples and
check logs are in the [index](resources-reply-fence-2026-10-15.json) and compressed
raw sidecar. Measured sources remain in branch ancestry. Replay with the
ordinary `cargo test -p dreamvm-resources --release --lib --no-run
--message-format=json` build and the row's recorded environment/arguments.

## Results

The initial private peer improves local normal-completion CPU by
10.729%/10.995% for liveness, 11.151%/10.680% for suspension and
7.245%/7.611% for introspection at one/four owners. Converted-fence drop improves
7.702–11.077%. Early ACK drop, which does not convert, ranges from -1.230% to
+0.196%; do not attribute those controls to removed conversion operations.
Introspection completion executes about 2.24% more instructions while using
about 7.2% fewer cycles, illustrating why instruction count alone cannot select
this change.

Initial paired CPU varies from -6.230% to +3.533%, with A/A shifts from
-4.481% to +9.862%. Six longer paired controls use 200,000 operations each.
Liveness completion CPU is -1.449%/+0.027% (A/A -3.007%/-0.042%); its four-pair
early ACK drop is +0.165% (A/A +1.743%). One-pair liveness fence retirement costs
+8.568% CPU and +2.516% cycles (A/A CPU -3.100%); four-pair retirement is -0.738%
CPU (A/A +1.757%). Longer introspection completion/four pairs is +0.454% CPU
and +3.735% cycles (A/A CPU -0.420%). Overlapping ranges do not erase those
observed costs, and A/A variation does not establish parity. Retain the simpler
ownership transfer for its direct issuing-owner gains and explicit custody,
while retaining these synthetic stress limitations.

Nine final production controls confirm local normal-completion CPU gains of
10.869%/10.728% for liveness, 10.762%/11.036% for suspension and
7.796%/7.558% for introspection. Final introspection completion instructions
improve 1.040%, unlike the private peer's instruction increase; selection uses
the actual frozen production build rather than assuming identical codegen.
Four-owner introspection ACK drop is -0.874% CPU (A/A +0.013%). The final
longer paired liveness fence-drop control is -7.044% CPU (A/A -1.598%), while
introspection completion/four pairs costs +1.803% CPU and +2.311% cycles
(A/A CPU -0.928%). Retain both campaigns' observations: this is a narrow
issuing-owner improvement, not a consistent cross-thread speedup.

All three ACK sizes change from 16 to 8 bytes on this host. Liveness and
suspension fences remain 16 bytes; introspection fences remain 272 bytes.
Channel allocations and payload ownership remain unchanged. There is no full
signal/process-layout, allocation-count, retained-heap or RSS claim.

## Counter results

All deltas are percentages relative to the matching baseline. Work is total
operations across owners. Every row's raw medians and ranges are retained.

| Campaign | Family | Terminal | Placement | Owners/pairs | Work | Instructions | Cycles | CPU | A/A CPU |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| private-peer | liveness | complete | local | 1 | 2000000 | -2.429 | -10.322 | -10.729 | +0.102 |
| private-peer | liveness | complete | local | 4 | 2000000 | -2.431 | -10.358 | -10.995 | -0.137 |
| private-peer | liveness | ack-drop | local | 1 | 2000000 | -1.025 | -1.222 | -1.163 | +0.143 |
| private-peer | liveness | ack-drop | local | 4 | 2000000 | -1.026 | -1.291 | -1.230 | -0.934 |
| private-peer | liveness | fence-drop | local | 1 | 2000000 | -2.241 | -10.487 | -11.028 | -0.238 |
| private-peer | liveness | fence-drop | local | 4 | 2000000 | -2.242 | -10.571 | -11.077 | -0.108 |
| private-peer | suspension | complete | local | 1 | 2000000 | -2.484 | -10.412 | -11.151 | +0.292 |
| private-peer | suspension | complete | local | 4 | 2000000 | -2.483 | -10.078 | -10.680 | -0.723 |
| private-peer | suspension | ack-drop | local | 1 | 2000000 | -1.048 | -0.333 | -0.259 | +0.036 |
| private-peer | suspension | ack-drop | local | 4 | 2000000 | -1.049 | -0.522 | -0.481 | +0.180 |
| private-peer | suspension | fence-drop | local | 1 | 2000000 | -2.290 | -10.255 | -10.823 | -0.107 |
| private-peer | suspension | fence-drop | local | 4 | 2000000 | -2.291 | -10.350 | -10.836 | -0.053 |
| private-peer | introspection | complete | local | 1 | 2000000 | +2.243 | -7.349 | -7.245 | -0.207 |
| private-peer | introspection | complete | local | 4 | 2000000 | +2.247 | -7.186 | -7.611 | +0.129 |
| private-peer | introspection | ack-drop | local | 1 | 2000000 | -0.301 | -0.006 | -0.090 | -0.260 |
| private-peer | introspection | ack-drop | local | 4 | 2000000 | -0.305 | +0.065 | +0.196 | -0.223 |
| private-peer | introspection | fence-drop | local | 1 | 2000000 | +2.369 | -8.232 | -7.702 | -0.043 |
| private-peer | introspection | fence-drop | local | 4 | 2000000 | +2.372 | -8.175 | -8.209 | -0.277 |
| private-peer | liveness | complete | paired | 1 | 40000 | -0.413 | +0.811 | +0.839 | +0.227 |
| private-peer | liveness | complete | paired | 4 | 40000 | -0.476 | +0.576 | +3.299 | +2.673 |
| private-peer | liveness | ack-drop | paired | 1 | 40000 | -0.247 | -0.626 | +3.533 | -2.777 |
| private-peer | liveness | ack-drop | paired | 4 | 40000 | -0.251 | -0.925 | +1.514 | -0.082 |
| private-peer | liveness | fence-drop | paired | 1 | 40000 | -0.424 | -0.009 | +2.946 | +9.862 |
| private-peer | liveness | fence-drop | paired | 4 | 40000 | -0.386 | -0.001 | +1.825 | +2.504 |
| private-peer | suspension | complete | paired | 1 | 40000 | -0.414 | +1.579 | -0.859 | +1.744 |
| private-peer | suspension | complete | paired | 4 | 40000 | -0.462 | -0.450 | -0.855 | +0.374 |
| private-peer | suspension | ack-drop | paired | 1 | 40000 | -0.292 | +0.906 | +2.948 | +1.484 |
| private-peer | suspension | ack-drop | paired | 4 | 40000 | -0.286 | -0.384 | -0.160 | +0.634 |
| private-peer | suspension | fence-drop | paired | 1 | 40000 | -0.402 | +1.011 | -3.913 | +5.774 |
| private-peer | suspension | fence-drop | paired | 4 | 40000 | -0.456 | +0.879 | +0.494 | +2.883 |
| private-peer | introspection | complete | paired | 1 | 40000 | +0.704 | +3.098 | +0.086 | +0.620 |
| private-peer | introspection | complete | paired | 4 | 40000 | +0.684 | +2.941 | +1.779 | +1.188 |
| private-peer | introspection | ack-drop | paired | 1 | 40000 | +0.090 | -0.096 | -6.230 | -4.481 |
| private-peer | introspection | ack-drop | paired | 4 | 40000 | +0.164 | +0.545 | +0.037 | +2.352 |
| private-peer | introspection | fence-drop | paired | 1 | 40000 | +0.738 | -0.330 | -1.783 | +0.282 |
| private-peer | introspection | fence-drop | paired | 4 | 40000 | +0.795 | -0.320 | -1.194 | -0.266 |
| longer-stress | liveness | complete | paired | 1 | 200000 | -0.875 | +0.127 | -1.449 | -3.007 |
| longer-stress | liveness | complete | paired | 4 | 200000 | -0.857 | +0.812 | +0.027 | -0.042 |
| longer-stress | liveness | ack-drop | paired | 4 | 200000 | -0.545 | +0.887 | +0.165 | +1.743 |
| longer-stress | liveness | fence-drop | paired | 1 | 200000 | -0.827 | +2.516 | +8.568 | -3.100 |
| longer-stress | liveness | fence-drop | paired | 4 | 200000 | -0.828 | +0.302 | -0.738 | +1.757 |
| longer-stress | introspection | complete | paired | 4 | 200000 | +1.042 | +3.735 | +0.454 | -0.420 |
| production | liveness | complete | local | 1 | 2000000 | -2.421 | -10.228 | -10.869 | -0.223 |
| production | liveness | complete | local | 4 | 2000000 | -2.423 | -10.200 | -10.728 | +0.885 |
| production | suspension | complete | local | 1 | 2000000 | -2.478 | -10.430 | -10.762 | +0.096 |
| production | suspension | complete | local | 4 | 2000000 | -2.484 | -10.307 | -11.036 | -0.138 |
| production | introspection | complete | local | 1 | 2000000 | -1.040 | -7.554 | -7.796 | +0.119 |
| production | introspection | complete | local | 4 | 2000000 | -1.040 | -7.459 | -7.558 | +0.211 |
| production | introspection | ack-drop | local | 4 | 2000000 | -1.226 | -0.885 | -0.874 | +0.013 |
| production | liveness | fence-drop | paired | 1 | 200000 | -0.921 | -0.663 | -7.044 | -1.598 |
| production | introspection | complete | paired | 4 | 200000 | -0.599 | +2.311 | +1.803 | -0.928 |

## Validation and review

Owning formatting, all-target clippy and 301 tests including doctests pass.
Identity tests verify the exact liveness wait, reject an unrelated wait and
keep the wait Pending through conversion/selection until completion. All three
ACK families permit waiter retirement before ACK drop, fence drop or completion.
The real ProcessTable liveness-refusal control passes. Four real-BEAM scheduler
controls pass for request cutoff, prequeued caller messages, dead target/dead
requester retirement, and hibernated/suspended target service.

Fresh-eyes review checked candidate/production custody, original settlement and
wake ordering, identity/cancellation tests, removal of temporary selectors, and
measurement scope. Independent final packet review verified all 51 timing rows,
three source trees, executable hashes, table values and 20 artifact hashes
before finding closure. No whole-suite sweep or Windows qualification was run.
